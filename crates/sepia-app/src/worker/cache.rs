//! Layouts for the open book. The renderer keys pixels by layout generation,
//! so moving entries during eviction cannot associate them with a different page.
use std::collections::HashMap;
use std::sync::Arc;

use sepia_core::{ChapterDoc, ImageBlockData};
use sepia_layout::{
    ChapterLayout, DEFAULT_LAYOUT_CACHE_BYTES, LayoutEngine, LayoutParams, ReflowCache,
    discover_font_dir,
};

use super::{Column, Frame, PageSlot, Shared};
use crate::presentation::{ReadingMode, ScrollMap};

type Dimensions = HashMap<String, Option<(u32, u32)>>;

pub(super) struct CachedLayout {
    spine_index: usize,
    chunk_index: usize,
    viewport: LayoutParams,
    bytes: usize,
    last_used: u64,
    last_selection_block: Option<u32>,
    pub(super) generation: u64,
    pub(super) layout: ChapterLayout,
    pub(super) scroll_map: Option<ScrollMap>,
}

impl CachedLayout {
    fn remeasure(&mut self, total: &mut usize) {
        *total -= self.bytes;
        self.bytes = self.layout.approx_bytes()
            + self.scroll_map.as_ref().map_or(0, ScrollMap::approx_bytes);
        *total += self.bytes;
    }
}

pub(super) struct LayoutCache {
    max_bytes: usize,
    cur_bytes: usize,
    tick: u64,
    next_generation: u64,
    engine: Option<LayoutEngine>,
    reflow: ReflowCache,
    dimensions: Dimensions,
    pub(super) entries: Vec<CachedLayout>,
}

fn load_fonts() -> LayoutEngine {
    LayoutEngine::new_lazy(discover_font_dir().as_deref())
}

impl Frame<'_> {
    fn image_sizer<'a>(
        &'a self,
        dimensions: &'a mut Dimensions,
    ) -> impl FnMut(&ImageBlockData) -> Option<(u32, u32)> + 'a {
        move |image| {
            if image.is_svg
                && let Some(inline) = &image.inline_svg
            {
                return self.decoder.probe_dimensions(inline.as_bytes(), true).ok();
            }
            let key = &image.resource_key;
            if let Some(size) = dimensions.get(key) {
                return *size;
            }
            let size = self
                .request
                .book
                .load_resource(key)
                .ok()
                .and_then(|resource| {
                    let size = self
                        .decoder
                        .probe_dimensions(&resource.bytes, image.is_svg)
                        .ok()?;
                    // Keep a single checked resource only for this render. The
                    // first illustration is often needed again on the very next
                    // pass. Never skip ZIP checks or retain a whole image chapter.
                    if resource.bytes.capacity() <= 1024 * 1024 {
                        let _ = self.first_image.set(resource);
                    }
                    Some(size)
                });
            if dimensions.len() == 256 {
                dimensions.clear();
            }
            dimensions.insert(key.clone(), size);
            size
        }
    }
}

impl LayoutCache {
    pub(super) fn new(preload_fonts: bool) -> Self {
        Self {
            max_bytes: DEFAULT_LAYOUT_CACHE_BYTES,
            cur_bytes: 0,
            tick: 0,
            next_generation: 1,
            entries: Vec::new(),
            engine: preload_fonts.then(load_fonts),
            reflow: ReflowCache::default(),
            dimensions: Dimensions::new(),
        }
    }

    fn clear_layouts(&mut self) {
        self.entries.clear();
        self.cur_bytes = 0;
    }

    pub(super) fn reset_book(&mut self) {
        self.clear_layouts();
        self.reflow.clear();
        self.dimensions.clear();
    }

    pub(super) fn reset_fonts(&mut self) {
        self.clear_layouts();
        self.reflow.clear();
        self.engine = None;
    }

    pub(super) fn set_viewport(&mut self, params: &LayoutParams) {
        // Keep the active chunk's shaped paragraphs while rebreaking its lines.
        if let Some(previous) = self.entries.first()
            && (previous.viewport.viewport_width_px != params.viewport_width_px
                || previous.viewport.viewport_height_px != params.viewport_height_px
                || previous.viewport.scale_factor != params.scale_factor)
        {
            self.clear_layouts();
        }
    }

