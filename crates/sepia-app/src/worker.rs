use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use cpui::Waker;
use crossbeam_channel::{Receiver, Sender};
use sepia_core::{BookId, BookSource, ChapterDoc, ReadingAnchor, ThemePalette};
use sepia_layout::{ChapterLayout, LayoutEngine, LayoutParams, ReflowCache, discover_font_dir};
use sepia_render::{ImageDecoder, PageRenderer, RenderCacheStats};

use crate::frame_log::Trace;
use crate::presentation::{ReadingMode, ScrollMap, ScrollPosition, pair_pages};
use crate::session::PageTarget;

pub struct RenderRequest {
    pub request_id: u64,
    pub trace: Trace,
    pub book_id: BookId,
    pub book: Arc<dyn BookSource>,
    pub spine_index: usize,
    pub layout_generation: u64,
    pub paint_generation: u64,
    pub params: LayoutParams,
    pub palette: ThemePalette,
    pub mode: ReadingMode,
    pub scroll: Option<ScrollPosition>,
    pub target: PageTarget,
    pub prefetch_dir: i8,
}

pub struct RenderResult {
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
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
    pub error: Option<String>,
}

struct CachedDoc {
    book_id: BookId,
    spine_index: usize,
    doc: Arc<ChapterDoc>,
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
    layout: ChapterLayout,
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
    cmd_rx: Receiver<RenderRequest>,
    res_tx: Sender<RenderResult>,
    latest_request: Arc<AtomicU64>,
    waker: Waker,
) {
    thread::Builder::new()
        .name("sepia-render-worker".into())
        .spawn(move || {
            let font_dir = discover_font_dir();
            let mut layout_engine = LayoutEngine::new(font_dir.as_deref());
            let mut renderer = PageRenderer::default();
            let mut reflow = ReflowCache::default();
            let mut doc_cache: Vec<CachedDoc> = Vec::new();
            let mut cached_layout: Option<CachedLayout> = None;
            let mut dim_cache: HashMap<(BookId, String), Option<(u32, u32)>> = HashMap::new();

            while let Ok(mut req) = cmd_rx.recv() {
                // Coalesce burst requests (rapid page flips / window resize drags).
                while let Ok(newer) = cmd_rx.try_recv() {
                    req = newer;
                }
                let cancelled = || latest_request.load(Ordering::Relaxed) != req.request_id;
                if cancelled() {
                    continue;
                }

                if let Some(trace) = &mut req.trace {
                    trace.worker_started();
                }
                let doc = match load_or_get_doc(
                    &mut doc_cache,
                    req.book_id,
                    req.spine_index,
                    req.book.as_ref(),
                ) {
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
                            width: 0,
                            height: 0,
                            rgba: Arc::from([]),
                            error: Some(err_msg),
                        });
                        waker.wake();
                        continue;
                    }
                };

                if cancelled() {
                    continue;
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
                let spread = req.mode == ReadingMode::Spread;
                let (layout_reused, layout_elapsed_us) = match &cached_layout {
                    Some(cl)
                        if cl.book_id == req.book_id
                            && cl.spine_index == req.spine_index
                            && cl.chunk_index == chunk_index
                            && cl.viewport == req.params
                            && cl.spread == spread =>
                    {
                        (true, 0)
                    }
                    _ => {
                        let book_ref = req.book.as_ref();
                        let book_id = req.book_id;
                        let mut sizer =
                            |img: &sepia_core::ImageBlockData| -> Option<(u32, u32)> {
                                if img.is_svg
                                    && let Some(inline) = img.inline_svg.as_deref()
                                {
                                    return decoder.probe_dimensions(inline.as_bytes(), true).ok();
                                }
                                let cache_key = (book_id, img.resource_key.clone());
                                if let Some(&cached) = dim_cache.get(&cache_key) {
                                    return cached;
                                }
                                let dims = book_ref.load_resource(&img.resource_key).ok().and_then(
                                    |res| decoder.probe_dimensions(&res.bytes, img.is_svg).ok(),
                                );
                                if dim_cache.len() > 256 {
                                    dim_cache.clear();
                                }
                                dim_cache.insert(cache_key, dims);
                                dims
                            };

                        let mut ch = reflow.layout_chunk(
                            &mut layout_engine,
                            &doc,
                            chunk_index,
                            &req.mode.column_params(&req.params),
                            &mut sizer,
                        );
                        if spread {
                            pair_pages(&mut ch, req.params.viewport_width_px);
                        }
                        let elapsed = ch.layout_elapsed_us;
                        cached_layout = Some(CachedLayout {
                            book_id: req.book_id,
                            spine_index: req.spine_index,
                            viewport: req.params.clone(),
                            spread,
                            scroll_map: None,
                            chunk_index,
                            cache_generation: req.request_id,
                            layout: ch,
                        });
                        (false, elapsed)
                    }
                };

                if cancelled() {
                    continue;
                }

                let cached = cached_layout.as_mut().unwrap();
                let chapter = &cached.layout;
                let page_count = chapter.page_count();
                let map = (req.mode == ReadingMode::Scroll).then(|| {
                    cached
                        .scroll_map
                        .get_or_insert_with(|| ScrollMap::new(chapter))
                });
                let (page_index, anchor, scroll) =
                    locate(&req.target, chapter, &doc, map.as_deref(), req.scroll);

                renderer.retain_generation(cached.cache_generation, req.paint_generation);
                let book_ref = req.book.as_ref();
                let mut res_loader = |key: &str| book_ref.load_resource(key).ok().map(|r| r.bytes);
                let mut render = |index| {
                    renderer.render_page_with_resources(
                        chapter,
                        index,
                        req.palette,
                        cached.cache_generation,
                        req.paint_generation,
                        Some(&mut res_loader),
                    )
                };
                let rendered = if let (Some(map), Some(pos)) = (map, scroll) {
                    let Some(view) = map.render(chapter, pos, req.palette, |index| {
                        (!cancelled()).then(|| render(index))
                    }) else {
                        continue;
                    };
                    view
                } else {
                    render(page_index)
                };
                if cancelled() {
                    continue;
                }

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
                    width: rendered.width,
                    height: rendered.height,
                    rgba: rendered.rgba,
                    error: None,
                });
                waker.wake();

                // P2 prefetch: pre-render adjacent page into L2 cache if no newer request arrived.
                if scroll.is_none() && req.prefetch_dir != 0 && !cancelled() {
                    let next_page = (page_index as isize + req.prefetch_dir as isize)
                        .clamp(0, page_count.saturating_sub(1) as isize)
                        as usize;
                    if next_page != page_index {
                        let mut prefetch_loader =
                            |key: &str| book_ref.load_resource(key).ok().map(|r| r.bytes);
                        let _ = renderer.render_page_with_resources(
                            chapter,
                            next_page,
                            req.palette,
                            cached.cache_generation,
                            req.paint_generation,
                            Some(&mut prefetch_loader),
                        );
                    }
                }
            }
        })
        .expect("spawn render worker");
}

