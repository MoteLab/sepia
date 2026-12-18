#[cfg(test)]
#[path = "../../../fixtures/epub.rs"]
mod epub;
mod epub_bench;
#[cfg(test)]
mod frame_bench;
mod frame_log;
mod worker;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use cpui::{
    App, AppControl, Bitmap, Color, FileDialog, Key, Options, Scrollbar, Theme, Ui, Waker, Window,
};
use crossbeam_channel::{Receiver, Sender, unbounded};
use directories::ProjectDirs;
use sepia_core::{
    BookId, BookSource, Generations, JsonProgressStore, PlainTextBook, ReadingAnchor, ThemeKind,
    TocItem, TypographyConfig, book_key_for_path,
};
use sepia_epub::EpubBook;
use sepia_layout::{LayoutEngine, LayoutParams, discover_font_dir};
use sepia_render::{PageRenderer, RenderCacheStats};

use frame_log::{Action, FrameLog, Trace};
use worker::{
    PageTarget, RenderRequest, RenderResult, decode_cover_thumbnail, spawn_render_worker,
};

const TOOLBAR_H: f32 = 44.0;
const STATUSBAR_H: f32 = 30.0;
const TOC_DRAWER_W: f32 = 272.0;
const SETTINGS_PANEL_W: f32 = 252.0;
const DEFAULT_SIZE: (f32, f32) = (1040.0, 760.0);
const MIN_SIZE: (f32, f32) = (520.0, 420.0);

fn initial_client_size(work_width: f32, work_height: f32) -> (f32, f32) {
    (
        (work_width - 32.0)
            .floor()
            .clamp(MIN_SIZE.0, DEFAULT_SIZE.0),
        (work_height - 64.0)
            .floor()
            .clamp(MIN_SIZE.1, DEFAULT_SIZE.1),
    )
}

fn fit_initial_window(ui: &mut Ui<'_>) {
    if !ui.local_mut("first_frame", || true, std::mem::take) || ui.window_maximized() {
        return;
    }
    let Some(monitor) = ui
        .monitors()
        .iter()
        .find(|m| m.primary)
        .or_else(|| ui.monitors().first())
    else {
        return;
    };
    let area = monitor.work_area;
    let (width, height) = initial_client_size(area.w, area.h);
    if (width, height) != DEFAULT_SIZE {
        ui.set_window_size(width, height);
    }
}

#[derive(Debug, Clone)]
struct FlatTocRow {
    depth: u8,
    title: String,
    href: String,
    fragment: Option<String>,
    spine_index: Option<usize>,
}

impl FlatTocRow {
    fn is_group(&self) -> bool {
        self.spine_index.is_none() && self.href.trim().is_empty() && self.fragment.is_none()
    }
}

fn flatten_toc(items: &[TocItem], depth: u8, out: &mut Vec<FlatTocRow>) {
    for item in items {
        out.push(FlatTocRow {
            depth,
            title: item.title.clone(),
            href: item.href.clone(),
            fragment: item.fragment.clone(),
            spine_index: item.spine_index,
        });
        flatten_toc(&item.children, depth.saturating_add(1).min(6), out);
    }
}

struct BookEntry {
    id: BookId,
    label: String,
    /// Stable file key for JSON progress persistence (`None` for ephemeral built-in samples).
    book_key: Option<String>,
    book: Arc<dyn BookSource>,
    flat_toc: Vec<FlatTocRow>,
    chapter_weights: Vec<u64>,
    cover_bitmap: Option<(u32, u32, Bitmap)>,
}

impl BookEntry {
    fn from_source(
        id: BookId,
        label: impl Into<String>,
        book_key: Option<String>,
        book: Arc<dyn BookSource>,
    ) -> Self {
        let mut flat_toc = Vec::new();
        flatten_toc(book.toc(), 0, &mut flat_toc);
        let chapter_weights = book.estimated_chapter_weights();
        let cover_bitmap = decode_cover_thumbnail(book.as_ref(), 140, 200)
            .and_then(|(w, h, rgba)| Bitmap::from_rgba(w, h, rgba).map(|bmp| (w, h, bmp)));
        Self {
            id,
            label: label.into(),
            book_key,
            book,
            flat_toc,
            chapter_weights,
            cover_bitmap,
        }
    }

    fn estimated_progress(&self, spine_index: usize, chapter_frac: f64) -> f32 {
        let total: u64 = self.chapter_weights.iter().copied().sum();
        if total == 0 {
            return 0.0;
        }
        let before: u64 = self.chapter_weights.iter().take(spine_index).copied().sum();
        let cur_weight = self.chapter_weights.get(spine_index).copied().unwrap_or(0);
        let done = before as f64 + cur_weight as f64 * chapter_frac;
        ((done / total as f64) * 100.0).clamp(0.0, 100.0) as f32
    }
}

struct SepiaApp {
    books: Vec<BookEntry>,
    active_book_idx: usize,
    next_book_id: u64,
    is_sample_mode: bool,

    typography: TypographyConfig,
    theme: ThemeKind,
    gens: Generations,

    spine_index: usize,
    chapter_title: String,
    chunk_index: usize,
    chunk_count: usize,
    page_index: usize,
    /// Zero until the target chunk has been paginated. Even an empty chunk has one page.
    page_count: usize,
    queued_turns: VecDeque<(isize, Trace)>,
    frame_log: Option<FrameLog>,
    current_anchor: ReadingAnchor,
    pending_target: PageTarget,
    viewport_phys: (u32, u32),
    scale_factor: f32,

    show_toc: bool,
    show_settings: bool,
    status_error: Option<String>,

    /// Cached CPUI Bitmap reused verbatim across idle frames.
    page_bitmap: Option<Bitmap>,
    last_layout_us: u64,
    last_render_us: u64,
    last_layout_reused: bool,
    last_from_cache: bool,
    last_stats: RenderCacheStats,
    stale_drops: u64,

    progress_store: Option<JsonProgressStore>,
    last_saved_anchor: Option<(String, ReadingAnchor)>,
    progress_error: bool,

    worker_tx: Option<Sender<RenderRequest>>,
    worker_rx: Option<Receiver<RenderResult>>,
    latest_request: Arc<AtomicU64>,
    pending_prefetch_dir: i8,
    dirty: bool,
}

impl SepiaApp {
    fn from_samples(samples: Vec<BookEntry>, progress_store: Option<JsonProgressStore>) -> Self {
        let initial_href = samples[0]
            .book
            .spine()
            .first()
            .map(|s| s.href.clone())
            .unwrap_or_default();
        let initial_title = samples[0].book.metadata().title.clone();
        let next_book_id = samples.len() as u64 + 10;
        Self {
            books: samples,
            active_book_idx: 0,
            next_book_id,
            is_sample_mode: true,
            typography: TypographyConfig::default(),
            theme: ThemeKind::Sepia,
            gens: Generations {
                layout: 1,
                paint: 1,
            },
            spine_index: 0,
            chapter_title: initial_title,
            chunk_index: 0,
            chunk_count: 1,
            page_index: 0,
            page_count: 0,
            queued_turns: VecDeque::new(),
            frame_log: FrameLog::from_env(),
            current_anchor: ReadingAnchor::start_of(initial_href),
            pending_target: PageTarget::START,
            viewport_phys: (0, 0),
            scale_factor: 1.0,
            show_toc: false,
            show_settings: false,
            status_error: None,
            page_bitmap: None,
            last_layout_us: 0,
            last_render_us: 0,
            last_layout_reused: false,
            last_from_cache: false,
            last_stats: RenderCacheStats::default(),
            stale_drops: 0,
            progress_store,
            last_saved_anchor: None,
            progress_error: false,
            worker_tx: None,
            worker_rx: None,
            latest_request: Arc::new(AtomicU64::new(0)),
            pending_prefetch_dir: 1,
            dirty: false,
        }
    }

