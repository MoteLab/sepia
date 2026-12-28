use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use cpui::Waker;
use crossbeam_channel::{Receiver, Sender};
use sepia_core::{BookId, BookSource, ChapterDoc, ReadingAnchor, SubpixelMode, ThemePalette};
use sepia_layout::{
    ChapterLayout, DEFAULT_LAYOUT_CACHE_BYTES, LayoutEngine, LayoutParams, ReflowCache,
    discover_font_dir,
};
use sepia_render::{DEFAULT_PAGE_CACHE_BYTES, ImageDecoder, PageRenderer, RenderCacheStats};

use crate::app::toc::ChapterToc;
use crate::frame_log::Trace;
use crate::presentation::{ReadingMode, ScrollMap, ScrollPosition, compose_spread};
use crate::regions::Regions;
use crate::session::{PageSlot, PageTarget, SpreadState};

pub enum WorkerCommand {
    Render(Box<RenderRequest>),
    ReleaseForShelf,
}

pub struct RenderRequest {
    pub selection: Option<crate::search::Selection>,
    pub request_id: u64,
    pub trace: Trace,
    pub book_id: BookId,
    pub book: Arc<dyn BookSource>,
    pub toc_by_spine: Arc<[ChapterToc]>,
    pub spine_index: usize,
    pub layout_generation: u64,
    pub paint_generation: u64,
    pub params: LayoutParams,
    pub palette: ThemePalette,
    pub subpixel_mode: SubpixelMode,
    pub mode: ReadingMode,
    pub scroll: Option<ScrollPosition>,
    pub scroll_anchor_delta: i64,
    pub spread_left_odd: bool,
    pub target: PageTarget,
    pub prefetch_dir: i8,
}

pub struct RenderResult {
    pub regions: Regions,
    pub request_id: u64,
    pub trace: Trace,
    pub book_id: BookId,
    pub spine_index: usize,
    pub chapter_title: String,
    pub layout_generation: u64,
    pub paint_generation: u64,
    pub chunk_index: usize,
    pub chunk_count: usize,
    /// Page numbers are local to the laid-out virtual chunk.
    pub page_index: usize,
    pub page_count: usize,
    pub scroll: Option<ScrollPosition>,
    pub spread: Option<SpreadState>,
    pub anchor: ReadingAnchor,
    pub layout_elapsed_us: u64,
    pub render_elapsed_us: u64,
    pub layout_reused: bool,
    pub from_cache: bool,
    pub stats: RenderCacheStats,
    pub layout_cache_bytes: usize,
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
    pub error: Option<String>,
}

struct CachedLayout {
    book_id: BookId,
    spine_index: usize,
    viewport: LayoutParams,
    scroll_map: Option<ScrollMap>,
    chunk_index: usize,
    // Unique per laid-out chunk so page cache keys never collide across chapters or chunks.
    cache_generation: u64,
    bytes: usize,
    last_used: u64,
    layout: ChapterLayout,
}

struct LayoutCache {
    max_bytes: usize,
    cur_bytes: usize,
    tick: u64,
    next_generation: u64,
    entries: Vec<CachedLayout>,
}

impl LayoutCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            cur_bytes: 0,
            tick: 0,
            next_generation: 1,
            entries: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.cur_bytes = 0;
    }

    fn clear_other_books(&mut self, book_id: BookId) {
        self.entries.retain(|e| {
            let keep = e.book_id == book_id;
            if !keep {
                self.cur_bytes = self.cur_bytes.saturating_sub(e.bytes);
            }
            keep
        });
    }

    fn clear_inactive_scroll_frames(&mut self, active: usize, secondary: Option<usize>) {
        for (i, entry) in self.entries.iter_mut().enumerate() {
            if i != active
                && Some(i) != secondary
                && let Some(map) = &mut entry.scroll_map
            {
                map.clear_frame();
            }
        }
    }

    fn find(
        &mut self,
        book_id: BookId,
        spine_index: usize,
        chunk_index: usize,
        viewport: &LayoutParams,
    ) -> Option<usize> {
        let pos = self.entries.iter().position(|cl| {
            cl.book_id == book_id
                && cl.spine_index == spine_index
                && cl.chunk_index == chunk_index
                && cl.viewport == *viewport
        })?;
        self.tick += 1;
        self.entries[pos].last_used = self.tick;
        Some(pos)
    }

    fn insert(
        &mut self,
        book_id: BookId,
        spine_index: usize,
        chunk_index: usize,
        viewport: LayoutParams,
        layout: ChapterLayout,
    ) -> usize {
        self.tick += 1;
        let cache_generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        let bytes = layout.approx_bytes();
        self.cur_bytes = self.cur_bytes.saturating_add(bytes);
        self.entries.push(CachedLayout {
            book_id,
            spine_index,
            viewport,
            scroll_map: None,
            chunk_index,
            cache_generation,
            bytes,
            last_used: self.tick,
            layout,
        });
        self.entries.len() - 1
    }

    fn evict_to_fit(
        &mut self,
        active: &mut usize,
        mut secondary: Option<&mut usize>,
        shared: &crate::scheduler::Shared,
        reflow: &mut ReflowCache,
    ) {
        let total = |cache: &Self, reflow: &ReflowCache| {
            cache
                .cur_bytes
                .saturating_add(reflow.approx_bytes())
                .saturating_add(shared.doc_cache_bytes())
        };
        if total(self, reflow) <= self.max_bytes {
            return;
        }
        // Under layout budget pressure: evict prefetched neighbor docs first,
        // then non-active chapter layouts, then reflow shaping state.
        shared.evict_prefetch();
        let min_keep = if secondary.is_some() { 2 } else { 1 };
        while total(self, reflow) > self.max_bytes && self.entries.len() > min_keep {
            let sec = secondary.as_deref().copied();
            let Some(pos) = self
                .entries
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != *active && Some(*i) != sec)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(i, _)| i)
            else {
                break;
            };
            let removed = self.entries.swap_remove(pos);
            self.cur_bytes = self.cur_bytes.saturating_sub(removed.bytes);
            let moved_from = self.entries.len();
            if *active == moved_from {
                *active = pos;
            }
            if let Some(sec_idx) = secondary.as_deref_mut()
                && *sec_idx == moved_from
            {
                *sec_idx = pos;
            }
        }
        if total(self, reflow) > self.max_bytes {
            reflow.clear();
        }
    }

    fn total_bytes(&self, shared: &crate::scheduler::Shared, reflow: &ReflowCache) -> usize {
        self.cur_bytes
            .saturating_add(reflow.approx_bytes())
            .saturating_add(shared.doc_cache_bytes())
    }
}

