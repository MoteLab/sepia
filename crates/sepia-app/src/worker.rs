//! The render thread owns all mutable layout and raster state. Only completed
//! views cross the channel; the UI never waits for background prefetch.
mod cache;
mod navigation;
mod page;
#[cfg(test)]
mod tests;

use std::cell::OnceCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use cpui::Waker;
use crossbeam_channel::{Receiver, Sender};
use sepia_core::{
    BookId, BookSource, ChapterDoc, ReadingAnchor, SubpixelMode, ThemePalette, TypographyConfig,
};
use sepia_layout::LayoutParams;
use sepia_render::{ImageDecoder, PageRenderer, RenderCacheStats};

use crate::app::toc::ChapterToc;
use crate::frame_log::Trace;
use crate::presentation::{PageView, ReadingMode, ScrollPosition};
use crate::regions::Regions;
use crate::scheduler::Shared;
use crate::session::{PageSlot, PageTarget, SpreadState};

use cache::LayoutCache;
use page::Prefetch;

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
    pub page: Option<Arc<PageView>>,
    pub error: Option<String>,
}

struct RenderWorker {
    shared: Shared,
    renderer: PageRenderer,
    layouts: LayoutCache,
    book: Option<BookId>,
    fonts: Option<TypographyConfig>,
}

/// One request can require two separately paginated chapters.
struct Frame<'a> {
    request: &'a RenderRequest,
    params: LayoutParams,
    decoder: ImageDecoder,
    first_image: OnceCell<sepia_core::ResourceData>,
    cancelled: &'a dyn Fn() -> bool,
    layout_elapsed_us: u64,
    layout_reused: bool,
}

struct Column {
    slot: PageSlot,
    doc: Arc<ChapterDoc>,
    layout_index: usize,
}

pub fn spawn_render_worker(
    shared: Shared,
    cmd_rx: Receiver<WorkerCommand>,
    res_tx: Sender<RenderResult>,
    latest_request: Arc<AtomicU64>,
    waker: Waker,
    preload_fonts: bool,
) {
    thread::Builder::new()
        .name("sepia-render-worker".into())
        .spawn(move || {
            let mut worker = RenderWorker::new(shared, preload_fonts);
            worker.run(cmd_rx, res_tx, &latest_request, waker);
        })
        .expect("spawn render worker");
}

impl RenderWorker {
    fn new(shared: Shared, preload_fonts: bool) -> Self {
        Self {
            shared,
            renderer: PageRenderer::default(),
            layouts: LayoutCache::new(preload_fonts),
            book: None,
            fonts: None,
        }
    }

    fn run(
        &mut self,
        commands: Receiver<WorkerCommand>,
        results: Sender<RenderResult>,
        latest: &AtomicU64,
        waker: Waker,
    ) {
        while let Ok(mut command) = commands.recv() {
            // Coalesce rapid page flips and window resize drags.
            while let Ok(newer) = commands.try_recv() {
                command = newer;
            }
            let WorkerCommand::Render(mut request) = command else {
                self.release_for_shelf();
                continue;
            };
            let id = request.request_id;
            let cancelled = || latest.load(Ordering::Relaxed) != id;
            let Some((result, prefetch)) = self.render(&mut request, &cancelled) else {
                continue;
            };
            let ready = result.page.is_some();
            if results.send(result).is_err() {
                break;
            }
            waker.wake();
            if ready {
                if let Some(plan) = prefetch {
                    self.prefetch(&request, plan, &cancelled);
                }
                self.shared.finished_prefetch(id);
            }
        }
    }

    fn release_for_shelf(&mut self) {
        self.renderer.release_for_shelf();
        self.layouts = LayoutCache::new(false);
        self.shared.clear_other_books(None);
        self.book = None;
        self.fonts = None;
    }

    fn prepare_book(&mut self, request: &RenderRequest) {
        // Both shaped runs and the engine keep font data alive. Drop both
        // when the user changes families, even in the middle of a chapter.
        let fonts = &request.params.typography;
        if self
            .fonts
            .as_ref()
            .is_some_and(|old| !old.same_fonts(fonts))
        {
            self.layouts.reset_fonts();
            self.renderer = PageRenderer::default();
            self.fonts = None;
        }
        self.fonts.get_or_insert_with(|| fonts.clone());
        if self.book != Some(request.book_id) {
            self.layouts.reset_book();
            self.shared.clear_other_books(Some(request.book_id));
            self.book = Some(request.book_id);
        }
    }

    fn render(
        &mut self,
        request: &mut RenderRequest,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<(RenderResult, Option<Prefetch>)> {
        if cancelled() {
            return None;
        }
        if let Some(trace) = &mut request.trace {
            trace.worker_started();
        }
        self.prepare_book(request);
        let doc = self
            .shared
            .load(request.book_id, request.book.as_ref(), request.spine_index);
        if cancelled() {
            return None;
        }
        let output = match doc {
            Ok(doc) => self.render_page(request, doc, cancelled),
            Err(error) => Some((self.load_error(request, error), None)),
        };
        let Some((mut result, plan)) = output.filter(|_| !cancelled()) else {
            // Repeated cancellation after a layout miss must not accumulate
            // unpublished chunks above the budget.
            self.layouts.evict_to_fit(&self.shared, &mut []);
            return None;
        };
        result.trace = request.trace.take();
        if let Some(trace) = &mut result.trace {
            trace.worker_finished();
        }
        Some((result, plan))
    }

    fn load_error(&self, request: &RenderRequest, error: String) -> RenderResult {
        RenderResult {
            request_id: request.request_id,
            trace: None,
            book_id: request.book_id,
            spine_index: request.spine_index,
            chapter_title: String::new(),
            layout_generation: request.layout_generation,
            paint_generation: request.paint_generation,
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
            stats: self.renderer.stats(),
            layout_cache_bytes: self.layouts.total_bytes(&self.shared),
            page: None,
            regions: Regions::default(),
            error: Some(error),
        }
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