    fn from_epub_path(
        path: &Path,
        progress_store: Option<JsonProgressStore>,
    ) -> Result<Self, String> {
        let epub = EpubBook::open(path).map_err(|e| e.to_string())?;
        let book_key = book_key_for_path(path);
        let title = epub.metadata().title.clone();
        let entry = BookEntry::from_source(BookId(1), title, Some(book_key), Arc::new(epub));
        let mut app = Self::from_samples(vec![entry], progress_store);
        app.is_sample_mode = false;
        app.restore_saved_progress_for_active();
        Ok(app)
    }

    fn active_entry(&self) -> &BookEntry {
        &self.books[self.active_book_idx]
    }

    fn reset_pagination(&mut self) {
        self.chunk_index = 0;
        self.chunk_count = 1;
        self.page_index = 0;
        self.page_count = 0;
        self.queued_turns.clear();
    }

    fn restore_saved_progress_for_active(&mut self) {
        let Some(key) = self.active_entry().book_key.clone() else {
            return;
        };
        let Some(store) = &self.progress_store else {
            return;
        };
        let progress = store.get(&key);
        self.progress_error = progress.is_err();
        let Ok(Some(saved)) = progress else {
            return;
        };
        if let Some(spine_idx) = self
            .active_entry()
            .book
            .spine_index_for_href(&saved.anchor.spine_href)
        {
            self.spine_index = spine_idx;
            self.current_anchor = saved.anchor.clone();
            self.pending_target = PageTarget::Anchor {
                anchor: saved.anchor.clone(),
                preserve_exact: false,
            };
            self.last_saved_anchor = Some((key, saved.anchor));
        }
    }

    fn persist_progress(&mut self) {
        let Some(store) = &self.progress_store else {
            return;
        };
        let Some(book_key) = self.active_entry().book_key.clone() else {
            return;
        };
        if self.current_anchor.spine_href.is_empty() {
            return;
        }
        if let Some((prev_key, prev_anchor)) = &self.last_saved_anchor
            && prev_key == &book_key
            && prev_anchor == &self.current_anchor
        {
            return;
        }
        let title = self.active_entry().book.metadata().title.clone();
        let result = store.save_anchor(book_key.clone(), title, self.current_anchor.clone());
        self.progress_error = result.is_err();
        if result.is_ok() {
            self.last_saved_anchor = Some((book_key, self.current_anchor.clone()));
        }
    }

    fn clear_page(&mut self, error: Option<String>) {
        self.page_bitmap = None;
        self.status_error = error;
        if let Some(log) = &mut self.frame_log {
            log.clear_accepted();
        }
    }

    fn open_epub_file(&mut self, path: &Path) {
        self.persist_progress();
        match EpubBook::open(path) {
            Ok(epub) => {
                let id = BookId(self.next_book_id);
                self.next_book_id += 1;
                let book_key = book_key_for_path(path);
                let title = epub.metadata().title.clone();
                let initial_href = epub
                    .spine()
                    .first()
                    .map(|s| s.href.clone())
                    .unwrap_or_default();
                let entry =
                    BookEntry::from_source(id, title.clone(), Some(book_key), Arc::new(epub));
                self.books = vec![entry];
                self.active_book_idx = 0;
                self.is_sample_mode = false;
                self.spine_index = 0;
                self.chapter_title = title;
                self.reset_pagination();
                self.clear_page(None);
                self.current_anchor = ReadingAnchor::start_of(initial_href);
                self.pending_target = PageTarget::START;
                self.restore_saved_progress_for_active();
                self.gens.bump_layout();
                self.pending_prefetch_dir = 1;
                self.schedule(Action::Open);
            }
            Err(e) => {
                self.clear_page(Some(format!("打开 EPUB 失败：{e}")));
            }
        }
    }

    fn start_worker(&mut self, waker: Waker) {
        let (cmd_tx, cmd_rx) = unbounded();
        let (res_tx, res_rx) = unbounded();
        spawn_render_worker(cmd_rx, res_tx, Arc::clone(&self.latest_request), waker);
        self.worker_tx = Some(cmd_tx);
        self.worker_rx = Some(res_rx);
    }

    fn schedule(&mut self, action: Action) {
        self.schedule_input(action, None);
    }

    fn schedule_input(&mut self, action: Action, queued: Trace) {
        if let Some(log) = &mut self.frame_log {
            log.schedule(action, queued);
        }
        self.dirty = true;
    }

    fn dispatch_render(&mut self) {
        let Some(tx) = &self.worker_tx else {
            return;
        };
        let (w, h) = self.viewport_phys;
        if w == 0 || h == 0 {
            return;
        }
        let entry = &self.books[self.active_book_idx];
        let request_id = self.latest_request.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = tx.send(RenderRequest {
            request_id,
            trace: self
                .frame_log
                .as_mut()
                .and_then(|log| log.dispatch(request_id)),
            book_id: entry.id,
            book: Arc::clone(&entry.book),
            spine_index: self.spine_index,
            layout_generation: self.gens.layout,
            paint_generation: self.gens.paint,
            params: LayoutParams {
                viewport_width_px: w,
                viewport_height_px: h,
                scale_factor: self.scale_factor,
                typography: self.typography.clone(),
            },
            palette: self.theme.palette(),
            target: self.pending_target.clone(),
            prefetch_dir: self.pending_prefetch_dir,
        });
        self.dirty = false;
    }

    fn apply_result(&mut self, mut res: RenderResult) {
        let expected_href = self
            .active_entry()
            .book
            .spine()
            .get(self.spine_index)
            .map(|s| s.href.as_str())
            .unwrap_or("");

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

        if res.request_id != self.latest_request.load(Ordering::Relaxed)
            || res.book_id != self.active_entry().id
            || res.spine_index != self.spine_index
            || res.layout_generation != self.gens.layout
            || res.paint_generation != self.gens.paint
            || (res.error.is_none() && (res.anchor.spine_href != expected_href || !target_matches))
        {
            self.stale_drops += 1;
            return;
        }

        if let Some(err) = res.error {
            if let Some(trace) = &mut res.trace {
                trace.failed();
            }
            // Treat the error screen as a single page so the user can leave the chapter.
            self.reset_pagination();
            self.page_count = 1;
            self.clear_page(Some(format!("章节加载失败：{err}")));
            return;
        }

        if let Some(log) = &mut self.frame_log {
            log.accept(&mut res);
        }
        self.status_error = None;
        self.chunk_index = res.chunk_index;
        self.chunk_count = res.chunk_count;
        self.page_index = res.page_index;
        self.page_count = res.page_count;
        if !res.chapter_title.is_empty() {
            self.chapter_title = res.chapter_title;
        }
        self.current_anchor = res.anchor;
        // A theme repaint should retain the exact resolved anchor, even mid-page.
        self.pending_target = PageTarget::Anchor {
            anchor: self.current_anchor.clone(),
            preserve_exact: true,
        };
        self.last_layout_us = res.layout_elapsed_us;
        self.last_render_us = res.render_elapsed_us;
        self.last_layout_reused = res.layout_reused;
        self.last_from_cache = res.from_cache;
        self.last_stats = res.stats;
        self.page_bitmap = Bitmap::from_rgba(res.width, res.height, res.rgba);
        let persist_start = self.frame_log.as_ref().map(|_| Instant::now());
        self.persist_progress();
        if let (Some(log), Some(start)) = (&mut self.frame_log, persist_start) {
            log.record_persist(start.elapsed());
        }

        // Stop replay at the next unknown boundary and resume when its layout arrives.
        while self.page_count > 0
            && let Some((delta, trace)) = self.queued_turns.pop_front()
        {
            self.apply_turn(delta, trace);
        }
    }

