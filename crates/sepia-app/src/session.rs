//! Navigation and request validity, independent of any window or rendering thread.
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use sepia_core::{BookId, BookSource, Generations, ReadingAnchor};

use crate::frame_log::{Action, Trace};
use crate::presentation::{ReadingMode, ScrollPosition};
use crate::worker::RenderResult;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageSlot {
    pub spine_index: usize,
    pub chunk_index: usize,
    pub page_index: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpreadState {
    pub left_page: usize,
    pub left_page_count: usize,
    pub next_spread: Option<PageSlot>,
}

#[derive(Debug, Clone)]
pub enum PageTarget {
    Scroll {
        chunk: usize,
        offset: u32,
    },
    Index {
        chunk: usize,
        page: usize,
    },
    SpreadPage {
        chunk: usize,
        col_page: usize,
    },
    SpreadTail(usize),
    SpreadLast,
    SpreadPrevChunk(usize),
    SpreadPrev,
    ChunkEnd(usize),
    LastPage,
    /// Preserves an existing anchor across reflow (`preserve_exact == true`),
    /// or jumps to a TOC/link `#fragment` (`preserve_exact == false`).
    Anchor {
        anchor: ReadingAnchor,
        preserve_exact: bool,
    },
}

impl PageTarget {
    pub const START: Self = Self::Index { chunk: 0, page: 0 };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pagination {
    pub mode: ReadingMode,
    pub spine_index: usize,
    pub chunk_index: usize,
    pub chunk_count: usize,
    pub page_index: usize,
    pub page_count: usize,
    pub scroll: Option<ScrollPosition>,
}

impl Pagination {
    pub fn fraction(self) -> f64 {
        match self.scroll {
            Some(pos) if pos.limit > 0 => f64::from(pos.offset) / f64::from(pos.limit),
            Some(_) => 1.0,
            None => (self.page_index + 1) as f64 / self.page_count.max(1) as f64,
        }
    }

    pub fn chapter_fraction(self) -> f64 {
        (self.chunk_index as f64 + self.fraction()) / self.chunk_count as f64
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Turn {
    Page(isize),
    Line(f32),
    Scroll(f32),
    ChapterStart(isize),
    ChapterEnd,
}

impl Turn {
    pub fn action(self) -> Action {
        match self {
            Self::ChapterStart(_) | Self::ChapterEnd => Action::Jump,
            Self::Page(_) | Self::Line(_) | Self::Scroll(_) => Action::Turn,
        }
    }
}

pub struct ReadingSession {
    pub gens: Generations,
    pub spine_index: usize,
    pub chunk_index: usize,
    pub chunk_count: usize,
    pub page_index: usize,
    /// Zero while waiting for pagination, even an empty chunk has one page.
    pub page_count: usize,
    pub current_anchor: ReadingAnchor,
    pub scroll: Option<ScrollPosition>,
    pub spread: Option<SpreadState>,
    pub spread_left_odd: bool,
    pub pending_target: PageTarget,
    pub pending_prefetch_dir: i8,
    pub latest_request: Arc<AtomicU64>,
    pub dirty: bool,
    spine_len: usize,
    last_pagination: Option<Pagination>,
    queued_turns: VecDeque<(Turn, i64, Trace)>,
}

impl ReadingSession {
    pub fn new(book: &dyn BookSource) -> Self {
        let mut session = Self {
            gens: Generations::default(),
            spine_index: 0,
            chunk_index: 0,
            chunk_count: 1,
            page_index: 0,
            page_count: 0,
            scroll: None,
            spread: None,
            spread_left_odd: false,
            current_anchor: ReadingAnchor::start_of(""),
            pending_target: PageTarget::START,
            pending_prefetch_dir: 1,
            latest_request: Arc::new(AtomicU64::new(0)),
            dirty: false,
            spine_len: 0,
            last_pagination: None,
            queued_turns: VecDeque::new(),
        };
        session.open(book);
        session
    }

    pub fn open(&mut self, book: &dyn BookSource) {
        self.spine_len = book.spine().len();
        self.spine_index = 0;
        self.reset_pagination();
        let href = book
            .spine()
            .first()
            .map(|s| s.href.as_str())
            .unwrap_or_default();
        self.current_anchor = ReadingAnchor::start_of(href);
        self.pending_target = PageTarget::START;
        self.pending_prefetch_dir = 1;
        self.gens.bump_layout();
    }

    pub fn restore(&mut self, spine_index: usize, anchor: ReadingAnchor) {
        // Restoring a provisional position is part of opening the same book.
        // Unlike a user jump, it must not supersede turns already received.
        self.current_anchor = anchor.clone();
        self.set_destination(
            spine_index,
            PageTarget::Anchor {
                anchor,
                preserve_exact: false,
            },
        );
    }

    fn reset_pagination(&mut self) {
        self.last_pagination = None;
        self.scroll = None;
        self.spread = None;
        self.spread_left_odd = false;
        self.chunk_index = 0;
        self.chunk_count = 1;
        self.page_index = 0;
        self.page_count = 0;
        self.queued_turns.clear();
    }

    fn pagination(&self, mode: ReadingMode) -> Pagination {
        Pagination {
            mode,
            spine_index: self.spine_index,
            chunk_index: self.chunk_index,
            chunk_count: self.chunk_count,
            page_index: self.page_index,
            page_count: self.page_count,
            scroll: self.scroll,
        }
    }

    /// The pagination corresponding to the accepted anchor, excluding pending turns.
    pub fn last_pagination(&self) -> Option<Pagination> {
        self.last_pagination
    }

    // Keep the status bar in sync with the visible bitmap during reflow.
    // Navigation still waits for a new page count and valid scroll bounds.
    pub fn displayed_pagination(&self, mode: ReadingMode) -> Pagination {
        if self.page_count == 0
            && let Some(last) = self.last_pagination
        {
            return last;
        }
        self.pagination(mode)
    }

    /// On a reflow the absolute offset is stale, but the line's position
    /// relative to the top of the screen is still useful.
    pub fn scroll_anchor_delta(&self) -> i64 {
        self.last_pagination
            .and_then(|page| page.scroll)
            .map_or(0, |pos| pos.anchor_delta)
    }

    /// Scale the stored sub-line scroll offset when moving across DPI monitors.
    pub fn rescale_scroll_anchor(&mut self, ratio: f32) {
        if let Some(page) = &mut self.last_pagination
            && let Some(pos) = &mut page.scroll
            && ratio.is_finite()
            && ratio > 0.0
        {
            pos.anchor_delta = (pos.anchor_delta as f64 * f64::from(ratio)).round() as i64;
        }
    }

    pub fn chapter_failed(&mut self) {
        // The error screen is a single page, so the user can leave the chapter.
        self.reset_pagination();
        self.page_count = 1;
    }

    pub fn next_request(&mut self) -> u64 {
        self.dirty = false;
        self.latest_request.fetch_add(1, Ordering::Relaxed) + 1
    }

    pub fn accepts(&self, res: &RenderResult, book_id: BookId, book: &dyn BookSource) -> bool {
        let spine_ok = res.spine_index == self.spine_index
            || (res.spread.is_some()
                && matches!(
                    self.pending_target,
                    PageTarget::SpreadPrev | PageTarget::SpreadPrevChunk(_)
                )
                && res.spine_index + 1 == self.spine_index);
        if self.dirty
            || res.request_id != self.latest_request.load(Ordering::Relaxed)
            || res.book_id != book_id
            || !spine_ok
            || res.layout_generation != self.gens.layout
            || res.paint_generation != self.gens.paint
        {
            return false;
        }
        if res.error.is_some() {
            return true;
        }
        let Some(spine) = book.spine().get(res.spine_index) else {
            return false;
        };
        // A mode switch can land a pending spread turn in single-page or scroll
        // mode. Match the same page or end-of-chunk fallback as worker::locate.
        let target_matches = match (&self.pending_target, res.spread) {
            (
                PageTarget::Anchor {
                    anchor,
                    preserve_exact,
                },
                _,
            ) => !*preserve_exact || res.anchor == *anchor,
            (PageTarget::Scroll { chunk, offset }, _) => {
                res.chunk_index == *chunk && res.scroll.is_some_and(|pos| pos.offset == *offset)
            }
            (PageTarget::LastPage, _) | (PageTarget::SpreadLast | PageTarget::SpreadPrev, None) => {
                res.chunk_index + 1 == res.chunk_count && res.page_index + 1 == res.page_count
            }
            (PageTarget::ChunkEnd(chunk), _)
            | (PageTarget::SpreadTail(chunk) | PageTarget::SpreadPrevChunk(chunk), None) => {
                res.chunk_index == *chunk && res.page_index + 1 == res.page_count
            }
            (PageTarget::Index { chunk, page }, _)
            | (
                PageTarget::SpreadPage {
                    chunk,
                    col_page: page,
                },
                None,
            ) => {
                res.chunk_index == *chunk
                    && res.page_index == (*page).min(res.page_count.saturating_sub(1))
            }
            (PageTarget::SpreadPage { chunk, col_page }, Some(s)) => {
                res.chunk_index == *chunk
                    && s.left_page == (*col_page).min(s.left_page_count.saturating_sub(1))
            }
            (PageTarget::SpreadTail(chunk), Some(s)) => {
                res.chunk_index == *chunk && s.left_page + 1 == s.left_page_count
            }
            (PageTarget::SpreadLast, Some(s)) => {
                res.chunk_index + 1 == res.chunk_count && s.left_page + 1 == s.left_page_count
            }
            (PageTarget::SpreadPrevChunk(_) | PageTarget::SpreadPrev, Some(_)) => true,
        };
        res.anchor.spine_href == spine.href && target_matches
    }

    pub fn adopt(&mut self, res: &RenderResult, mode: ReadingMode) {
        self.spine_index = res.spine_index;
        self.chunk_index = res.chunk_index;
        self.chunk_count = res.chunk_count;
        self.page_index = res.page_index;
        self.page_count = res.page_count;
        self.scroll = res.scroll;
        self.spread = res.spread;
        self.spread_left_odd = res.spread.is_some_and(|s| s.left_page % 2 == 1);
        self.last_pagination = Some(self.pagination(mode));
        self.current_anchor = res.anchor.clone();
        // A theme repaint should retain the exact resolved anchor, even mid-page.
        self.pending_target = PageTarget::Anchor {
            anchor: self.current_anchor.clone(),
            preserve_exact: true,
        };
    }

    pub fn jump(&mut self, spine_index: usize, target: PageTarget) {
        self.queued_turns.clear();
        self.set_destination(spine_index, target);
    }

    pub fn set_destination(&mut self, spine_index: usize, target: PageTarget) {
        self.scroll = None;
        self.spread = None;
        self.spread_left_odd = false;
        if self.spine_index != spine_index {
            self.last_pagination = None;
            self.spine_index = spine_index;
            self.gens.bump_layout();
        }
        self.page_index = 0;
        self.page_count = 0;
        self.pending_prefetch_dir = match target {
            PageTarget::LastPage
            | PageTarget::ChunkEnd(_)
            | PageTarget::SpreadTail(_)
            | PageTarget::SpreadLast
            | PageTarget::SpreadPrevChunk(_)
            | PageTarget::SpreadPrev => -1,
            _ => 1,
        };
        self.pending_target = target;
    }

    pub fn queue_turn(&mut self, delta: Turn, at: i64, trace: Trace) {
        self.queued_turns.push_back((delta, at, trace));
    }

    pub fn has_queued_turns(&self) -> bool {
        !self.queued_turns.is_empty()
    }

    pub fn waiting_for_page(&self, turn: Turn) -> bool {
        // A chapter shortcut only needs the restored chapter. A discrete
        // turn must also wait for the last screen before crossing a boundary.
        let forward = match turn {
            Turn::ChapterStart(_) | Turn::ChapterEnd => return false,
            Turn::Scroll(_) => return self.page_count == 0,
            Turn::Page(delta) => delta > 0,
            Turn::Line(pixels) => pixels > 0.,
        };
        if self.page_count == 0 {
            return true;
        }
        let Some(pos) = self.scroll else { return false };
        matches!(self.pending_target, PageTarget::Scroll { .. })
            && pos.offset == if forward { pos.limit } else { 0 }
    }

    // Pause replay at the next unknown boundary until pagination arrives.
    pub fn next_queued_turn(&mut self) -> Option<(Turn, i64, Trace)> {
        if self.waiting_for_page(self.queued_turns.front()?.0) {
            return None;
        }
        self.queued_turns.pop_front()
    }

    pub fn reset_scroll(&mut self) {
        self.scroll = None;
        self.spread = None;
        self.spread_left_odd = false;
        // Only discard offsets within the visible chunk. At a boundary the
        // current anchor still belongs to the chunk or chapter we just left.
        let use_visible_anchor = match self.pending_target {
            PageTarget::Scroll { .. } => true,
            PageTarget::SpreadPage { chunk, .. } => self
                .last_pagination
                .is_some_and(|page| page.chunk_index == chunk),
            _ => false,
        };
        if use_visible_anchor {
            self.pending_target = PageTarget::Anchor {
                anchor: self.current_anchor.clone(),
                preserve_exact: true,
            };
        }
    }

    pub fn scroll_by(&mut self, delta: i64) -> bool {
        let Some(pos) = &mut self.scroll else {
            return false;
        };
        if delta == 0 {
            return false;
        }
        let offset = i64::from(pos.offset)
            .saturating_add(delta)
            .clamp(0, i64::from(pos.limit)) as u32;
        if offset == pos.offset {
            // A wheel burst must not skip the last screen before it is displayed.
            return !matches!(self.pending_target, PageTarget::Scroll { .. })
                && self.adjacent_chunk(delta > 0);
        }
        pos.offset = offset;
        self.pending_target = PageTarget::Scroll {
            chunk: self.chunk_index,
            offset,
        };
        self.pending_prefetch_dir = 0;
        true
    }

    pub fn turn_chapter(&mut self, delta: isize, target: PageTarget) -> bool {
        let Some(index) = self.spine_index.checked_add_signed(delta) else {
            return false;
        };
        if index >= self.spine_len {
            return false;
        }
        // Further keys in the same input burst belong to the new chapter.
        self.set_destination(index, target);
        true
    }

    pub fn turn(&mut self, delta: isize) -> bool {
        if let Some(pos) = self.scroll {
            return self.scroll_by(delta.signum() as i64 * i64::from(pos.step));
        }
        if let Some(spread) = self.spread {
            return self.turn_spread(spread, delta);
        }
        if delta > 0 && self.page_index + 1 < self.page_count {
            self.set_page(self.page_index + 1, 1);
        } else if delta < 0 && self.page_index > 0 {
            self.set_page(self.page_index - 1, -1);
        } else {
            return self.adjacent_chunk(delta > 0);
        }
        true
    }

    fn turn_spread(&mut self, spread: SpreadState, delta: isize) -> bool {
        if delta > 0 {
            let Some(next) = spread.next_spread else {
                return false;
            };
            if next.spine_index == self.spine_index && next.chunk_index == self.chunk_index {
                let left_page = next.page_index;
                let parity = left_page % 2;
                self.page_index = (left_page + parity) / 2;
                self.pending_target = PageTarget::SpreadPage {
                    chunk: self.chunk_index,
                    col_page: left_page,
                };
                self.pending_prefetch_dir = 1;
                self.spread_left_odd = parity == 1;
                if left_page + 2 < spread.left_page_count {
                    self.page_count = (spread.left_page_count + parity).div_ceil(2);
                    self.spread = Some(SpreadState {
                        left_page,
                        left_page_count: spread.left_page_count,
                        next_spread: Some(PageSlot {
                            spine_index: self.spine_index,
                            chunk_index: self.chunk_index,
                            page_index: left_page + 2,
                        }),
                    });
                } else {
                    // The next turn may cross into the following chunk or chapter.
                    // Wait for the worker to compute its right-hand slot before replaying turns.
                    self.page_count = 0;
                    self.spread = None;
                }
            } else {
                self.set_destination(
                    next.spine_index,
                    PageTarget::SpreadPage {
                        chunk: next.chunk_index,
                        col_page: next.page_index,
                    },
                );
            }
            true
        } else if spread.left_page >= 2 {
            let left_page = spread.left_page - 2;
            let parity = left_page % 2;
            self.page_index = (left_page + parity) / 2;
            self.page_count = (spread.left_page_count + parity).div_ceil(2);
            self.pending_target = PageTarget::SpreadPage {
                chunk: self.chunk_index,
                col_page: left_page,
            };
            self.pending_prefetch_dir = -1;
            self.spread_left_odd = parity == 1;
            self.spread = Some(SpreadState {
                left_page,
                left_page_count: spread.left_page_count,
                next_spread: Some(PageSlot {
                    spine_index: self.spine_index,
                    chunk_index: self.chunk_index,
                    page_index: spread.left_page,
                }),
            });
            true
        } else if spread.left_page == 1 {
            if self.chunk_index > 0 {
                self.set_destination(
                    self.spine_index,
                    PageTarget::SpreadTail(self.chunk_index - 1),
                );
            } else if self.spine_index > 0 {
                self.set_destination(self.spine_index - 1, PageTarget::SpreadLast);
            } else {
                self.page_index = 0;
                self.page_count = 0;
                self.spread = None;
                self.spread_left_odd = false;
                self.pending_target = PageTarget::SpreadPage {
                    chunk: 0,
                    col_page: 0,
                };
                self.pending_prefetch_dir = -1;
            }
            true
        } else if self.chunk_index > 0 {
            self.set_destination(
                self.spine_index,
                PageTarget::SpreadPrevChunk(self.chunk_index - 1),
            );
            true
        } else if self.spine_index > 0 {
            self.set_destination(self.spine_index - 1, PageTarget::SpreadPrev);
            true
        } else {
            false
        }
    }

    fn adjacent_chunk(&mut self, forward: bool) -> bool {
        if forward {
            if self.chunk_index + 1 < self.chunk_count {
                self.set_destination(
                    self.spine_index,
                    PageTarget::Index {
                        chunk: self.chunk_index + 1,
                        page: 0,
                    },
                );
            } else if self.spine_index + 1 < self.spine_len {
                self.set_destination(self.spine_index + 1, PageTarget::START);
            } else {
                return false;
            }
        } else if self.chunk_index > 0 {
            self.set_destination(self.spine_index, PageTarget::ChunkEnd(self.chunk_index - 1));
        } else if self.spine_index > 0 {
            self.set_destination(self.spine_index - 1, PageTarget::LastPage);
        } else {
            return false;
        }
        true
    }

    pub fn set_page(&mut self, target: usize, prefetch_dir: i8) {
        self.scroll = None;
        self.page_index = target;
        if self.spread.is_some() {
            self.page_count = 0;
            self.spread = None;
            self.spread_left_odd = false;
            self.pending_target = PageTarget::SpreadPage {
                chunk: self.chunk_index,
                col_page: target.saturating_mul(2),
            };
        } else {
            self.pending_target = PageTarget::Index {
                chunk: self.chunk_index,
                page: target,
            };
        }
        self.pending_prefetch_dir = prefetch_dir;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sepia_core::PlainTextBook;

    #[test]
    fn reflow_keeps_visible_progress_without_reusing_old_navigation_bounds() {
        let book = PlainTextBook::single_chapter("Book", "chapter", "text");
        let mut session = ReadingSession::new(&book);
        let mode = ReadingMode::Scroll;
        session.chunk_index = 1;
        session.chunk_count = 3;
        session.page_index = 2;
        session.page_count = 8;
        session.scroll = Some(ScrollPosition {
            offset: 120,
            limit: 480,
            step: 60,
            anchor_delta: 0,
        });
        let visible = session.pagination(mode);
        session.last_pagination = Some(visible);
        assert_eq!(visible.fraction(), 0.25);
        assert_eq!(visible.chapter_fraction(), 1.25 / 3.0);

        // A pending wheel event has not reached the screen yet.
        assert!(session.scroll_by(40));
        session.queue_turn(Turn::Page(1), 42, None);
        for _ in 0..3 {
            session.reset_scroll();
            session.page_count = 0;
            assert_eq!(session.displayed_pagination(mode), visible);
            assert!(!session.scroll_by(40));
            assert!(session.next_queued_turn().is_none());
        }
        session.page_count = 5;
        assert_eq!(session.displayed_pagination(mode).page_count, 5);
        assert_eq!(session.next_queued_turn().unwrap().0, Turn::Page(1));

        session.jump(1, PageTarget::START);
        assert_eq!(session.displayed_pagination(mode).page_count, 0);
        session.jump(0, PageTarget::START);
        assert_eq!(session.displayed_pagination(mode).page_count, 0);
    }

    #[test]
    fn resizing_below_the_spread_threshold_keeps_the_visible_page_unit() {
        let book = PlainTextBook::single_chapter("Book", "chapter", "text");
        let mut session = ReadingSession::new(&book);
        session.page_count = 8;
        let spread = session.pagination(ReadingMode::Spread);
        session.last_pagination = Some(spread);
        assert_eq!(spread.chapter_fraction(), 1.0 / 8.0);
        let narrow = ReadingMode::Spread.effective(560, 1.0);
        session.page_count = 0;
        assert_eq!(session.displayed_pagination(narrow), spread);
        session.page_count = 16;
        assert_eq!(
            session.displayed_pagination(narrow).mode,
            ReadingMode::Single
        );
    }
}