    pub(super) fn column(
        &mut self,
        frame: &mut Frame<'_>,
        doc: Arc<ChapterDoc>,
        slot: PageSlot,
    ) -> Option<Column> {
        if (frame.cancelled)() {
            return None;
        }
        self.tick += 1;
        let found = self.entries.iter().position(|entry| {
            entry.spine_index == slot.spine_index
                && entry.chunk_index == slot.chunk_index
                && entry.viewport == frame.params
        });
        let layout_index = if let Some(index) = found {
            self.entries[index].last_used = self.tick;
            index
        } else {
            let layout = self.reflow.try_layout_chunk(
                self.engine.get_or_insert_with(load_fonts),
                &doc,
                slot.chunk_index,
                &frame.params,
                &mut frame.image_sizer(&mut self.dimensions),
                frame.cancelled,
            )?;
            frame.layout_reused = false;
            frame.layout_elapsed_us = frame
                .layout_elapsed_us
                .saturating_add(layout.layout_elapsed_us);
            let bytes = layout.approx_bytes();
            self.cur_bytes += bytes;
            self.entries.push(CachedLayout {
                spine_index: slot.spine_index,
                chunk_index: slot.chunk_index,
                viewport: frame.params.clone(),
                scroll_map: None,
                generation: self.next_generation,
                bytes,
                last_used: self.tick,
                last_selection_block: None,
                layout,
            });
            self.next_generation = self.next_generation.wrapping_add(1).max(1);
            self.entries.len() - 1
        };
        self.set_scrolling(layout_index, frame.request.mode == ReadingMode::Scroll);
        Some(Column {
            slot,
            doc,
            layout_index,
        })
    }

    fn set_scrolling(&mut self, index: usize, scrolling: bool) {
        let cached = &mut self.entries[index];
        if scrolling && cached.scroll_map.is_none() {
            let map = ScrollMap::new(&cached.layout);
            let bytes = map.approx_bytes();
            cached.bytes += bytes;
            self.cur_bytes += bytes;
            cached.scroll_map = Some(map);
        } else if !scrolling && let Some(map) = cached.scroll_map.take() {
            let bytes = map.approx_bytes();
            cached.bytes -= bytes;
            self.cur_bytes -= bytes;
        }
    }

    pub(super) fn prepare_selection(&mut self, frame: &Frame<'_>, column: &Column) -> Option<()> {
        let Some(selection) = column.selection(frame.request) else {
            return Some(());
        };
        let entry = &mut self.entries[column.layout_index];
        // Scrolling or repainting the same selection should not scan
        // the entire chapter for clusters or recalculate its byte count.
        if entry.last_selection_block == Some(selection.block) {
            return Some(());
        }
        self.engine
            .get_or_insert_with(load_fonts)
            .try_populate_block_clusters(
                &column.doc,
                &mut entry.layout,
                &frame.params,
                selection.block,
                &mut frame.image_sizer(&mut self.dimensions),
                frame.cancelled,
            )?;
        // The layout engine only publishes complete clusters. Charge the actual
        // new capacities, including a live scroll map, once the update succeeds.
        entry.last_selection_block = Some(selection.block);
        entry.remeasure(&mut self.cur_bytes);
        Some(())
    }

    pub(super) fn total_bytes(&self, shared: &Shared) -> usize {
        self.cur_bytes
            .saturating_add(self.reflow.approx_bytes())
            .saturating_add(shared.doc_cache_bytes())
    }