    fn switch_sample(&mut self, index: usize) {
        if index == self.active_book_idx || index >= self.books.len() {
            return;
        }
        self.persist_progress();
        self.active_book_idx = index;
        self.spine_index = 0;
        self.reset_pagination();
        self.clear_page(None);
        let href = self
            .active_entry()
            .book
            .spine()
            .first()
            .map(|s| s.href.clone())
            .unwrap_or_default();
        self.chapter_title = self.active_entry().book.metadata().title.clone();
        self.current_anchor = ReadingAnchor::start_of(href);
        self.pending_target = PageTarget::START;
        self.gens.bump_layout();
        self.pending_prefetch_dir = 1;
        self.schedule(Action::Open);
    }

    fn set_theme(&mut self, theme: ThemeKind) {
        if self.theme == theme {
            return;
        }
        self.theme = theme;
        // Theme change ONLY bumps paint_generation — layout is reused verbatim.
        self.gens.bump_paint();
        self.pending_prefetch_dir = 0;
        self.schedule(Action::Theme);
    }

    fn request_reflow(&mut self, action: Action) {
        self.gens.bump_layout();
        // apply_result already set an exact anchor for a settled page. Until then
        // keep the original destination, including fragment and last-page jumps.
        self.page_count = 0;
        self.schedule(action);
    }

    fn adjust_font_size(&mut self, delta: f32) {
        let next = (self.typography.font_size + delta).clamp(12.0, 36.0);
        if (next - self.typography.font_size).abs() < 0.01 {
            return;
        }
        self.typography.font_size = next;
        self.request_reflow(Action::FontSize);
    }

    fn adjust_line_height(&mut self, next: f32) {
        let clamped = (next * 20.0).round() / 20.0;
        let clamped = clamped.clamp(1.2, 2.2);
        if (clamped - self.typography.line_height_ratio).abs() < 0.005 {
            return;
        }
        self.typography.line_height_ratio = clamped;
        self.request_reflow(Action::Reflow);
    }

    fn adjust_margin_x(&mut self, next: f32) {
        let clamped = next.clamp(16.0, 160.0).round();
        if (clamped - self.typography.margin_x).abs() < 0.5 {
            return;
        }
        self.typography.margin_x = clamped;
        self.request_reflow(Action::Reflow);
    }

    fn adjust_margin_y(&mut self, next: f32) {
        let clamped = next.clamp(16.0, 100.0).round();
        if (clamped - self.typography.margin_y).abs() < 0.5 {
            return;
        }
        self.typography.margin_y = clamped;
        self.request_reflow(Action::Reflow);
    }

    fn jump_to_chapter(
        &mut self,
        spine_index: usize,
        fragment: Option<String>,
        target: PageTarget,
    ) {
        let spine_len = self.active_entry().book.spine().len();
        if spine_index >= spine_len {
            return;
        }
        self.queued_turns.clear();
        let target = match fragment {
            Some(frag) => PageTarget::Anchor {
                anchor: ReadingAnchor::for_fragment(
                    &self.active_entry().book.spine()[spine_index].href,
                    frag,
                ),
                preserve_exact: false,
            },
            None => target,
        };
        self.set_destination(spine_index, target);
        self.schedule(Action::Jump);
    }