/// Decodes a book's cover resource into a compact display thumbnail (never full-res).
pub fn decode_cover_thumbnail(
    book: &dyn BookSource,
    max_w: u32,
    max_h: u32,
) -> Option<(u32, u32, Arc<[u8]>)> {
    let cover_key = book.metadata().cover_resource.as_deref()?;
    let res = book.load_resource(cover_key).ok()?;
    let is_svg = cover_key.to_ascii_lowercase().ends_with(".svg")
        || res
            .media_type
            .as_deref()
            .is_some_and(|m| m.to_ascii_lowercase().contains("svg"));

    let decoder = ImageDecoder::for_book(book);
    let size = (max_w, max_h);
    let decoded = if is_svg {
        let mut loader = |k: &str| book.load_resource(k).ok().map(|r| r.bytes);
        decoder
            .decode_svg(&res.bytes, cover_key, size, size, Some(&mut loader))
            .ok()?
    } else {
        decoder.decode_raster(&res.bytes, size, size).ok()?
    };
    Some((decoded.width, decoded.height, decoded.rgba))
}

#[allow(clippy::too_many_arguments)]
fn ensure_layout(
    layouts: &mut LayoutCache,
    reflow: &mut ReflowCache,
    layout_engine: &mut Option<LayoutEngine>,
    dim_cache: &mut HashMap<(BookId, String), Option<(u32, u32)>>,
    decoder: &ImageDecoder,
    book_id: BookId,
    book: &dyn BookSource,
    spine_index: usize,
    chunk_index: usize,
    doc: &Arc<ChapterDoc>,
    col_params: &LayoutParams,
    cancelled: &dyn Fn() -> bool,
) -> Option<(usize, bool, u64)> {
    if let Some(idx) = layouts.find(book_id, spine_index, chunk_index, col_params) {
        return Some((idx, true, 0));
    }
    let mut sizer = |img: &sepia_core::ImageBlockData| -> Option<(u32, u32)> {
        probe_image_dims(dim_cache, book_id, book, decoder, img)
    };
    let engine = layout_engine.get_or_insert_with(|| {
        let font_dir = discover_font_dir();
        LayoutEngine::new_lazy(font_dir.as_deref())
    });
    let ch =
        reflow.try_layout_chunk(engine, doc, chunk_index, col_params, &mut sizer, cancelled)?;
    let elapsed = ch.layout_elapsed_us;
    let idx = layouts.insert(book_id, spine_index, chunk_index, col_params.clone(), ch);
    Some((idx, false, elapsed))
}