    /// Evict prefetched documents, then inactive layouts in LRU order, then
    /// reflow state. Both columns can refer to the same active layout.
    pub(super) fn evict_to_fit(&mut self, shared: &Shared, pinned: &mut [&mut usize]) {
        if self.total_bytes(shared) <= self.max_bytes {
            return;
        }
        shared.evict_prefetch();
        while self.total_bytes(shared) > self.max_bytes {
            let oldest = self
                .entries
                .iter()
                .enumerate()
                .filter(|(i, _)| !pinned.iter().any(|active| **active == *i))
                .min_by_key(|(_, entry)| entry.last_used);
            let Some((index, _)) = oldest else {
                self.reflow.clear();
                // The end of one chunk and the start of the next may both be
                // visible. Reclaim spare line capacity before exceeding the soft
                // budget. Never throw away either half of the current spread.
                if self.total_bytes(shared) > self.max_bytes {
                    for entry in &mut self.entries {
                        for page in &mut entry.layout.pages {
                            page.lines.shrink_to_fit();
                        }
                        entry.remeasure(&mut self.cur_bytes);
                    }
                }
                break;
            };
            self.cur_bytes -= self.entries.swap_remove(index).bytes;
            for active in &mut *pinned {
                if **active == self.entries.len() {
                    **active = index;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::tests::fixture;

    fn assert_bytes(cache: &LayoutCache, shared: &Shared) {
        let mut bytes = 0;
        for entry in &cache.entries {
            let expected = entry.layout.approx_bytes()
                + entry.scroll_map.as_ref().map_or(0, ScrollMap::approx_bytes);
            assert_eq!(entry.bytes, expected);
            bytes += expected;
        }
        assert_eq!(cache.cur_bytes, bytes);
        assert_eq!(
            cache.total_bytes(shared),
            bytes + shared.doc_cache_bytes() + cache.reflow.approx_bytes()
        );
    }

    #[test]
    fn pressure_reclaims_unused_line_capacity_before_exceeding_the_soft_limit() {
        let (mut worker, mut request) = fixture();
        worker.render(&mut request, &|| false).unwrap();
        let cache = &mut worker.layouts;
        cache.max_bytes = cache.total_bytes(&worker.shared);
        let entry = &mut cache.entries[0];
        entry.layout.pages[0].lines.reserve(1024);
        entry.remeasure(&mut cache.cur_bytes);
        assert!(cache.total_bytes(&worker.shared) > cache.max_bytes);
        cache.evict_to_fit(&worker.shared, &mut [&mut 0]);
        assert_eq!(cache.entries.len(), 1);
        assert!(cache.total_bytes(&worker.shared) <= cache.max_bytes);
        assert_bytes(cache, &worker.shared);
    }

    #[test]
    fn eviction_updates_both_visible_indices_and_preserves_byte_totals() {
        let (mut worker, mut request) = fixture();
        for size in [18.0, 19.0, 20.0, 21.0] {
            request.params.typography.font_size = size;
            request.mode = ReadingMode::Scroll;
            worker.render(&mut request, &|| false).unwrap();
            assert_bytes(&worker.layouts, &worker.shared);
        }
        let cache = &mut worker.layouts;
        let shared = &worker.shared;
        assert_eq!(cache.entries.len(), 4);
        let (mut left, mut right) = (2, 3);
        let generations = [left, right].map(|index| cache.entries[index].generation);

        cache.max_bytes = cache.total_bytes(shared) - cache.entries[0].bytes;
        cache.evict_to_fit(shared, &mut [&mut left, &mut right]);
        assert_eq!(cache.entries.len(), 3);
        assert_eq!(right, 0);
        assert_eq!(cache.total_bytes(shared), cache.max_bytes);
        assert_bytes(cache, shared);

        // An oversized visible spread is the sole exception to the soft limit.
        cache.max_bytes = 0;
        cache.evict_to_fit(shared, &mut [&mut left, &mut right]);
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(
            [left, right].map(|index| cache.entries[index].generation),
            generations
        );
        assert_bytes(cache, shared);

        right = left;
        cache.evict_to_fit(shared, &mut [&mut left, &mut right]);
        assert_eq!((left, right), (0, 0));
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.entries[left].generation, generations[0]);
        assert_bytes(cache, shared);

        cache.evict_to_fit(shared, &mut []);
        assert!(cache.entries.is_empty());
        assert_bytes(cache, shared);
    }
}