    fn set_destination(&mut self, spine_index: usize, target: PageTarget) {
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

    fn navigate_toc_row(&mut self, row: &FlatTocRow) {
        if row.is_group() {
            return;
        }
        let target_spine = row.spine_index.or_else(|| {
            self.active_entry()
                .book
                .resolve_href(self.spine_index, &row.href)
                .and_then(|r| r.spine_index)
        });
        let Some(spine_idx) = target_spine else {
            return;
        };
        self.jump_to_chapter(spine_idx, row.fragment.clone(), PageTarget::START);
    }

    fn turn_page(&mut self, delta: isize) {
        if delta == 0 {
            return;
        }
        if self.page_count == 0 {
            // Preserve the input time while waiting for the next page boundary.
            let trace = self.frame_log.as_mut().map(|log| log.input(Action::Turn));
            self.queued_turns.push_back((delta, trace));
            return;
        }
        self.apply_turn(delta, None);
    }

    fn apply_turn(&mut self, delta: isize, trace: Trace) {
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
            } else if self.spine_index + 1 < self.active_entry().book.spine().len() {
                self.set_destination(self.spine_index + 1, PageTarget::START);
            } else {
                return;
            }
        } else if self.page_index > 0 {
            self.set_page(self.page_index - 1, -1);
        } else if self.chunk_index > 0 {
            self.set_destination(self.spine_index, PageTarget::ChunkEnd(self.chunk_index - 1));
        } else if self.spine_index > 0 {
            self.set_destination(self.spine_index - 1, PageTarget::LastPage);
        } else {
            return;
        }
        self.schedule_input(Action::Turn, trace);
    }

    fn set_page(&mut self, target: usize, prefetch_dir: i8) {
        self.page_index = target;
        self.pending_target = PageTarget::Index {
            chunk: self.chunk_index,
            page: target,
        };
        self.pending_prefetch_dir = prefetch_dir;
    }

    fn set_viewport(&mut self, size: (u32, u32), scale: f32) {
        if size == self.viewport_phys && (scale - self.scale_factor).abs() <= 0.001 {
            return;
        }
        let had_viewport = self.viewport_phys != (0, 0);
        self.viewport_phys = size;
        self.scale_factor = scale;
        if had_viewport {
            self.request_reflow(Action::Reflow);
        } else {
            self.gens.bump_layout();
            if !self.dirty {
                self.schedule(Action::Open);
            }
        }
    }

    fn toolbar(&mut self, ui: &mut Ui<'_>, compact: bool) {
        if reader_button(ui, "目录", self.show_toc) {
            self.show_toc = !self.show_toc;
        }
        if reader_button(ui, "打开", false) {
            ui.show_file_dialog(
                "open-epub",
                FileDialog::open_file()
                    .title("打开 EPUB 电子书")
                    .filter("EPUB 电子书", &["epub"]),
            );
        }

        if self.is_sample_mode {
            if compact {
                let items: Vec<(usize, String)> = self
                    .books
                    .iter()
                    .enumerate()
                    .map(|(i, b)| (i, b.label.clone()))
                    .collect();
                let refs: Vec<(usize, &str)> =
                    items.iter().map(|(i, s)| (*i, s.as_str())).collect();
                let mut index = self.active_book_idx;
                if ui.select(&mut index, &refs).small().changed() {
                    release_pointer_focus(ui);
                    self.switch_sample(index);
                }
            } else {
                for idx in 0..self.books.len() {
                    let label = self.books[idx].label.clone();
                    if reader_button(ui, &label, idx == self.active_book_idx) {
                        self.switch_sample(idx);
                    }
                }
            }
        } else {
            let book_title = self.active_entry().book.metadata().title.clone();
            ui.text(book_title).font_bold().truncate();
            if !compact
                && !self.chapter_title.is_empty()
                && self.chapter_title != self.active_entry().book.metadata().title
            {
                ui.text("·").muted();
                ui.text(&self.chapter_title).muted().truncate();
            }
        }

        ui.spacer();
        if reader_button(ui, "A-", false) {
            self.adjust_font_size(-2.0);
        }
        ui.text(format_args!("{:.0}px", self.typography.font_size));
        if reader_button(ui, "A+", false) {
            self.adjust_font_size(2.0);
        }

        if !compact {
            for theme in ThemeKind::ALL {
                if reader_button(ui, theme.label(), theme == self.theme) {
                    self.set_theme(theme);
                }
            }
        }

        if reader_button(ui, "排版", self.show_settings) {
            self.show_settings = !self.show_settings;
        }
    }

    fn toc_drawer(&mut self, ui: &mut Ui<'_>, panel_bg: Color, height: f32) {
        let title = self.active_entry().book.metadata().title.clone();
        let author = self.active_entry().book.metadata().authors.join(" / ");
        let cover = self.active_entry().cover_bitmap.clone();
        let rows = self.active_entry().flat_toc.clone();
        let active_spine = self.spine_index;
        let active_element_id = self.current_anchor.element_id.clone();
        let chapter_count = self.active_entry().book.spine().len();

        let mut clicked_row: Option<FlatTocRow> = None;

        ui.column()
            .w(TOC_DRAWER_W)
            .h(height)
            .p(12)
            .gap(10)
            .bg(panel_bg)
            .children(|ui| {
                // Book header with optional cover thumbnail.
                ui.row().w_fill().gap(10).items_center().children(|ui| {
                    if let Some((cw, ch, bmp)) = cover {
                        let scale = (56.0 / cw.max(1) as f32).min(80.0 / ch.max(1) as f32);
                        let dw = (cw as f32 * scale).max(28.0);
                        let dh = (ch as f32 * scale).max(40.0);
                        ui.image(&bmp).size(dw, dh).alt("书籍封面");
                    }
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.text(&title).font_bold().truncate();
                        if !author.is_empty() {
                            ui.text(&author).text_sm().muted().truncate();
                        }
                        ui.text(format_args!("共 {chapter_count} 章"))
                            .text_sm()
                            .muted();
                    });
                });

                ui.sidebar_label("目录");

                let list_h = (height - 130.0).max(120.0);
                ui.scroll()
                    .w_fill()
                    .h(list_h)
                    .scrollbar(Scrollbar::Auto)
                    .children(|ui| {
                        ui.column().w_fill().gap(2).children(|ui| {
                            for (i, row) in rows.iter().enumerate() {
                                let indent = (row.depth as f32) * 14.0;
                                let selected = row.spine_index == Some(active_spine)
                                    && (row.fragment.is_none()
                                        || row.fragment == active_element_id);
                                ui.key(i, |ui| {
                                    ui.row().w_fill().pl(indent).children(|ui| {
                                        if row.is_group() {
                                            ui.text(&row.title).font_bold().truncate();
                                            return;
                                        }
                                        let btn = ui.button(&row.title).small().w_fill();
                                        let clicked = if selected {
                                            btn.primary().clicked()
                                        } else {
                                            btn.ghost().clicked()
                                        };
                                        if clicked {
                                            release_pointer_focus(ui);
                                            clicked_row = Some(row.clone());
                                        }
                                    });
                                });
                            }
                        });
                    });
            });

        if let Some(row) = clicked_row {
            self.navigate_toc_row(&row);
        }
    }

    fn settings_panel(&mut self, ui: &mut Ui<'_>, panel_bg: Color, height: f32) {
        let mut font_size = self.typography.font_size;
        let mut line_height = self.typography.line_height_ratio;
        let mut margin_x = self.typography.margin_x;
        let mut margin_y = self.typography.margin_y;
        let mut reset_clicked = false;
        let mut next_theme = self.theme;

        ui.column()
            .w(SETTINGS_PANEL_W)
            .h(height)
            .p(14)
            .gap(12)
            .bg(panel_bg)
            .children(|ui| {
                ui.text("排版设置").font_bold();

                ui.column().w_fill().gap(4).children(|ui| {
                    ui.row().w_fill().children(|ui| {
                        ui.text("字号").text_sm();
                        ui.spacer();
                        ui.text(format_args!("{font_size:.0} px")).text_sm().muted();
                    });
                    ui.slider(&mut font_size, 12.0..=36.0).step(1.0);
                });

                ui.column().w_fill().gap(4).children(|ui| {
                    ui.row().w_fill().children(|ui| {
                        ui.text("行距").text_sm();
                        ui.spacer();
                        ui.text(format_args!("{line_height:.2}")).text_sm().muted();
                    });
                    ui.slider(&mut line_height, 1.2..=2.2).step(0.05);
                });

                ui.column().w_fill().gap(4).children(|ui| {
                    ui.row().w_fill().children(|ui| {
                        ui.text("左右页边距").text_sm();
                        ui.spacer();
                        ui.text(format_args!("{margin_x:.0} px")).text_sm().muted();
                    });
                    ui.slider(&mut margin_x, 16.0..=160.0).step(8.0);
                });

                ui.column().w_fill().gap(4).children(|ui| {
                    ui.row().w_fill().children(|ui| {
                        ui.text("上下页边距").text_sm();
                        ui.spacer();
                        ui.text(format_args!("{margin_y:.0} px")).text_sm().muted();
                    });
                    ui.slider(&mut margin_y, 16.0..=100.0).step(8.0);
                });

                ui.column().w_fill().gap(6).children(|ui| {
                    ui.text("阅读主题").text_sm();
                    ui.row().w_fill().gap(4).children(|ui| {
                        for theme in ThemeKind::ALL {
                            if reader_button(ui, theme.label(), theme == next_theme) {
                                next_theme = theme;
                            }
                        }
                    });
                });

                ui.spacer();
                if reader_button(ui, "恢复默认排版", false) {
                    reset_clicked = true;
                }
            });

        if reset_clicked {
            self.typography = TypographyConfig::default();
            self.request_reflow(Action::Reflow);
        } else {
            if (font_size - self.typography.font_size).abs() >= 0.5 {
                self.typography.font_size = font_size.round();
                self.request_reflow(Action::FontSize);
            }
            if (line_height - self.typography.line_height_ratio).abs() >= 0.01 {
                self.adjust_line_height(line_height);
            }
            if (margin_x - self.typography.margin_x).abs() >= 0.5 {
                self.adjust_margin_x(margin_x);
            }
            if (margin_y - self.typography.margin_y).abs() >= 0.5 {
                self.adjust_margin_y(margin_y);
            }
        }
        if next_theme != self.theme {
            self.set_theme(next_theme);
        }
    }
}

impl Drop for SepiaApp {
    fn drop(&mut self) {
        self.persist_progress();
    }
}

impl App for SepiaApp {
    fn close_requested(&mut self, _window: Window) -> bool {
        self.persist_progress();
        true
    }

    fn update(&mut self, app: &mut AppControl<'_>) {
        if self.worker_tx.is_none() {
            self.start_worker(app.waker());
        }

        while let Some(res) = self.worker_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.apply_result(res);
        }

        if app.windows().is_empty() {
            self.persist_progress();
            app.quit();
        }
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        if let Some(log) = &mut self.frame_log {
            log.begin(ui);
        }
        fit_initial_window(ui);

        if let Some([path]) = ui.file_dialog_result("open-epub") {
            let chosen = path.clone();
            self.open_epub_file(&chosen);
        }

        if ui.key_pressed(Key::Escape) {
            self.show_toc = false;
            self.show_settings = false;
        }

        // Once navigation resumes, Space belongs to the page even if the last
        // toolbar action was made using Tab and Enter.
        let navigation = [
            Key::Right,
            Key::PageDown,
            Key::Down,
            Key::Space,
            Key::Left,
            Key::PageUp,
            Key::Up,
            Key::Home,
            Key::End,
            Key::WordLeft,
            Key::WordRight,
        ];
        if let Some(key) = navigation.into_iter().find(|&key| ui.key_pressed(key)) {
            ui.clear_focus();
            match key {
                Key::Home if self.page_count > 0 && self.chunk_index == 0 => {
                    self.set_page(0, 1);
                    self.schedule(Action::Jump);
                }
                Key::Home => self.jump_to_chapter(self.spine_index, None, PageTarget::START),
                Key::End => self.jump_to_chapter(self.spine_index, None, PageTarget::LastPage),
                Key::WordLeft => {
                    if self.spine_index > 0 {
                        self.jump_to_chapter(self.spine_index - 1, None, PageTarget::START);
                    }
                }
                Key::WordRight => {
                    if self.spine_index + 1 < self.active_entry().book.spine().len() {
                        self.jump_to_chapter(self.spine_index + 1, None, PageTarget::START);
                    }
                }
                Key::Left | Key::PageUp | Key::Up => self.turn_page(-1),
                _ => self.turn_page(1),
            }
        }

