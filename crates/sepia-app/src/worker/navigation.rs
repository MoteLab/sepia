//! Resolve reading targets before rasterization. The two columns of a spread
//! can straddle a virtual chunk or a chapter boundary.
use std::sync::Arc;

use sepia_core::{ChapterDoc, ReadingAnchor};
use sepia_layout::ChapterLayout;

use super::{Column, Frame, PageSlot, PageTarget, RenderRequest, RenderWorker, SpreadState};
use crate::presentation::{ReadingMode, ScrollMap, ScrollPosition};
use crate::search::Selection;

pub(super) struct PagePlan {
    pub left: Column,
    pub right: Option<Column>,
    pub anchor: ReadingAnchor,
    pub scroll: Option<ScrollPosition>,
    pub spread: Option<SpreadState>,
}

impl RenderRequest {
    pub(super) fn resolve_chunk(&mut self, doc: &ChapterDoc) -> usize {
        let last = doc.virtual_chunks.len().saturating_sub(1);
        match &mut self.target {
            PageTarget::Anchor {
                anchor,
                preserve_exact,
            } => {
                // A reflow already has an exact anchor; only external progress
                // and fragment IDs need recovery.
                if !*preserve_exact {
                    let (block, offset) = doc.resolve_anchor(anchor);
                    let mut resolved = doc.anchor_at(block, offset);
                    resolved.inline_offset = anchor.inline_offset;
                    *anchor = resolved;
                }
                doc.chunk_for_position(anchor.block_index, anchor.byte_offset)
            }
            PageTarget::LastPage | PageTarget::SpreadLast | PageTarget::SpreadPrev => last,
            PageTarget::Scroll { chunk, .. }
            | PageTarget::Index { chunk, .. }
            | PageTarget::SpreadPage { chunk, .. }
            | PageTarget::SpreadTail(chunk)
            | PageTarget::SpreadPrevChunk(chunk)
            | PageTarget::ChunkEnd(chunk) => (*chunk).min(last),
        }
    }
}

impl Column {
    pub(super) fn selection<'a>(&self, request: &'a RenderRequest) -> Option<&'a Selection> {
        request
            .selection
            .as_ref()
            .filter(|s| s.spine == self.slot.spine_index)
    }

    pub(super) fn same_chunk(&self, slot: PageSlot) -> bool {
        self.slot.spine_index == slot.spine_index && self.slot.chunk_index == slot.chunk_index
    }

    pub(super) fn chunk_count(&self) -> usize {
        self.doc.virtual_chunks.len().max(1)
    }

    fn next_slot(&self, page_count: usize, spine_len: usize) -> Option<PageSlot> {
        let mut next = self.slot;
        if next.page_index + 1 < page_count {
            next.page_index += 1;
        } else if next.chunk_index + 1 < self.chunk_count() {
            next.chunk_index += 1;
            next.page_index = 0;
        } else if next.spine_index + 1 < spine_len {
            next.spine_index += 1;
            next.chunk_index = 0;
            next.page_index = 0;
        } else {
            return None;
        }
        Some(next)
    }
}

impl RenderWorker {
    pub(super) fn plan(
        &mut self,
        frame: &mut Frame<'_>,
        doc: Arc<ChapterDoc>,
        chunk_index: usize,
    ) -> Option<PagePlan> {
        let request = frame.request;
        let slot = PageSlot {
            spine_index: request.spine_index,
            chunk_index,
            page_index: 0,
        };
        let mut left = self.layouts.column(frame, doc, slot)?;
        if request.mode == ReadingMode::Spread {
            return self.spread(frame, left);
        }
        let entry = &self.layouts.entries[left.layout_index];
        let (index, anchor, scroll) =
            locate(request, &entry.layout, &left.doc, entry.scroll_map.as_ref());
        left.slot.page_index = index;
        Some(PagePlan {
            left,
            right: None,
            anchor,
            scroll,
            spread: None,
        })
    }

    fn neighbor_doc(
        &self,
        request: &RenderRequest,
        current: &Column,
        spine: usize,
    ) -> Option<Arc<ChapterDoc>> {
        if spine == current.slot.spine_index {
            return Some(current.doc.clone());
        }
        let doc = self
            .shared
            .load_secondary(request.book_id, request.book.as_ref(), spine)
            .ok()?;
        if let Some(toc) = request.toc_by_spine.get(spine) {
            toc.resolve_sections(&doc);
        }
        Some(doc)
    }

    fn previous_chunk(
        &self,
        request: &RenderRequest,
        column: &Column,
    ) -> Option<(Arc<ChapterDoc>, PageSlot)> {
        let mut slot = column.slot;
        let doc = if slot.chunk_index > 0 {
            slot.chunk_index -= 1;
            column.doc.clone()
        } else {
            slot.spine_index = slot.spine_index.checked_sub(1)?;
            let doc = self.neighbor_doc(request, column, slot.spine_index)?;
            slot.chunk_index = doc.virtual_chunks.len().saturating_sub(1);
            doc
        };
        Some((doc, slot))
    }