#[allow(clippy::too_many_arguments)]
fn ensure_selection_clusters(
    selection: Option<&crate::search::Selection>,
    spine_index: usize,
    doc: &ChapterDoc,
    layouts: &mut LayoutCache,
    layout_idx: usize,
    layout_engine: &mut Option<LayoutEngine>,
    dim_cache: &mut HashMap<(BookId, String), Option<(u32, u32)>>,
    decoder: &ImageDecoder,
    book_id: BookId,
    book: &dyn BookSource,
    col_params: &LayoutParams,
    cancelled: &dyn Fn() -> bool,
) -> Option<()> {
    let Some(sel) = selection.filter(|s| s.spine == spine_index) else {
        return Some(());
    };
    let mut sizer = |img: &sepia_core::ImageBlockData| -> Option<(u32, u32)> {
        probe_image_dims(dim_cache, book_id, book, decoder, img)
    };
    let engine = layout_engine.get_or_insert_with(|| {
        let font_dir = discover_font_dir();
        LayoutEngine::new_lazy(font_dir.as_deref())
    });
    let old_bytes = layouts.entries[layout_idx].layout.approx_bytes();
    engine.try_populate_block_clusters(
        doc,
        &mut layouts.entries[layout_idx].layout,
        col_params,
        sel.block,
        &mut sizer,
        cancelled,
    )?;
    let delta = layouts.entries[layout_idx]
        .layout
        .approx_bytes()
        .saturating_sub(old_bytes);
    layouts.entries[layout_idx].bytes = layouts.entries[layout_idx].bytes.saturating_add(delta);
    layouts.cur_bytes = layouts.cur_bytes.saturating_add(delta);
    Some(())
}

fn advance_slot(
    spine_index: usize,
    chunk_index: usize,
    page_index: usize,
    page_count: usize,
    chunk_count: usize,
    spine_len: usize,
) -> Option<PageSlot> {
    if page_index + 1 < page_count {
        Some(PageSlot {
            spine_index,
            chunk_index,
            page_index: page_index + 1,
        })
    } else if chunk_index + 1 < chunk_count {
        Some(PageSlot {
            spine_index,
            chunk_index: chunk_index + 1,
            page_index: 0,
        })
    } else if spine_index + 1 < spine_len {
        Some(PageSlot {
            spine_index: spine_index + 1,
            chunk_index: 0,
            page_index: 0,
        })
    } else {
        None
    }
}

fn align_spread_left(col_page: usize, odd_parity: bool) -> usize {
    if odd_parity && col_page > 0 {
        ((col_page - 1) & !1) + 1
    } else {
        col_page & !1
    }
}