        let (win_w, win_h) = ui.window_size();
        let scale = ui.scale_factor();
        let toc_w = if self.show_toc { TOC_DRAWER_W } else { 0.0 };
        let settings_w = if self.show_settings {
            SETTINGS_PANEL_W
        } else {
            0.0
        };
        let vp_w_logical = (win_w - toc_w - settings_w).max(240.0);
        let vp_h_logical = (win_h - TOOLBAR_H - STATUSBAR_H).max(160.0);
        let vp_phys = (
            (vp_w_logical * scale).round().max(1.0) as u32,
            (vp_h_logical * scale).round().max(1.0) as u32,
        );

        self.set_viewport(vp_phys, scale);

        let palette = self.theme.palette();
        let page_bg = rgba_to_color(palette.bg);
        let bar_bg = match self.theme {
            ThemeKind::Night => Color::hex(0x1f2228),
            ThemeKind::Sepia => Color::hex(0xebe1ce),
            ThemeKind::Sage => Color::hex(0xdce7d9),
            ThemeKind::Day => Color::hex(0xf2f2ef),
        };
        let panel_bg = match self.theme {
            ThemeKind::Night => Color::hex(0x1c1e24),
            ThemeKind::Sepia => Color::hex(0xefe6d5),
            ThemeKind::Sage => Color::hex(0xe0ebdd),
            ThemeKind::Day => Color::hex(0xf6f6f3),
        };
        let controls = Theme {
            foreground: rgba_to_color(palette.fg),
            muted_foreground: rgba_to_color(palette.muted),
            ..if self.theme == ThemeKind::Night {
                Theme::dark()
            } else {
                Theme::light()
            }
        };

        let spine_len = self.active_entry().book.spine().len();
        let page_fraction = (self.page_index + 1) as f64 / self.page_count.max(1) as f64;
        let chapter_fraction = (self.chunk_index as f64 + page_fraction) / self.chunk_count as f64;
        let book_pct = self
            .active_entry()
            .estimated_progress(self.spine_index, chapter_fraction);

        ui.with_theme(controls, |ui| {
            let compact = win_w < 740.0 * ui.theme().text_scale;
            ui.column().w_fill().h_fill().bg(page_bg).children(|ui| {
                ui.row()
                    .w_fill()
                    .h(TOOLBAR_H)
                    .px(12)
                    .gap(6)
                    .bg(bar_bg)
                    .items_center()
                    .children(|ui| self.toolbar(ui, compact));

                ui.row()
                    .w_fill()
                    .h(vp_h_logical)
                    .bg(page_bg)
                    .children(|ui| {
                        if self.show_toc {
                            self.toc_drawer(ui, panel_bg, vp_h_logical);
                        }

                        // Main reading viewport (1:1 physical pixel bitmap)
                        ui.column()
                            .w(vp_w_logical)
                            .h(vp_h_logical)
                            .bg(page_bg)
                            .center()
                            .children(|ui| {
                                if let Some(err) = self.status_error.clone() {
                                    ui.text(err).muted();
                                } else if let Some(bitmap) = self.page_bitmap.clone() {
                                    let resp = ui
                                        .image(&bitmap)
                                        .size(vp_w_logical, vp_h_logical)
                                        .alt("Sepia reading page")
                                        .response();
                                    if let Some(log) = &mut self.frame_log {
                                        log.draw_page(ui);
                                    }
                                    if resp.clicked()
                                        && let Some((px, _)) = ui.pointer()
                                    {
                                        let r = resp.rect();
                                        if px < r.x + r.w * 0.32 {
                                            self.turn_page(-1);
                                        } else {
                                            self.turn_page(1);
                                        }
                                    }
                                } else {
                                    ui.text("正在排版渲染中…").muted();
                                }
                            });

                        if self.show_settings {
                            self.settings_panel(ui, panel_bg, vp_h_logical);
                        }
                    });

                // Bottom status bar
                ui.row()
                    .w_fill()
                    .h(STATUSBAR_H)
                    .px(14)
                    .gap(10)
                    .bg(bar_bg)
                    .items_center()
                    .children(|ui| {
                        if reader_button(ui, "◀", false) {
                            self.turn_page(-1);
                        }
                        if self.page_count == 0 {
                            ui.text("排版中…").muted();
                        } else {
                            if self.chunk_count > 1 {
                                ui.text(format_args!("分片 {}/{}", self.chunk_index + 1, self.chunk_count)).muted();
                            }
                            ui.text(format_args!("第 {} / {} 页", self.page_index + 1, self.page_count));
                        }
                        if reader_button(ui, "▶", false) {
                            self.turn_page(1);
                        }
                        if spine_len > 1 && self.page_count > 0 {
                            ui.text(format_args!(
                                "章节 {}/{} · 约 {:.1}%",
                                self.spine_index + 1,
                                spine_len,
                                book_pct
                            ))
                            .muted();
                        }

                        ui.spacer();

                        if self.progress_error {
                            ui.text("阅读进度未保存").muted();
                            return;
                        }
                        if win_w < 920.0 * ui.theme().text_scale {
                            ui.text(format_args!(
                                "B{}:@{} | DPI {:.0}%",
                                self.current_anchor.block_index,
                                self.current_anchor.byte_offset,
                                self.scale_factor * 100.0
                            ))
                            .muted();
                            return;
                        }

                        let layout_tag = if self.last_layout_reused {
                            "复用排版".to_string()
                        } else {
                            format!("排版 {:.1}ms", self.last_layout_us as f64 / 1000.0)
                        };
                        let render_tag = if self.last_from_cache {
                            "页缓存命中".to_string()
                        } else {
                            format!("光栅 {:.1}ms", self.last_render_us as f64 / 1000.0)
                        };

                        ui.text(format_args!(
                            "B{}:@{} | DPI {:.0}% ({}x{}) | {} | {} | 图 {:.1}MB 字 {:.0}KB 页 {:.1}MB",
                            self.current_anchor.block_index,
                            self.current_anchor.byte_offset,
                            self.scale_factor * 100.0,
                            self.viewport_phys.0,
                            self.viewport_phys.1,
                            layout_tag,
                            render_tag,
                            self.last_stats.image_bytes as f64 / (1024.0 * 1024.0),
                            self.last_stats.glyph_bytes as f64 / 1024.0,
                            self.last_stats.page_bytes as f64 / (1024.0 * 1024.0),
                        ))
                        .muted();
                    });
            });
        });

        if self.dirty {
            self.dispatch_render();
        }
    }
}

fn reader_button(ui: &mut Ui<'_>, label: &str, selected: bool) -> bool {
    let button = ui.button(label).small();
    let clicked = if selected {
        button.primary().clicked()
    } else {
        button.ghost().clicked()
    };
    if clicked {
        release_pointer_focus(ui);
    }
    clicked
}

fn release_pointer_focus(ui: &mut Ui<'_>) {
    if ui.input().released {
        ui.clear_focus();
    }
}

fn rgba_to_color(rgba: [u8; 4]) -> Color {
    Color {
        r: rgba[0] as f32 / 255.0,
        g: rgba[1] as f32 / 255.0,
        b: rgba[2] as f32 / 255.0,
        a: rgba[3] as f32 / 255.0,
    }
}

fn default_progress_store() -> Option<JsonProgressStore> {
    ProjectDirs::from("io", "sepia", "Sepia")
        .map(|dirs| JsonProgressStore::new(dirs.data_local_dir().join("progress.json")))
}