fn load_or_get_doc(
    cache: &mut Vec<CachedDoc>,
    book_id: BookId,
    spine_index: usize,
    book: &dyn BookSource,
) -> Result<Arc<ChapterDoc>, String> {
    if let Some(pos) = cache
        .iter()
        .position(|c| c.book_id == book_id && c.spine_index == spine_index)
    {
        let entry = cache.remove(pos);
        let doc = Arc::clone(&entry.doc);
        cache.push(entry);
        return Ok(doc);
    }

    let doc = Arc::new(book.load_chapter(spine_index).map_err(|e| e.to_string())?);
    if cache.len() >= 3 {
        cache.remove(0);
    }
    cache.push(CachedDoc {
        book_id,
        spine_index,
        doc: Arc::clone(&doc),
    });
    Ok(doc)
}

fn locate(
    target: &PageTarget,
    chapter: &ChapterLayout,
    doc: &ChapterDoc,
    map: Option<&ScrollMap>,
    previous: Option<ScrollPosition>,
) -> (usize, ReadingAnchor, Option<ScrollPosition>) {
    let last = chapter.page_count() - 1;
    match target {
        PageTarget::Anchor { anchor, .. } => {
            let index = chapter.page_for_anchor(anchor);
            // Preserve sub-line scroll on a repaint. A reflow discards the
            // old pixel offset and resolves the same UTF-8 position again.
            let scroll =
                map.map(|m| previous.unwrap_or_else(|| m.at_anchor(&chapter.pages[index], anchor)));
            (index, anchor.clone(), scroll)
        }
        PageTarget::Scroll { offset, .. } => {
            let map = map.expect("pixel offsets only apply to scroll mode");
            let pos = map.position(*offset);
            let (index, anchor) = map.anchor(chapter, doc, pos);
            (index, anchor, Some(pos))
        }
        PageTarget::LastPage | PageTarget::ChunkEnd(_) => {
            if let Some(map) = map {
                let pos = map.position(u32::MAX);
                let (_, anchor) = map.anchor(chapter, doc, pos);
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