pub fn spawn_render_worker(
    shared: crate::scheduler::Shared,
    cmd_rx: Receiver<WorkerCommand>,
    res_tx: Sender<RenderResult>,
    latest_request: Arc<AtomicU64>,
    waker: Waker,
    preload_fonts: bool,
) {
    thread::Builder::new()
        .name("sepia-render-worker".into())
        .spawn(move || {
            let mut layout_engine = preload_fonts.then(|| {
                let font_dir = discover_font_dir();
                LayoutEngine::new_lazy(font_dir.as_deref())
            });
            let mut renderer = PageRenderer::default();
            let mut reflow = ReflowCache::default();
            let mut layouts = LayoutCache::new(DEFAULT_LAYOUT_CACHE_BYTES);
            let mut dim_cache: HashMap<(BookId, String), Option<(u32, u32)>> = HashMap::new();
            let mut last_book: Option<BookId> = None;
            let mut last_fonts: Option<sepia_core::TypographyConfig> = None;

            while let Ok(mut cmd) = cmd_rx.recv() {
                // Coalesce burst requests (rapid page flips / window resize drags).
                while let Ok(newer) = cmd_rx.try_recv() {
                    cmd = newer;
                }
                let mut req = match cmd {
                    WorkerCommand::ReleaseForShelf => {
                        renderer.release_for_shelf();
                        layout_engine = None;
                        layouts.clear();
                        reflow.clear();
                        dim_cache.clear();
                        shared.clear_other_books(None);
                        last_book = None;
                        last_fonts = None;
                        continue;
                    }
                    WorkerCommand::Render(req) => *req,
                };
                let cancelled = || latest_request.load(Ordering::Relaxed) != req.request_id;
                if cancelled() {
                    continue;
                }

                if let Some(trace) = &mut req.trace {
                    trace.worker_started();
                }
                // Shaped runs and the engine both own font data. Switching
                // families should release the previous files even mid-book.
                let fonts = &req.params.typography;
                if last_fonts
                    .as_ref()
                    .is_some_and(|old| !old.same_fonts(fonts))
                {
                    layouts.clear();
                    reflow.clear();
                    layout_engine = None;
                    renderer = PageRenderer::default();
                    last_fonts = None;
                }
                last_fonts.get_or_insert_with(|| fonts.clone());
                if last_book != Some(req.book_id) {
                    layouts.clear_other_books(req.book_id);
                    reflow.clear();
                    dim_cache.retain(|(id, _), _| *id == req.book_id);
                    shared.clear_other_books(Some(req.book_id));
                    last_book = Some(req.book_id);
                }
                let doc = match shared.load(req.book_id, req.book.as_ref(), req.spine_index) {
                    Ok(doc) => doc,
                    Err(err_msg) => {
                        if let Some(trace) = &mut req.trace {
                            trace.worker_finished();
                        }
                        let _ = res_tx.send(RenderResult {
                            request_id: req.request_id,
                            trace: req.trace,
                            book_id: req.book_id,
                            spine_index: req.spine_index,
                            chapter_title: String::new(),
                            layout_generation: req.layout_generation,
                            paint_generation: req.paint_generation,
                            chunk_index: 0,
                            chunk_count: 1,
                            page_index: 0,
                            page_count: 1,
                            scroll: None,
                            spread: None,
                            anchor: ReadingAnchor::start_of(""),
                            layout_elapsed_us: 0,
                            render_elapsed_us: 0,
                            layout_reused: false,
                            from_cache: false,
                            stats: renderer.stats(),
                            layout_cache_bytes: layouts.total_bytes(&shared, &reflow),
                            width: 0,
                            height: 0,
                            rgba: Arc::from([]),
                            regions: Default::default(),
                            error: Some(err_msg),
                        });
                        waker.wake();
                        continue;
                    }
                };

                if cancelled() {
                    continue;
                }

                if let Some(toc) = req.toc_by_spine.get(req.spine_index) {
                    toc.resolve_sections(&doc);
                }
                let chunk_count = doc.virtual_chunks.len().max(1);
                let chunk_index = match &mut req.target {
                    PageTarget::Anchor {
                        anchor,
                        preserve_exact,
                    } => {
                        // Only externally supplied progress and fragment IDs need recovery.
                        // During reflow the current anchor already belongs to this document.
                        if !*preserve_exact {
                            let (block, offset) = doc.resolve_anchor(anchor);
                            let mut resolved = doc.anchor_at(block, offset);
                            resolved.inline_offset = anchor.inline_offset;
                            *anchor = resolved;
                        }
                        doc.chunk_for_position(anchor.block_index, anchor.byte_offset)
                    }
                    PageTarget::LastPage | PageTarget::SpreadLast | PageTarget::SpreadPrev => {
                        chunk_count - 1
                    }
                    PageTarget::Scroll { chunk, .. }
                    | PageTarget::Index { chunk, .. }
                    | PageTarget::SpreadPage { chunk, .. }
                    | PageTarget::SpreadTail(chunk)
                    | PageTarget::SpreadPrevChunk(chunk)
                    | PageTarget::ChunkEnd(chunk) => (*chunk).min(chunk_count - 1),
                };

                let decoder = renderer.set_book(req.book_id, req.book.as_ref());
                renderer.set_viewport(req.params.viewport_width_px, req.params.viewport_height_px);
                renderer.set_subpixel_mode(req.subpixel_mode);
                let col_params = req.mode.column_params(&req.params);

                // Obsolete viewport layouts can hold a full scroll frame and
                // thousands of positioned glyphs. Keep the reusable shaping
                // state for the active chunk while rebreaking its lines.
                if let Some(previous) = layouts.entries.first()
                    && (previous.viewport.viewport_width_px != col_params.viewport_width_px
                        || previous.viewport.viewport_height_px != col_params.viewport_height_px
                        || previous.viewport.scale_factor != col_params.scale_factor)
                {
                    layouts.clear();
                }
                if req.mode == ReadingMode::Spread {
                    let Some((mut left_idx, mut layout_reused, mut layout_elapsed_us)) =
                        ensure_layout(
                            &mut layouts,
                            &mut reflow,
                            &mut layout_engine,
                            &mut dim_cache,
                            &decoder,
                            req.book_id,
                            req.book.as_ref(),
                            req.spine_index,
                            chunk_index,
                            &doc,
                            &col_params,
                            &cancelled,
                        )
                    else {
                        continue;
                    };

                    let mut left_spine = req.spine_index;
                    let mut left_chunk = chunk_index;
                    let mut left_doc = doc;
                    let mut left_col_count = layouts.entries[left_idx].layout.page_count();

                    let (left_col_page, anchor) = match &req.target {
                        PageTarget::Anchor { anchor, .. } => {
                            let col_page = layouts.entries[left_idx].layout.page_for_anchor(anchor);
                            (
                                align_spread_left(col_page, req.spread_left_odd),
                                anchor.clone(),
                            )
                        }
                        PageTarget::Index { page, .. } => {
                            let col = (*page)
                                .saturating_mul(2)
                                .min(left_col_count.saturating_sub(1) & !1);
                            let a = layouts.entries[left_idx].layout.pages[col]
                                .first_anchor_in_doc(&left_doc);
                            (col, a)
                        }
                        PageTarget::SpreadPage { col_page, .. } => {
                            let col = (*col_page).min(left_col_count.saturating_sub(1));
                            let a = layouts.entries[left_idx].layout.pages[col]
                                .first_anchor_in_doc(&left_doc);
                            (col, a)
                        }
                        PageTarget::LastPage | PageTarget::ChunkEnd(_) => {
                            let col = left_col_count.saturating_sub(1) & !1;
                            let a = layouts.entries[left_idx].layout.pages[col]
                                .first_anchor_in_doc(&left_doc);
                            (col, a)
                        }
                        PageTarget::SpreadTail(_) | PageTarget::SpreadLast => {
                            let col = left_col_count.saturating_sub(1);
                            let a = layouts.entries[left_idx].layout.pages[col]
                                .first_anchor_in_doc(&left_doc);
                            (col, a)
                        }
                        PageTarget::SpreadPrev | PageTarget::SpreadPrevChunk(_) => {
                            if left_col_count >= 2 {
                                let col = left_col_count - 2;
                                let a = layouts.entries[left_idx].layout.pages[col]
                                    .first_anchor_in_doc(&left_doc);
                                (col, a)
                            } else {
                                // A single-page chapter/chunk goes on the right half if an earlier
                                // page exists to pair on the left.
                                let earlier = if left_chunk > 0 {
                                    Some((left_spine, left_chunk - 1, left_doc.clone()))
                                } else if left_spine > 0 {
                                    shared
                                        .load_secondary(
                                            req.book_id,
                                            req.book.as_ref(),
                                            left_spine - 1,
                                        )
                                        .ok()
                                        .map(|prev_doc| {
                                            let prev_chunk =
                                                prev_doc.virtual_chunks.len().saturating_sub(1);
                                            (left_spine - 1, prev_chunk, prev_doc)
                                        })
                                } else {
                                    None
                                };
                                if let Some((prev_spine, prev_chunk, prev_doc)) = earlier {
                                    if let Some(toc) = req.toc_by_spine.get(prev_spine) {
                                        toc.resolve_sections(&prev_doc);
                                    }
                                    let Some((prev_idx, prev_reused, prev_elapsed)) = ensure_layout(
                                        &mut layouts,
                                        &mut reflow,
                                        &mut layout_engine,
                                        &mut dim_cache,
                                        &decoder,
                                        req.book_id,
                                        req.book.as_ref(),
                                        prev_spine,
                                        prev_chunk,
                                        &prev_doc,
                                        &col_params,
                                        &cancelled,
                                    ) else {
                                        continue;
                                    };
                                    layout_reused &= prev_reused;
                                    layout_elapsed_us =
                                        layout_elapsed_us.saturating_add(prev_elapsed);
                                    left_spine = prev_spine;
                                    left_chunk = prev_chunk;
                                    left_doc = prev_doc;
                                    left_idx = prev_idx;
                                    left_col_count = layouts.entries[left_idx].layout.page_count();
                                    let col = left_col_count.saturating_sub(1);
                                    let a = layouts.entries[left_idx].layout.pages[col]
                                        .first_anchor_in_doc(&left_doc);
                                    (col, a)
                                } else {
                                    let a = layouts.entries[left_idx].layout.pages[0]
                                        .first_anchor_in_doc(&left_doc);
                                    (0, a)
                                }
                            }
                        }
                        PageTarget::Scroll { .. } => {
                            let a = layouts.entries[left_idx].layout.pages[0]
                                .first_anchor_in_doc(&left_doc);
                            (0, a)
                        }
                    };

                    let left_chunk_count = left_doc.virtual_chunks.len().max(1);
                    let spine_len = req.book.spine().len();
                    let right_slot = advance_slot(
                        left_spine,
                        left_chunk,
                        left_col_page,
                        left_col_count,
                        left_chunk_count,
                        spine_len,
                    );

                    let (mut right_info, next_spread) = if let Some(rs) = right_slot {
                        if rs.spine_index == left_spine && rs.chunk_index == left_chunk {
                            let next = advance_slot(
                                rs.spine_index,
                                rs.chunk_index,
                                rs.page_index,
                                left_col_count,
                                left_chunk_count,
                                spine_len,
                            );
                            (Some((rs, left_doc.clone(), left_idx)), next)
                        } else {
                            let rdoc = if rs.spine_index == left_spine {
                                Some(left_doc.clone())
                            } else {
                                shared
                                    .load_secondary(req.book_id, req.book.as_ref(), rs.spine_index)
                                    .ok()
                            };
                            if let Some(rdoc) = rdoc {
                                if let Some(toc) = req.toc_by_spine.get(rs.spine_index) {
                                    toc.resolve_sections(&rdoc);
                                }
                                let Some((ridx, r_reused, r_elapsed)) = ensure_layout(
                                    &mut layouts,
                                    &mut reflow,
                                    &mut layout_engine,
                                    &mut dim_cache,
                                    &decoder,
                                    req.book_id,
                                    req.book.as_ref(),
                                    rs.spine_index,
                                    rs.chunk_index,
                                    &rdoc,
                                    &col_params,
                                    &cancelled,
                                ) else {
                                    continue;
                                };
                                layout_reused &= r_reused;
                                layout_elapsed_us = layout_elapsed_us.saturating_add(r_elapsed);
                                let r_pages = layouts.entries[ridx].layout.page_count();
                                let r_chunks = rdoc.virtual_chunks.len().max(1);
                                let next = advance_slot(
                                    rs.spine_index,
                                    rs.chunk_index,
                                    rs.page_index,
                                    r_pages,
                                    r_chunks,
                                    spine_len,
                                );
                                (Some((rs, rdoc, ridx)), next)
                            } else {
                                // Keep the current left page readable even if the next chapter is broken.
                                (None, Some(rs))
                            }
                        }
                    } else {
                        (None, None)
                    };

                    let mut distinct_right = right_info
                        .as_ref()
                        .and_then(|(_, _, ridx)| (*ridx != left_idx).then_some(*ridx));
                    layouts.evict_to_fit(
                        &mut left_idx,
                        distinct_right.as_mut(),
                        &shared,
                        &mut reflow,
                    );
                    if let (Some((_, _, ridx)), Some(updated)) = (&mut right_info, distinct_right) {
                        *ridx = updated;
                    } else if let Some((_, _, ridx)) = &mut right_info {
                        *ridx = left_idx;
                    }
                    layouts.clear_inactive_scroll_frames(left_idx, distinct_right);

                    if cancelled() {
                        continue;
                    }

                    if ensure_selection_clusters(
                        req.selection.as_ref(),
                        left_spine,
                        &left_doc,
                        &mut layouts,
                        left_idx,
                        &mut layout_engine,
                        &mut dim_cache,
                        &decoder,
                        req.book_id,
                        req.book.as_ref(),
                        &col_params,
                        &cancelled,
                    )
                    .is_none()
                    {
                        continue;
                    }
                    if let Some((rs, rdoc, ridx)) = &right_info
                        && *ridx != left_idx
                        && ensure_selection_clusters(
                            req.selection.as_ref(),
                            rs.spine_index,
                            rdoc,
                            &mut layouts,
                            *ridx,
                            &mut layout_engine,
                            &mut dim_cache,
                            &decoder,
                            req.book_id,
                            req.book.as_ref(),
                            &col_params,
                            &cancelled,
                        )
                        .is_none()
                    {
                        continue;
                    }

                    let left_gen = layouts.entries[left_idx].cache_generation;
                    let right_gen = right_info
                        .as_ref()
                        .map(|(_, _, ridx)| layouts.entries[*ridx].cache_generation);
                    if let Some(rgen) = right_gen.filter(|&g| g != left_gen) {
                        renderer.retain_generations(&[left_gen, rgen], req.paint_generation);
                    } else {
                        renderer.retain_generation(left_gen, req.paint_generation);
                    }

                    let mut regions = Regions::default();
                    let left_layout = &layouts.entries[left_idx].layout;
                    let page_h = left_layout.viewport_height_px as f32;
                    let margin_y_px = left_layout.margin_y_px;
                    regions.append_page(
                        &left_doc,
                        left_layout,
                        left_col_page,
                        0.0,
                        0.0,
                        0.0..page_h,
                        req.selection.as_ref().filter(|s| s.spine == left_spine),
                    );
                    if let Some((rs, rdoc, ridx)) = &right_info {
                        let dx = req
                            .params
                            .viewport_width_px
                            .saturating_sub(col_params.viewport_width_px)
                            as f32;
                        let right_layout = &layouts.entries[*ridx].layout;
                        regions.append_page(
                            rdoc,
                            right_layout,
                            rs.page_index,
                            dx,
                            0.0,
                            0.0..page_h,
                            req.selection.as_ref().filter(|s| s.spine == rs.spine_index),
                        );
                    }

                    let book_ref = req.book.as_ref();
                    let mut res_loader =
                        |key: &str| book_ref.load_resource(key).ok().map(|r| r.bytes);
                    let Some(left_rendered) = renderer.try_render_page(
                        &layouts.entries[left_idx].layout,
                        left_col_page,
                        req.palette,
                        (left_gen, req.paint_generation),
                        Some(&mut res_loader),
                        &cancelled,
                    ) else {
                        continue;
                    };
                    let right_rendered = if let Some((rs, _, ridx)) = &right_info {
                        let rgen = layouts.entries[*ridx].cache_generation;
                        let mut r_loader =
                            |key: &str| book_ref.load_resource(key).ok().map(|r| r.bytes);
                        let Some(page) = renderer.try_render_page(
                            &layouts.entries[*ridx].layout,
                            rs.page_index,
                            req.palette,
                            (rgen, req.paint_generation),
                            Some(&mut r_loader),
                            &cancelled,
                        ) else {
                            continue;
                        };
                        Some(page)
                    } else {
                        None
                    };
                    if cancelled() {
                        continue;
                    }

                    let rendered = compose_spread(
                        &left_rendered,
                        right_rendered.as_ref(),
                        req.params.viewport_width_px,
                        margin_y_px,
                        req.palette,
                    );
                    let parity = left_col_page % 2;
                    let spread_page_index = (left_col_page + parity) / 2;
                    let spread_page_count = (left_col_count + parity).div_ceil(2);
                    let spread_state = SpreadState {
                        left_page: left_col_page,
                        left_page_count: left_col_count,
                        next_spread,
                    };

                    if let Some(trace) = &mut req.trace {
                        trace.worker_finished();
                    }
                    let _ = res_tx.send(RenderResult {
                        request_id: req.request_id,
                        trace: req.trace,
                        book_id: req.book_id,
                        spine_index: left_spine,
                        chapter_title: left_doc.title.clone(),
                        layout_generation: req.layout_generation,
                        paint_generation: req.paint_generation,
                        chunk_index: left_chunk,
                        chunk_count: left_chunk_count,
                        page_index: spread_page_index,
                        page_count: spread_page_count,
                        scroll: None,
                        spread: Some(spread_state),
                        anchor,
                        layout_elapsed_us,
                        render_elapsed_us: rendered.render_elapsed_us,
                        layout_reused,
                        from_cache: rendered.from_cache,
                        stats: renderer.stats(),
                        layout_cache_bytes: layouts.total_bytes(&shared, &reflow),
                        width: rendered.width,
                        height: rendered.height,
                        rgba: rendered.rgba,
                        regions,
                        error: None,
                    });
                    waker.wake();

                    // P2 prefetch for the next spread's columns without evicting either visible half.
                    let skip_prefetch = || cancelled() || shared.interaction_pending();
                    let col_bytes = left_rendered.rgba.len();
                    if req.prefetch_dir != 0
                        && col_bytes.saturating_mul(3) <= DEFAULT_PAGE_CACHE_BYTES
                        && !skip_prefetch()
                    {
                        let targets: Vec<(usize, u64, usize)> = if req.prefetch_dir > 0 {
                            if let Some(ns) = next_spread {
                                let target_idx = if ns.spine_index == left_spine
                                    && ns.chunk_index == left_chunk
                                {
                                    Some((left_idx, left_gen))
                                } else if let Some((rs, _, ridx)) = &right_info
                                    && ns.spine_index == rs.spine_index
                                    && ns.chunk_index == rs.chunk_index
                                {
                                    Some((*ridx, layouts.entries[*ridx].cache_generation))
                                } else {
                                    None
                                };
                                if let Some((idx, layout_gen)) = target_idx {
                                    let count = layouts.entries[idx].layout.page_count();
                                    let mut list = vec![(idx, layout_gen, ns.page_index)];
                                    if ns.page_index + 1 < count
                                        && col_bytes.saturating_mul(4) <= DEFAULT_PAGE_CACHE_BYTES
                                    {
                                        list.push((idx, layout_gen, ns.page_index + 1));
                                    }
                                    list
                                } else {
                                    Vec::new()
                                }
                            } else {
                                Vec::new()
                            }
                        } else if left_col_page >= 2 {
                            let mut list = vec![(left_idx, left_gen, left_col_page - 1)];
                            if col_bytes.saturating_mul(4) <= DEFAULT_PAGE_CACHE_BYTES {
                                list.push((left_idx, left_gen, left_col_page - 2));
                            }
                            list
                        } else {
                            Vec::new()
                        };
                        for (idx, layout_gen, page) in targets {
                            if skip_prefetch() {
                                break;
                            }
                            let chapter = &layouts.entries[idx].layout;
                            let mut prefetch_loader =
                                |key: &str| book_ref.load_resource(key).ok().map(|r| r.bytes);
                            let _ = renderer.try_prefetch_page(
                                chapter,
                                page,
                                req.palette,
                                (layout_gen, req.paint_generation),
                                Some(&mut prefetch_loader),
                                &skip_prefetch,
                            );
                        }
                    }
                    shared.finished_prefetch(req.request_id);
                    continue;
                }

                let Some((mut active_idx, layout_reused, layout_elapsed_us)) = ensure_layout(
                    &mut layouts,
                    &mut reflow,
                    &mut layout_engine,
                    &mut dim_cache,
                    &decoder,
                    req.book_id,
                    req.book.as_ref(),
                    req.spine_index,
                    chunk_index,
                    &doc,
                    &col_params,
                    &cancelled,
                ) else {
                    continue;
                };
                layouts.evict_to_fit(&mut active_idx, None, &shared, &mut reflow);
                layouts.clear_inactive_scroll_frames(active_idx, None);

                if cancelled() {
                    continue;
                }

                if ensure_selection_clusters(
                    req.selection.as_ref(),
                    req.spine_index,
                    &doc,
                    &mut layouts,
                    active_idx,
                    &mut layout_engine,
                    &mut dim_cache,
                    &decoder,
                    req.book_id,
                    req.book.as_ref(),
                    &col_params,
                    &cancelled,
                )
                .is_none()
                {
                    continue;
                }

                let cached = &mut layouts.entries[active_idx];
                let chapter = &cached.layout;
                let page_count = chapter.page_count();
                if req.mode == ReadingMode::Scroll {
                    let old_map_bytes = cached
                        .scroll_map
                        .as_ref()
                        .map_or(0, ScrollMap::approx_bytes);
                    cached
                        .scroll_map
                        .get_or_insert_with(|| ScrollMap::new(chapter));
                    let new_map_bytes = cached
                        .scroll_map
                        .as_ref()
                        .map_or(0, ScrollMap::approx_bytes);
                    cached.bytes = cached
                        .bytes
                        .saturating_sub(old_map_bytes)
                        .saturating_add(new_map_bytes);
                } else if let Some(old_map) = cached.scroll_map.take() {
                    cached.bytes = cached.bytes.saturating_sub(old_map.approx_bytes());
                }
                let map = cached.scroll_map.as_mut();
                let (page_index, anchor, scroll) = locate(&req, chapter, &doc, map.as_deref());

                let regions = Regions::visible(
                    &doc,
                    chapter,
                    page_index,
                    map.as_deref().zip(scroll),
                    req.selection
                        .as_ref()
                        .filter(|s| s.spine == req.spine_index),
                );
                renderer.retain_generation(cached.cache_generation, req.paint_generation);
                let book_ref = req.book.as_ref();
                let mut res_loader = |key: &str| book_ref.load_resource(key).ok().map(|r| r.bytes);
                let mut render = |index| {
                    renderer.try_render_page(
                        chapter,
                        index,
                        req.palette,
                        (cached.cache_generation, req.paint_generation),
                        Some(&mut res_loader),
                        &cancelled,
                    )
                };
                let rendered = if let (Some(map), Some(pos)) = (map, scroll) {
                    let Some(view) =
                        map.render(chapter, pos, req.palette, req.paint_generation, &mut render)
                    else {
                        continue;
                    };
                    view
                } else {
                    let Some(view) = render(page_index) else {
                        continue;
                    };
                    view
                };
                if cancelled() {
                    continue;
                }

                let cache_generation = cached.cache_generation;
                if let Some(trace) = &mut req.trace {
                    trace.worker_finished();
                }
                let _ = res_tx.send(RenderResult {
                    request_id: req.request_id,
                    trace: req.trace,
                    book_id: req.book_id,
                    spine_index: req.spine_index,
                    chapter_title: doc.title.clone(),
                    layout_generation: req.layout_generation,
                    paint_generation: req.paint_generation,
                    chunk_index,
                    chunk_count,
                    page_index,
                    page_count,
                    scroll,
                    spread: None,
                    anchor,
                    layout_elapsed_us,
                    render_elapsed_us: rendered.render_elapsed_us,
                    layout_reused,
                    from_cache: rendered.from_cache,
                    stats: renderer.stats(),
                    layout_cache_bytes: layouts.total_bytes(&shared, &reflow),
                    width: rendered.width,
                    height: rendered.height,
                    rgba: rendered.rgba,
                    regions,
                    error: None,
                });
                waker.wake();

                // P2 prefetch: pre-render adjacent page into L2 cache if budget allows
                // without evicting the visible page and no newer request arrived.
                let skip_prefetch = || cancelled() || shared.interaction_pending();
                if scroll.is_none() && req.prefetch_dir != 0 && !skip_prefetch() {
                    let next_page = (page_index as isize + req.prefetch_dir as isize)
                        .clamp(0, page_count.saturating_sub(1) as isize)
                        as usize;
                    if next_page != page_index {
                        let chapter = &layouts.entries[active_idx].layout;
                        let mut prefetch_loader =
                            |key: &str| book_ref.load_resource(key).ok().map(|r| r.bytes);
                        let _ = renderer.try_prefetch_page(
                            chapter,
                            next_page,
                            req.palette,
                            (cache_generation, req.paint_generation),
                            Some(&mut prefetch_loader),
                            &skip_prefetch,
                        );
                    }
                }
                shared.finished_prefetch(req.request_id);
            }
        })
        .expect("spawn render worker");
}

fn probe_image_dims(
    dim_cache: &mut HashMap<(BookId, String), Option<(u32, u32)>>,
    book_id: BookId,
    book: &dyn BookSource,
    decoder: &ImageDecoder,
    img: &sepia_core::ImageBlockData,
) -> Option<(u32, u32)> {
    if img.is_svg
        && let Some(inline) = img.inline_svg.as_deref()
    {
        return decoder.probe_dimensions(inline.as_bytes(), true).ok();
    }
    let cache_key = (book_id, img.resource_key.clone());
    if let Some(&cached) = dim_cache.get(&cache_key) {
        return cached;
    }
    let dims = book
        .load_resource(&img.resource_key)
        .ok()
        .and_then(|res| decoder.probe_dimensions(&res.bytes, img.is_svg).ok());
    if dim_cache.len() > 256 {
        dim_cache.clear();
    }
    dim_cache.insert(cache_key, dims);
    dims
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