fn load_samples() -> Vec<BookEntry> {
    let fixture_dir = discover_fixture_dir();
    let specs = [
        (BookId(1), "中文", "chinese.txt", "秋夜读书"),
        (BookId(2), "English", "english.txt", "On Quiet Typography"),
        (BookId(3), "中英混排", "mixed.txt", "Sepia v0.1 混排测试"),
        (
            BookId(4),
            "超长段落",
            "long-paragraph.txt",
            "超长单段落压测",
        ),
    ];

    specs
        .into_iter()
        .map(|(id, label, file_name, title)| {
            let raw = fixture_dir
                .as_ref()
                .and_then(|d| std::fs::read_to_string(d.join(file_name)).ok())
                .unwrap_or_else(|| {
                    format!("{title}\n\n未找到 fixtures/{file_name}，请从仓库根目录运行 sepia。")
                });
            let book = Arc::new(PlainTextBook::single_chapter(title, file_name, &raw));
            BookEntry::from_source(id, label, None, book)
        })
        .collect()
}

fn discover_fixture_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("fixtures"));
        for anc in cwd.ancestors().skip(1).take(4) {
            candidates.push(anc.join("fixtures"));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().skip(1).take(4) {
            candidates.push(anc.join("fixtures"));
        }
    }
    candidates.into_iter().find(|p| p.is_dir())
}

fn run_benchmark(epub_path: Option<&Path>) {
    let t_boot = Instant::now();
    let font_dir = discover_font_dir();
    let mut layout_engine = LayoutEngine::new(font_dir.as_deref());
    let mut renderer = PageRenderer::default();
    let init_ms = t_boot.elapsed().as_secs_f64() * 1000.0;

    println!("=== Sepia v0.1 Core Pipeline Benchmark ===");
    println!("Init (FontContext + Plan A fonts): {init_ms:.2} ms");

    if let Some(path) = epub_path {
        let t_open = Instant::now();
        let book = EpubBook::open(path).expect("open epub for bench");
        let open_ms = t_open.elapsed().as_secs_f64() * 1000.0;
        let first = epub_bench::first_page(&book, &mut layout_engine, &mut renderer)
            .expect("load chapter 0");
        let parse_ms = first.parse_us as f64 / 1000.0;
        let page_label = if first.chunks > 1 {
            "first_chunk_pages"
        } else {
            "pages"
        };
        println!(
            "EPUB '{}': spine={}, toc={}, open={open_ms:.2}ms, parse_ch0={parse_ms:.2}ms, layout={:.2}ms, render={:.2}ms, {page_label}={}",
            book.metadata().title,
            book.spine().len(),
            book.toc().len(),
            first.layout_us as f64 / 1000.0,
            first.render_us as f64 / 1000.0,
            first.pages
        );
        return;
    }

    let samples = load_samples();
    let doc = samples[2].book.load_chapter(0).unwrap();
    let mut pgen = 1u64;
    for (idx, (w, h, scale, tag)) in [
        (900u32, 700u32, 1.0f32, "100% 900x700"),
        (1920, 1080, 1.5, "1080p 1920x1080"),
        (3840, 2160, 2.0, "4K 3840x2160"),
    ]
    .into_iter()
    .enumerate()
    {
        let lgen = idx as u64 + 1;
        let params = LayoutParams {
            viewport_width_px: w,
            viewport_height_px: h,
            scale_factor: scale,
            typography: TypographyConfig::default(),
        };
        let ch = layout_engine.layout_chapter(&doc, &params);
        let p0 = renderer.render_page(&ch, 0, ThemeKind::Sepia.palette(), lgen, pgen);
        pgen += 1;
        let p0_night = renderer.render_page(&ch, 0, ThemeKind::Night.palette(), lgen, pgen);
        println!(
            "[{tag}] pages={}, layout={:.2}ms, cold_render={:.2}ms, theme_repaint={:.2}ms",
            ch.page_count(),
            ch.layout_elapsed_us as f64 / 1000.0,
            p0.render_elapsed_us as f64 / 1000.0,
            p0_night.render_elapsed_us as f64 / 1000.0,
        );
        pgen += 1;
    }
    if let Some(rss_kb) = read_vm_rss_kb() {
        println!("RSS: {:.1} MiB", rss_kb as f64 / 1024.0);
    }
}

fn read_vm_rss_kb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
}

struct EmptyWindow;

impl App for EmptyWindow {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        fit_initial_window(ui);
    }
}

#[derive(Default)]
struct CliArgs {
    bench: bool,
    empty_window: bool,
    progress_file: Option<PathBuf>,
    epub_path: Option<PathBuf>,
}

fn parse_cli_args() -> CliArgs {
    let mut cli = CliArgs::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bench" => cli.bench = true,
            "--empty-window" => cli.empty_window = true,
            "--progress-file" => {
                if let Some(p) = args.next() {
                    cli.progress_file = Some(PathBuf::from(p));
                }
            }
            other if !other.starts_with('-') && cli.epub_path.is_none() => {
                cli.epub_path = Some(PathBuf::from(other));
            }
            _ => {}
        }
    }
    cli
}

