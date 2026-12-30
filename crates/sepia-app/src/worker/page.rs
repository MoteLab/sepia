//! Render a planned view from pinned layouts. Prefetch is scheduled separately
//! so the foreground page can be delivered before any speculative work starts.
use std::sync::Arc;

use sepia_core::ChapterDoc;
use sepia_layout::ChapterLayout;
use sepia_render::{DEFAULT_PAGE_CACHE_BYTES, PageRenderer, RenderedPage};

use super::cache::LayoutCache;
use super::navigation::PagePlan;
use super::{Frame, PageView, Regions, RenderRequest, RenderResult, RenderWorker};

pub(super) struct Prefetch {
    layout_index: usize,
    first: usize,
    second: Option<usize>,
}

impl RenderWorker {
    pub(super) fn render_page(
        &mut self,
        request: &mut RenderRequest,
        doc: Arc<ChapterDoc>,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<(RenderResult, Option<Prefetch>)> {
        if let Some(toc) = request.toc_by_spine.get(request.spine_index) {
            toc.resolve_sections(&doc);
        }
        let chunk = request.resolve_chunk(&doc);
        let decoder = self
            .renderer
            .set_book(request.book_id, request.book.as_ref());
        self.renderer.set_viewport(
            request.params.viewport_width_px,
            request.params.viewport_height_px,
        );
        self.renderer.set_subpixel_mode(request.subpixel_mode);
        let mut frame = Frame {
            request,
            params: request.mode.column_params(&request.params),
            decoder,
            first_image: Default::default(),
            cancelled,
            layout_elapsed_us: 0,
            layout_reused: true,
        };
        self.layouts.set_viewport(&frame.params);
        let mut plan = self.plan(&mut frame, doc, chunk)?;
        if cancelled() {
            return None;
        }
        self.prepare_visible(&frame, &mut plan)?;
        let (page, regions, prefetch) = self.draw(&mut frame, &plan)?;
        let left = &plan.left;
        let (page_index, page_count) = if let Some(spread) = plan.spread {
            let parity = spread.left_page % 2;
            (
                (spread.left_page + parity) / 2,
                (spread.left_page_count + parity).div_ceil(2),
            )
        } else {
            (
                left.slot.page_index,
                self.layouts.entries[left.layout_index].layout.page_count(),
            )
        };
        let result = RenderResult {
            request_id: request.request_id,
            trace: None,
            book_id: request.book_id,
            spine_index: left.slot.spine_index,
            chapter_title: left.doc.title.clone(),
            layout_generation: request.layout_generation,
            paint_generation: request.paint_generation,
            chunk_index: left.slot.chunk_index,
            chunk_count: left.chunk_count(),
            page_index,
            page_count,
            scroll: plan.scroll,
            spread: plan.spread,
            anchor: plan.anchor,
            layout_elapsed_us: frame.layout_elapsed_us,
            render_elapsed_us: page.render_elapsed_us,
            layout_reused: frame.layout_reused,
            from_cache: page.from_cache,
            stats: self.renderer.stats(),
            layout_cache_bytes: self.layouts.total_bytes(&self.shared),
            page: Some(page),
            regions,
            error: None,
        };
        Some((result, prefetch))
    }

    fn prepare_visible(&mut self, frame: &Frame<'_>, plan: &mut PagePlan) -> Option<()> {
        self.layouts.prepare_selection(frame, &plan.left)?;
        let left = &mut plan.left.layout_index;
        if let Some(right) = &mut plan.right {
            if right.layout_index != *left {
                self.layouts.prepare_selection(frame, right)?;
            }
            self.layouts
                .evict_to_fit(&self.shared, &mut [left, &mut right.layout_index]);
        } else {
            self.layouts.evict_to_fit(&self.shared, &mut [left]);
        }
        let generation = self.layouts.entries[*left].generation;
        let paint = frame.request.paint_generation;
        if let Some(right) = &plan.right
            && right.layout_index != *left
        {
            let other = self.layouts.entries[right.layout_index].generation;
            self.renderer
                .retain_generations(&[generation, other], paint);
        } else {
            self.renderer.retain_generation(generation, paint);
        }
        Some(())
    }

    fn draw(
        &mut self,
        frame: &mut Frame<'_>,
        plan: &PagePlan,
    ) -> Option<(Arc<PageView>, Regions, Option<Prefetch>)> {
        let request = frame.request;
        let left = &plan.left;
        let entry = &mut self.layouts.entries[left.layout_index];
        let chapter = &entry.layout;
        let map = entry.scroll_map.as_mut();
        let mut regions = Regions::visible(
            &left.doc,
            chapter,
            left.slot.page_index,
            map.as_deref().zip(plan.scroll),
            left.selection(request),
        );
        let mut render = |page| frame.raster(&mut self.renderer, chapter, entry.generation, page);
        if let (Some(map), Some(position)) = (map, plan.scroll) {
            let view = map.render(
                chapter,
                position,
                request.palette,
                request.paint_generation,
                render,
            )?;
            return Some((view, regions, None));
        }
        let left_page = render(left.slot.page_index)?;
        let margin = chapter.margin_y_px;
        let prefetch = plan.prefetch(&self.layouts, request.prefetch_dir, left_page.rgba.len());
        let view = if plan.spread.is_some() {
            let width = request.params.viewport_width_px;
            let right_page = if let Some(right) = &plan.right {
                let entry = &self.layouts.entries[right.layout_index];
                regions.append_page(
                    &right.doc,
                    &entry.layout,
                    right.slot.page_index,
                    width.saturating_sub(frame.params.viewport_width_px) as f32,
                    0.0,
                    0.0..entry.layout.viewport_height_px as f32,
                    right.selection(request),
                );
                Some(frame.raster(
                    &mut self.renderer,
                    &entry.layout,
                    entry.generation,
                    right.slot.page_index,
                )?)
            } else {
                None
            };
            PageView::spread(left_page, right_page, width, margin, request.palette)
        } else {
            PageView::single(left_page, request.palette)
        };
        Some((Arc::new(view), regions, prefetch))
    }

    pub(super) fn prefetch(
        &mut self,
        request: &RenderRequest,
        plan: Prefetch,
        cancelled: &dyn Fn() -> bool,
    ) {
        let stop = || cancelled() || self.shared.interaction_pending();
        let entry = &self.layouts.entries[plan.layout_index];
        for index in [Some(plan.first), plan.second].into_iter().flatten() {
            if stop() {
                break;
            }
            let _ = self.renderer.try_prefetch_page(
                &entry.layout,
                index,
                request.palette,
                (entry.generation, request.paint_generation),
                Some(&mut |key| request.book.load_resource(key).ok().map(|r| r.bytes)),
                &stop,
            );
        }
    }
}

impl Frame<'_> {
    fn raster(
        &mut self,
        renderer: &mut PageRenderer,
        chapter: &ChapterLayout,
        generation: u64,
        index: usize,
    ) -> Option<RenderedPage> {
        renderer.try_render_page(
            chapter,
            index,
            self.request.palette,
            (generation, self.request.paint_generation),
            Some(&mut |key| {
                if self.first_image.get().is_some_and(|r| r.key == key) {
                    self.first_image.take().map(|r| r.bytes)
                } else {
                    self.request.book.load_resource(key).ok().map(|r| r.bytes)
                }
            }),
            self.cancelled,
        )
    }
}

