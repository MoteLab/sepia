//! Navigation and request validity, independent of any window or rendering thread.
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use sepia_core::{BookId, BookSource, Generations, ReadingAnchor};

use crate::frame_log::Trace;
use crate::worker::RenderResult;

#[derive(Debug, Clone)]
pub enum PageTarget {
    Index {
        chunk: usize,
        page: usize,
    },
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

pub struct ReadingSession {
    pub gens: Generations,
    pub spine_index: usize,
    pub chunk_index: usize,
    pub chunk_count: usize,
    pub page_index: usize,
    /// Zero while waiting for pagination, even an empty chunk has one page.
    pub page_count: usize,
    pub current_anchor: ReadingAnchor,
    pub pending_target: PageTarget,
    pub pending_prefetch_dir: i8,
    pub latest_request: Arc<AtomicU64>,
    pub dirty: bool,
    spine_len: usize,
    queued_turns: VecDeque<(isize, Trace)>,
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
            current_anchor: ReadingAnchor::start_of(""),
            pending_target: PageTarget::START,
            pending_prefetch_dir: 1,
            latest_request: Arc::new(AtomicU64::new(0)),
            dirty: false,
            spine_len: 0,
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
        self.current_anchor = anchor.clone();
        self.jump(
            spine_index,
            PageTarget::Anchor {
                anchor,
                preserve_exact: false,
            },
        );
    }

    fn reset_pagination(&mut self) {
        self.chunk_index = 0;
        self.chunk_count = 1;
        self.page_index = 0;
        self.page_count = 0;
        self.queued_turns.clear();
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
        if self.dirty
            || res.request_id != self.latest_request.load(Ordering::Relaxed)
            || res.book_id != book_id
            || res.spine_index != self.spine_index
            || res.layout_generation != self.gens.layout
            || res.paint_generation != self.gens.paint
        {
            return false;
        }
        if res.error.is_some() {
            return true;
        }
        let Some(spine) = book.spine().get(self.spine_index) else {
            return false;
        };
        let target_matches = match &self.pending_target {
            PageTarget::Anchor {
                anchor,
                preserve_exact,
            } => !*preserve_exact || res.anchor == *anchor,
            PageTarget::LastPage => {
                res.chunk_index + 1 == res.chunk_count && res.page_index + 1 == res.page_count
            }
            PageTarget::ChunkEnd(chunk) => {
                res.chunk_index == *chunk && res.page_index + 1 == res.page_count
            }
            PageTarget::Index { chunk, page } => {
                res.chunk_index == *chunk
                    && res.page_index == (*page).min(res.page_count.saturating_sub(1))
            }
        };
        res.anchor.spine_href == spine.href && target_matches
    }

    pub fn adopt(&mut self, res: &RenderResult) {
        self.chunk_index = res.chunk_index;
        self.chunk_count = res.chunk_count;
        self.page_index = res.page_index;
        self.page_count = res.page_count;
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
        if self.spine_index != spine_index {
            self.spine_index = spine_index;
            self.gens.bump_layout();
        }
        self.page_index = 0;
        self.page_count = 0;
        self.pending_prefetch_dir = match target {
            PageTarget::LastPage | PageTarget::ChunkEnd(_) => -1,
            _ => 1,
        };
        self.pending_target = target;
    }

    pub fn queue_turn(&mut self, delta: isize, trace: Trace) {
        self.queued_turns.push_back((delta, trace));
    }

    // Pause replay at the next unknown boundary until pagination arrives.
    pub fn next_queued_turn(&mut self) -> Option<(isize, Trace)> {
        if self.page_count == 0 {
            return None;
        }
        self.queued_turns.pop_front()
    }

    pub fn turn(&mut self, delta: isize) -> bool {
        if delta > 0 {
            if self.page_index + 1 < self.page_count {
                self.set_page(self.page_index + 1, 1);
            } else if self.chunk_index + 1 < self.chunk_count {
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
        } else if self.page_index > 0 {
            self.set_page(self.page_index - 1, -1);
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
        self.page_index = target;
        self.pending_target = PageTarget::Index {
            chunk: self.chunk_index,
            page: target,
        };
        self.pending_prefetch_dir = prefetch_dir;
    }
}
