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
use sepia_render::{ImageDecoder, PageRenderer, RenderCacheStats};

use crate::app::toc::ChapterToc;
use crate::frame_log::Trace;
use crate::presentation::{ReadingMode, ScrollMap, ScrollPosition, pair_pages};
use crate::session::PageTarget;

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
    pub target: PageTarget,
    pub prefetch_dir: i8,
}

pub struct RenderResult {
    pub regions: crate::regions::Regions,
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
    spread: bool,
    scroll_map: Option<ScrollMap>,
    chunk_index: usize,
    // Local page numbers repeat in each chunk, even within a single UI generation.
    cache_generation: u64,
    bytes: usize,
    last_used: u64,
    layout: ChapterLayout,
}

struct LayoutCache {
    max_bytes: usize,
    cur_bytes: usize,
    tick: u64,
    entries: Vec<CachedLayout>,
}

impl LayoutCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            cur_bytes: 0,
            tick: 0,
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

    fn clear_inactive_scroll_frames(&mut self, active: usize) {
        for (i, entry) in self.entries.iter_mut().enumerate() {
            if i != active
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
        spread: bool,
    ) -> Option<usize> {
        let pos = self.entries.iter().position(|cl| {
            cl.book_id == book_id
                && cl.spine_index == spine_index
                && cl.chunk_index == chunk_index
                && cl.viewport == *viewport
                && cl.spread == spread
        })?;
        self.tick += 1;
        self.entries[pos].last_used = self.tick;
        Some(pos)
    }

    fn insert(&mut self, mut entry: CachedLayout) -> usize {
        self.tick += 1;
        entry.last_used = self.tick;
        self.cur_bytes = self.cur_bytes.saturating_add(entry.bytes);
        self.entries.push(entry);
        self.entries.len() - 1
    }

    fn evict_to_fit(
        &mut self,
        active: &mut usize,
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
        while total(self, reflow) > self.max_bytes && self.entries.len() > 1 {
            let Some(pos) = self
                .entries
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != *active)
                .min_by_key(|(_, e)| e.last_used)
                .map(|(i, _)| i)
            else {
                break;
            };
            let removed = self.entries.swap_remove(pos);
            self.cur_bytes = self.cur_bytes.saturating_sub(removed.bytes);
            if *active == self.entries.len() {
                *active = pos;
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
                    PageTarget::LastPage => chunk_count - 1,
                    PageTarget::Scroll { chunk, .. }
                    | PageTarget::Index { chunk, .. }
                    | PageTarget::ChunkEnd(chunk) => (*chunk).min(chunk_count - 1),
                };

                let decoder = renderer.set_book(req.book_id, req.book.as_ref());
                renderer.set_subpixel_mode(req.subpixel_mode);
                let spread = req.mode == ReadingMode::Spread;
                let (mut active_idx, layout_reused, layout_elapsed_us) = if let Some(idx) = layouts
                    .find(
                        req.book_id,
                        req.spine_index,
                        chunk_index,
                        &req.params,
                        spread,
                    ) {
                    (idx, true, 0)
                } else {
                    let book_ref = req.book.as_ref();
                    let book_id = req.book_id;
                    let mut sizer = |img: &sepia_core::ImageBlockData| -> Option<(u32, u32)> {
                        probe_image_dims(&mut dim_cache, book_id, book_ref, &decoder, img)
                    };

                    let engine = layout_engine.get_or_insert_with(|| {
                        let font_dir = discover_font_dir();
                        LayoutEngine::new_lazy(font_dir.as_deref())
                    });
                    let Some(mut ch) = reflow.try_layout_chunk(
                        engine,
                        &doc,
                        chunk_index,
                        &req.mode.column_params(&req.params),
                        &mut sizer,
                        &cancelled,
                    ) else {
                        continue;
                    };
                    if spread {
                        pair_pages(&mut ch, req.params.viewport_width_px);
                    }
                    let elapsed = ch.layout_elapsed_us;
                    let bytes = ch.approx_bytes();
                    let idx = layouts.insert(CachedLayout {
                        book_id: req.book_id,
                        spine_index: req.spine_index,
                        viewport: req.params.clone(),
                        spread,
                        scroll_map: None,
                        chunk_index,
                        cache_generation: req.request_id,
                        bytes,
                        last_used: 0,
                        layout: ch,
                    });
                    (idx, false, elapsed)
                };
                layouts.evict_to_fit(&mut active_idx, &shared, &mut reflow);
                layouts.clear_inactive_scroll_frames(active_idx);

                if cancelled() {
                    continue;
                }

                if let Some(sel) = req
                    .selection
                    .as_ref()
                    .filter(|s| s.spine == req.spine_index)
                {
                    let book_ref = req.book.as_ref();
                    let book_id = req.book_id;
                    let mut sizer = |img: &sepia_core::ImageBlockData| -> Option<(u32, u32)> {
                        probe_image_dims(&mut dim_cache, book_id, book_ref, &decoder, img)
                    };
                    let engine = layout_engine.get_or_insert_with(|| {
                        let font_dir = discover_font_dir();
                        LayoutEngine::new_lazy(font_dir.as_deref())
                    });
                    let old_bytes = layouts.entries[active_idx].layout.approx_bytes();
                    let Some(()) = engine.try_populate_block_clusters(
                        &doc,
                        &mut layouts.entries[active_idx].layout,
                        &req.mode.column_params(&req.params),
                        sel.block,
                        &mut sizer,
                        &cancelled,
                    ) else {
                        continue;
                    };
                    let delta = layouts.entries[active_idx]
                        .layout
                        .approx_bytes()
                        .saturating_sub(old_bytes);
                    layouts.entries[active_idx].bytes =
                        layouts.entries[active_idx].bytes.saturating_add(delta);
                    layouts.cur_bytes = layouts.cur_bytes.saturating_add(delta);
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

                let regions = crate::regions::Regions::visible(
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
        PageTarget::LastPage | PageTarget::ChunkEnd(_) => {
            if let Some(map) = map {
                let (_, anchor, pos) = map.scroll_to(chapter, doc, u32::MAX);
                (last, anchor, Some(pos))
            } else {
                (last, chapter.pages[last].first_anchor_in_doc(doc), None)
            }
        }
        PageTarget::Index { page, .. } => {
            let index = (*page).min(last);
            let anchor = chapter.pages[index].first_anchor_in_doc(doc);
            let scroll = map.map(|m| m.at_anchor(&chapter.pages[index], &anchor));
            (index, anchor, scroll)
        }
    }
}