impl PagePlan {
    fn prefetch(&self, layouts: &LayoutCache, direction: i8, bytes: usize) -> Option<Prefetch> {
        if direction == 0 {
            return None;
        }
        let current = self.left.slot.page_index;
        let layout_index = self.left.layout_index;
        let Some(spread) = self.spread else {
            let count = layouts.entries[layout_index].layout.page_count();
            let first = current
                .saturating_add_signed(direction.into())
                .min(count.saturating_sub(1));
            return (first != current).then_some(Prefetch {
                layout_index,
                first,
                second: None,
            });
        };
        // Keep both visible columns resident, even on a high-DPI display.
        if bytes.saturating_mul(3) > DEFAULT_PAGE_CACHE_BYTES {
            return None;
        }
        let two = bytes.saturating_mul(4) <= DEFAULT_PAGE_CACHE_BYTES;
        if direction < 0 {
            return (current >= 2).then(|| Prefetch {
                layout_index,
                first: current - 1,
                second: two.then_some(current - 2),
            });
        }
        let slot = spread.next_spread?;
        let column = std::iter::once(&self.left)
            .chain(&self.right)
            .find(|col| col.same_chunk(slot))?;
        let count = layouts.entries[column.layout_index].layout.page_count();
        Some(Prefetch {
            layout_index: column.layout_index,
            first: slot.page_index,
            second: (two && slot.page_index + 1 < count).then_some(slot.page_index + 1),
        })
    }
}