    fn spread(&mut self, frame: &mut Frame<'_>, mut left: Column) -> Option<PagePlan> {
        let request = frame.request;
        let mut count = self.layouts.entries[left.layout_index].layout.page_count();
        let last = count.saturating_sub(1);
        let mut right = None;
        left.slot.page_index = match &request.target {
            PageTarget::Anchor { anchor, .. } => {
                let layout = &self.layouts.entries[left.layout_index].layout;
                align_spread_left(layout.page_for_anchor(anchor), request.spread_left_odd)
            }
            PageTarget::Index { page, .. } => page.saturating_mul(2).min(last & !1),
            PageTarget::SpreadPage { col_page, .. } => (*col_page).min(last),
            PageTarget::LastPage | PageTarget::ChunkEnd(_) => last & !1,
            PageTarget::SpreadTail(_) | PageTarget::SpreadLast => last,
            PageTarget::SpreadPrev | PageTarget::SpreadPrevChunk(_) => {
                // A one-page chunk belongs on the right whenever an earlier
                // page exists. Reuse the already loaded right column.
                if count == 1
                    && let Some((doc, slot)) = self.previous_chunk(request, &left)
                {
                    right = Some(left);
                    left = self.layouts.column(frame, doc, slot)?;
                    count = self.layouts.entries[left.layout_index].layout.page_count();
                    count.saturating_sub(1)
                } else {
                    count.saturating_sub(2)
                }
            }
            PageTarget::Scroll { .. } => 0,
        };
        let anchor = match &request.target {
            PageTarget::Anchor { anchor, .. } => anchor.clone(),
            _ => self.layouts.entries[left.layout_index].layout.pages[left.slot.page_index]
                .first_anchor_in_doc(&left.doc),
        };
        let spine_len = request.book.spine().len();
        let right_slot = left.next_slot(count, spine_len);
        if right.is_none()
            && let Some(slot) = right_slot
        {
            if left.same_chunk(slot) {
                right = Some(Column {
                    slot,
                    doc: left.doc.clone(),
                    layout_index: left.layout_index,
                });
            } else if let Some(doc) = self.neighbor_doc(request, &left, slot.spine_index) {
                right = Some(self.layouts.column(frame, doc, slot)?);
            }
        }
        let next_spread = match &right {
            Some(column) => column.next_slot(
                self.layouts.entries[column.layout_index]
                    .layout
                    .page_count(),
                spine_len,
            ),
            // Preserve the readable left side and retry a broken chapter on advance.
            None => right_slot,
        };
        let spread = SpreadState {
            left_page: left.slot.page_index,
            left_page_count: count,
            next_spread,
        };
        Some(PagePlan {
            left,
            right,
            anchor,
            scroll: None,
            spread: Some(spread),
        })
    }
}

fn align_spread_left(col_page: usize, odd_parity: bool) -> usize {
    if odd_parity && col_page > 0 {
        ((col_page - 1) & !1) + 1
    } else {
        col_page & !1
    }
}

fn locate(
    req: &RenderRequest,
    chapter: &ChapterLayout,
    doc: &ChapterDoc,
    map: Option<&ScrollMap>,
) -> (usize, ReadingAnchor, Option<ScrollPosition>) {
    let last = chapter.page_count() - 1;
    match &req.target {
        PageTarget::Anchor {
            anchor,
            preserve_exact,
        } => {
            let index = chapter.page_for_anchor(anchor);
            let scroll = map.map(|m| {
                // Keep the exact scroll offset on repaint. On reflow, resolve
                // the same text and keep its sub-line offset, even at the end.
                if let Some(pos) = req.scroll {
                    return pos;
                }
                let mut pos = m.at_anchor(&chapter.pages[index], anchor);
                if *preserve_exact {
                    pos.anchor_delta = req.scroll_anchor_delta;
                    pos.offset = (i64::from(pos.offset) + pos.anchor_delta)
                        .clamp(0, i64::from(pos.limit)) as u32;
                }
                pos
            });
            (index, anchor.clone(), scroll)
        }
        PageTarget::Scroll { offset, .. } => {
            let map = map.expect("pixel offsets only apply to scroll mode");
            let (index, anchor, pos) = map.scroll_to(chapter, doc, *offset);
            (index, anchor, Some(pos))
        }
        PageTarget::LastPage
        | PageTarget::ChunkEnd(_)
        | PageTarget::SpreadTail(_)
        | PageTarget::SpreadLast
        | PageTarget::SpreadPrevChunk(_)
        | PageTarget::SpreadPrev => {
            if let Some(map) = map {
                let (_, anchor, pos) = map.scroll_to(chapter, doc, u32::MAX);
                (last, anchor, Some(pos))
            } else {
                (last, chapter.pages[last].first_anchor_in_doc(doc), None)
            }
        }
        PageTarget::Index { page, .. } | PageTarget::SpreadPage { col_page: page, .. } => {
            let index = (*page).min(last);
            let anchor = chapter.pages[index].first_anchor_in_doc(doc);
            let scroll = map.map(|m| m.at_anchor(&chapter.pages[index], &anchor));
            (index, anchor, scroll)
        }
    }
}