fn main() -> Result<(), cpui::Error> {
    let cli = parse_cli_args();

    if cli.bench {
        run_benchmark(cli.epub_path.as_deref());
        return Ok(());
    }

    let progress_store = cli
        .progress_file
        .map(JsonProgressStore::new)
        .or_else(default_progress_store);

    if cli.empty_window {
        let options = Options::new("Sepia v0.1 — 空窗基线")
            .size(DEFAULT_SIZE.0, DEFAULT_SIZE.1)
            .min_size(MIN_SIZE.0, MIN_SIZE.1)
            .centered();
        return cpui::run(options, EmptyWindow);
    }

    let (title, app) = if let Some(path) = cli.epub_path.as_deref() {
        match SepiaApp::from_epub_path(path, progress_store.clone()) {
            Ok(app) => {
                let win_title = format!("Sepia — {}", app.active_entry().book.metadata().title);
                (win_title, app)
            }
            Err(err) => {
                eprintln!("打开 EPUB 失败 ({}): {err}", path.display());
                let mut app = SepiaApp::from_samples(load_samples(), progress_store);
                app.clear_page(Some(format!("无法打开 {}：{err}", path.display())));
                ("Sepia v0.1".to_string(), app)
            }
        }
    } else {
        (
            "Sepia v0.1 — 轻量桌面 EPUB 阅读器".to_string(),
            SepiaApp::from_samples(load_samples(), progress_store),
        )
    };

    let options = Options::new(title)
        .size(DEFAULT_SIZE.0, DEFAULT_SIZE.1)
        .min_size(MIN_SIZE.0, MIN_SIZE.1)
        .centered();
    cpui::run(options, app)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const TIMEOUT: Duration = Duration::from_secs(5);

    #[test]
    fn initial_window_fits_scaled_work_area() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let work_width = 2240.0 / scale;
            let work_height = 1400.0 / scale - 48.0;
            let size = initial_client_size(work_width, work_height);
            assert!(size.0 + 32.0 <= work_width);
            assert!(size.1 + 64.0 <= work_height);
            if scale <= 1.5 {
                assert_eq!(size, DEFAULT_SIZE);
            }
        }
    }

    #[test]
    fn space_turns_a_page_after_clicking_previous_at_start() {
        let mut app = SepiaApp::from_samples(load_samples(), None);
        app.page_count = 3;
        let mut ctx = cpui::Context::new(Theme::light());
        let mut target = cpui::Offscreen::new(960.0, 740.0, 1.0).unwrap();
        ctx.frame(&mut target, &mut app);
        ctx.input.pointer = Some((30.0, 740.0 - STATUSBAR_H / 2.0));
        ctx.input.pressed = true;
        ctx.input.down = true;
        ctx.frame(&mut target, &mut app);
        ctx.input.down = false;
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.page_index, 0);
        ctx.input.keys.push(Key::Space);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.page_index, 1);
    }

    #[test]
    fn home_returns_keyboard_focus_to_reader() {
        let mut app = SepiaApp::from_samples(load_samples(), None);
        let mut ctx = cpui::Context::new(Theme::light());
        let mut target = cpui::Offscreen::new(960.0, 740.0, 1.25).unwrap();
        ctx.frame(&mut target, &mut app);
        for key in [Key::Tab, Key::Enter, Key::Home, Key::Space] {
            ctx.input.keys.push(key);
            ctx.frame(&mut target, &mut app);
        }
        // Opening the drawer changes the viewport. Space waits for Home to land.
        let _wakes = attach_worker(&mut app);
        render(&mut app);
        render(&mut app);
        assert_eq!(app.page_index, 1);
    }

    pub(super) fn click_button(ctx: &mut cpui::Context, label: &str) {
        use cpui::accesskit::{Action, ActionRequest, Role, TreeId};

        let tree = ctx.accessibility();
        let (id, _) = tree
            .nodes
            .iter()
            .find(|(_, node)| node.role() == Role::Button && node.label() == Some(label))
            .unwrap();
        assert!(ctx.accessibility_action(ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: *id,
            data: None,
        }));
    }

    pub(super) fn attach_worker(app: &mut SepiaApp) -> Receiver<()> {
        let (wake_tx, wakes) = unbounded();
        app.start_worker(Waker::new(move || {
            let _ = wake_tx.send(());
        }));
        wakes
    }

    fn reader(size: (u32, u32)) -> (SepiaApp, Receiver<()>) {
        let mut app = SepiaApp::from_samples(load_samples(), None);
        let wakes = attach_worker(&mut app);
        app.switch_sample(3);
        app.set_viewport(size, 1.0);
        (app, wakes)
    }

    pub(super) fn request(app: &mut SepiaApp) -> RenderResult {
        assert!(app.dirty);
        app.dispatch_render();
        app.worker_rx
            .as_ref()
            .unwrap()
            .recv_timeout(TIMEOUT)
            .unwrap()
    }

    fn render(app: &mut SepiaApp) {
        let result = request(app);
        app.apply_result(result);
        assert_eq!(app.stale_drops, 0);
    }

    #[test]
    fn worker_wakes_ui_and_reuses_layout_on_theme_change() {
        let (mut app, wakes) = reader((900, 660));
        render(&mut app);
        wakes.recv_timeout(TIMEOUT).unwrap();
        assert!(app.page_bitmap.is_some());
        assert!(!app.last_layout_reused);
        let previous = app.gens;
        app.set_theme(ThemeKind::Night);
        render(&mut app);
        wakes.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(app.gens.layout, previous.layout);
        assert_eq!(app.gens.paint, previous.paint + 1);
        assert!(app.last_layout_reused);
        assert_eq!(app.last_layout_us, 0);
        assert!(!app.last_from_cache);
    }

    #[test]
    fn late_results_cannot_undo_rapid_page_turns_or_resize() {
        let (mut app, _wakes) = reader((520, 346));
        render(&mut app);
        assert!(app.page_count > 3);
        app.turn_page(1);
        let late_page = request(&mut app);
        app.turn_page(1);
        let current = request(&mut app);
        assert_eq!(late_page.layout_generation, current.layout_generation);
        assert_eq!(late_page.paint_generation, current.paint_generation);
        app.apply_result(current);
        let anchor = app.current_anchor.clone();
        app.apply_result(late_page);
        assert_eq!(app.page_index, 2);
        assert_eq!(app.current_anchor, anchor);
        app.turn_page(1);
        assert_eq!(app.page_index, 3);

        let older = request(&mut app);
        app.turn_page(-1);
        let before_resize = request(&mut app);
        app.turn_page(1);
        let newer = request(&mut app);
        app.apply_result(newer);
        app.apply_result(older);
        assert_eq!(app.stale_drops, 2);

        let before = app.current_anchor.clone();
        let old_count = app.page_count;
        app.set_viewport((960, 666), 1.0);
        let resized = request(&mut app);
        app.apply_result(resized);
        app.apply_result(before_resize);
        assert_eq!(app.stale_drops, 3);
        assert_eq!(app.current_anchor, before);
        assert!(app.page_count < old_count);
    }

    #[test]
    fn original_anchor_survives_repeated_reflow_and_theme_changes() {
        let (mut app, _wakes) = reader((960, 666));
        render(&mut app);
        app.turn_page(1);
        render(&mut app);
        let anchor = app.current_anchor.clone();
        assert!(anchor.byte_offset > 0);
        for theme in [ThemeKind::Night, ThemeKind::Day] {
            app.adjust_font_size(2.0);
            render(&mut app);
            assert_eq!(app.current_anchor, anchor);
            app.adjust_line_height(1.9);
            render(&mut app);
            assert_eq!(app.current_anchor, anchor);
            app.adjust_margin_x(96.0);
            render(&mut app);
            assert_eq!(app.current_anchor, anchor);
            app.adjust_font_size(-2.0);
            app.adjust_line_height(1.65);
            app.adjust_margin_x(56.0);
            render(&mut app);
            assert_eq!(app.page_index, 1);
            app.set_viewport((520, 346), 1.0);
            render(&mut app);
            assert!(app.page_index > 1);
            assert_eq!(app.current_anchor, anchor);
            app.set_theme(theme);
            render(&mut app);
            assert_eq!(app.current_anchor, anchor);
            app.set_viewport((960, 666), 1.0);
            render(&mut app);
            assert_eq!(app.page_index, 1);
            assert_eq!(app.current_anchor, anchor);
        }
        app.turn_page(-1);
        render(&mut app);
        assert_eq!(app.current_anchor.byte_offset, 0);
    }

    #[test]
    fn unreadable_progress_warns_without_interrupting_reading_or_overwriting_on_drop() {
        let path =
            std::env::temp_dir().join(format!("sepia_store_error_{}.json", std::process::id()));
        let damaged = r#"{"schema_version":1,"books":{"other":"#;
        std::fs::write(&path, damaged).unwrap();
        let mut samples = load_samples();
        samples[0].book_key = Some("first".into());
        let mut app = SepiaApp::from_samples(samples, Some(JsonProgressStore::new(&path)));
        app.restore_saved_progress_for_active();
        assert!(app.progress_error);
        let _wakes = attach_worker(&mut app);
        app.set_viewport((620, 560), 1.0);
        render(&mut app);
        assert!(app.page_bitmap.is_some());
        assert!(app.progress_error);
        drop(app);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), damaged);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn worker_paginates_only_requested_chunk_and_crosses_both_edges() {
        // One semantic block across 10+ chunks. Block index alone cannot locate a page.
        let raw = "超长段落没有标点".repeat(90_000);
        assert!(raw.len() > 2 * 1024 * 1024);
        let book = Arc::new(PlainTextBook::single_chapter("Huge", "huge", &raw));
        let doc = book.load_chapter(0).unwrap();
        let count = doc.virtual_chunks.len();
        let boundary =
            |i: usize| doc.blocks[doc.virtual_chunks[i].block_slice.start].base_byte_offset;
        let entry = BookEntry::from_source(BookId(1), "Huge", None, book);
        let mut app = SepiaApp::from_samples(vec![entry], None);
        let _wakes = attach_worker(&mut app);
        app.set_viewport((800, 600), 1.0);
        render(&mut app);
        assert_eq!(app.chunk_count, count);
        assert_eq!(app.chunk_index, 0);
        assert!(app.page_count > 1);

        app.set_page(app.page_count - 1, 1);
        app.schedule(Action::Jump);
        render(&mut app);
        let first_chunk_end = app.current_anchor.clone();
        assert!(first_chunk_end.byte_offset < boundary(1));
        app.turn_page(1);
        render(&mut app);
        assert_eq!((app.chunk_index, app.page_index), (1, 0));
        assert_eq!(app.current_anchor.byte_offset, boundary(1));
        assert!(!app.last_from_cache);
        app.turn_page(-1);
        render(&mut app);
        assert_eq!(app.chunk_index, 0);
        assert_eq!(app.current_anchor, first_chunk_end);

        let anchor = doc.anchor_at(0, boundary(count - 2));
        app.jump_to_chapter(
            0,
            None,
            PageTarget::Anchor {
                anchor: anchor.clone(),
                preserve_exact: false,
            },
        );
        app.set_viewport((620, 560), 1.0);
        render(&mut app);
        assert_eq!(app.chunk_index, count - 2);
        assert_eq!(app.page_index, 0);
        assert_eq!(app.current_anchor, anchor);

        app.jump_to_chapter(0, None, PageTarget::LastPage);
        render(&mut app);
        assert_eq!(app.chunk_index, count - 1);
        assert_eq!(app.page_index + 1, app.page_count);
        assert!(app.current_anchor.byte_offset >= boundary(count - 1));
    }

    #[test]
    fn toc_drawer_and_settings_panel_render_cleanly_in_cpui() {
        let mut app = SepiaApp::from_samples(load_samples(), None);
        app.show_toc = true;
        app.show_settings = true;
        let mut ctx = cpui::Context::new(Theme::light());
        let mut target = cpui::Offscreen::new(1040.0, 760.0, 1.0).unwrap();
        ctx.frame(&mut target, &mut app);
        // Pressing Escape closes both panels cleanly.
        ctx.input.keys.push(Key::Escape);
        ctx.frame(&mut target, &mut app);
        assert!(!app.show_toc);
        assert!(!app.show_settings);
    }

    #[test]
    fn e2e_epub_toc_cross_chapter_and_json_progress_reopen() {
        let tmp_dir = tempfile::tempdir().unwrap();
        let epub_path = tmp_dir.path().join("story.epub");
        let progress_path = tmp_dir.path().join("progress.json");

        let opf = r#"<?xml version="1.0"?><package version="3.0" xmlns="http://www.idpf.org/2007/opf">
          <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>端到端测试书</dc:title></metadata>
          <manifest>
            <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
            <item id="c1" href="Text/ch1.xhtml" media-type="application/xhtml+xml"/>
            <item id="c2" href="Text/ch2.xhtml" media-type="application/xhtml+xml"/>
            <item id="c3" href="Text/ch3.xhtml" media-type="application/xhtml+xml"/>
          </manifest>
          <spine><itemref idref="c1"/><itemref idref="c2"/><itemref idref="c3"/></spine>
        </package>"#;
        let nav = r##"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body>
          <nav epub:type="toc"><ol>
            <li><span>上篇</span><ol><li><a href="Text/ch1.xhtml">第一章</a></li></ol></li>
            <li><a href="Text/ch2.xhtml">第二章</a><ol>
              <li><a href="Text/ch2.xhtml#emoji-sec">组合字符与表情</a></li>
            </ol></li>
          </ol></nav>
        </body></html>"##;
        let ch1 = format!(
            "<html><body><h1>第一章</h1><p>{}</p></body></html>",
            "第一章的测试正文句子。".repeat(35)
        );
        // Chapter 2 includes a long paragraph that crosses chunk boundaries plus combining marks & Emoji.
        let long_tail = "长段落跨分片测试文本，包含 café\u{0301} 与 👨‍👩‍👧‍👦 家庭表情。".repeat(120);
        let ch2 = format!(
            "<html><body><h1>第二章</h1><p>{}</p><p id=\"emoji-sec\">锚点段落 café\u{0301} 👨‍👩‍👧‍👦：{long_tail}</p></body></html>",
            "前导段落。".repeat(40)
        );

        epub::write_archive(
            std::fs::File::create(&epub_path).unwrap(),
            &[
                ("META-INF/container.xml", epub::CONTAINER.as_bytes()),
                ("OEBPS/content.opf", opf.as_bytes()),
                ("OEBPS/nav.xhtml", nav.as_bytes()),
                ("OEBPS/Text/ch1.xhtml", ch1.as_bytes()),
                ("OEBPS/Text/ch2.xhtml", ch2.as_bytes()),
                ("OEBPS/Text/ch3.xhtml", b"<p>Third chapter</p>"),
            ],
        )
        .unwrap();

        // Session 1: open, flip across chapter boundary, jump via TOC fragment, flip into chunked paragraph, exit.
        let saved_anchor = {
            let store = JsonProgressStore::new(&progress_path);
            let mut app = SepiaApp::from_epub_path(&epub_path, Some(store)).unwrap();
            let _wakes = attach_worker(&mut app);
            app.set_viewport((760, 560), 1.0);
            render(&mut app);
            assert_eq!(app.spine_index, 0);
            assert!(app.page_bitmap.is_some());

            // Flip forward across the end of chapter 1 into chapter 2 page 0.
            let ch1_pages = app.page_count;
            for _ in 1..ch1_pages {
                app.turn_page(1);
                render(&mut app);
            }
            // Second key arrives while the worker is still loading the next chapter.
            app.turn_page(1);
            let landing = request(&mut app);
            app.turn_page(1);
            assert_eq!(app.spine_index, 1);
            app.apply_result(landing);
            render(&mut app);
            assert_eq!((app.spine_index, app.page_index), (1, 1));
            let group = app.active_entry().flat_toc[0].clone();
            assert!(group.is_group());
            app.navigate_toc_row(&group);
            assert!(!app.dirty);
            assert_eq!(app.page_index, 1);

            // A resize before the previous chapter arrives must preserve LastPage.
            app.turn_page(-1);
            app.turn_page(-1);
            app.set_viewport((580, 480), 1.0);
            render(&mut app);
            assert_eq!(app.spine_index, 0);
            assert!(app.page_count > 1);
            assert_eq!(app.page_index, app.page_count - 1);

            // Jump via TOC `#emoji-sec` fragment in chapter 2!
            let frag_row = app
                .active_entry()
                .flat_toc
                .iter()
                .find(|r| r.fragment.as_deref() == Some("emoji-sec"))
                .cloned()
                .expect("toc fragment entry");
            app.navigate_toc_row(&frag_row);
            app.set_viewport((760, 560), 1.0);
            render(&mut app);
            assert_eq!(app.spine_index, 1);
            assert_eq!(app.current_anchor.element_id.as_deref(), Some("emoji-sec"));

            // Turn forward two pages deep into the split paragraph (crossing chunk boundaries).
            app.turn_page(1);
            render(&mut app);
            app.turn_page(1);
            render(&mut app);
            assert!(app.current_anchor.byte_offset > 0);
            assert!(app.current_anchor.context.is_some());
            app.current_anchor.clone()
        }; // Drop flushes JSON progress.

        // Session 2: reopen with a DIFFERENT window width -> must land on chapter 2 & exact anchor!
        let store2 = JsonProgressStore::new(&progress_path);
        let mut app2 = SepiaApp::from_epub_path(&epub_path, Some(store2)).unwrap();
        let _wakes2 = attach_worker(&mut app2);
        app2.set_viewport((540, 480), 1.25);
        render(&mut app2);

        assert_eq!(app2.spine_index, 1);
        assert_eq!(app2.current_anchor.spine_href, saved_anchor.spine_href);
        assert_eq!(app2.current_anchor.block_index, saved_anchor.block_index);
        assert_eq!(app2.current_anchor.byte_offset, saved_anchor.byte_offset);
        assert_eq!(app2.current_anchor.context, saved_anchor.context);
        assert!(app2.page_index > 0);
    }
}
