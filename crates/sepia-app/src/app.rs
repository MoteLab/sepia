mod cover;
mod progress;
#[cfg(test)]
pub(crate) mod tests;
pub(crate) mod view;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use cpui::{App, AppControl, Bitmap, Options, Ui, Waker, Window};
use crossbeam_channel::{Receiver, Sender, unbounded};
use directories::ProjectDirs;
use sepia_core::{
    BookId, BookSource, JsonProgressStore, PlainTextBook, ReadingAnchor, ThemeKind, TocItem,
    TypographyConfig, book_key_for_path,
};
use sepia_epub::EpubBook;
use sepia_layout::LayoutParams;
use sepia_render::RenderCacheStats;

use crate::cli::CliArgs;
use crate::frame_log::{Action, FrameLog, Trace};
use crate::presentation::ReadingMode;
use crate::session::{PageTarget, ReadingSession};
use crate::worker::{RenderRequest, RenderResult, spawn_render_worker};
use cover::CoverLoader;
use progress::ProgressWriter;
use view::{DEFAULT_SIZE, EmptyWindow, MIN_SIZE};

struct FlatTocRow {
    depth: u8,
    title: String,
    href: String,
    fragment: Option<String>,
    spine_index: Option<usize>,
}

impl FlatTocRow {
    fn selected(&self, session: &ReadingSession) -> bool {
        self.spine_index == Some(session.spine_index)
            && (self.fragment.is_none() || self.fragment == session.current_anchor.element_id)
    }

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

pub(crate) struct BookEntry {
    id: BookId,
    label: String,
    /// Stable file key for JSON progress persistence (`None` for ephemeral built-in samples).
    book_key: Option<String>,
    pub(crate) book: Arc<dyn BookSource>,
    flat_toc: Vec<FlatTocRow>,
    chapter_weights: Vec<u64>,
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
        Self {
            id,
            label: label.into(),
            book_key,
            book,
            flat_toc,
            chapter_weights,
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

pub(crate) struct SepiaApp {
    books: Vec<BookEntry>,
    pub(crate) active_book_idx: usize,
    next_book_id: u64,
    is_sample_mode: bool,

    pub(crate) typography: TypographyConfig,
    theme: ThemeKind,
    mode: ReadingMode,
    pub(crate) session: ReadingSession,
    chapter_title: String,
    pub(crate) frame_log: Option<FrameLog>,
    viewport_phys: (u32, u32),
    scale_factor: f32,

    cover: CoverLoader,
    show_toc: bool,
    show_settings: bool,
    pub(crate) status_error: Option<String>,

    /// Cached CPUI Bitmap reused verbatim across idle frames.
    pub(crate) page_bitmap: Option<Bitmap>,
    last_layout_us: u64,
    last_render_us: u64,
    last_layout_reused: bool,
    last_from_cache: bool,
    last_stats: RenderCacheStats,
    pub(crate) stale_drops: u64,

    progress: Option<ProgressWriter>,
    restore_failed: bool,
    close_failed: bool,

    worker_tx: Option<Sender<RenderRequest>>,
    pub(crate) worker_rx: Option<Receiver<RenderResult>>,
}

impl SepiaApp {
    pub(crate) fn from_samples(
        samples: Vec<BookEntry>,
        progress_store: Option<JsonProgressStore>,
    ) -> Self {
        let initial_title = samples[0].book.metadata().title.clone();
        let next_book_id = samples.len() as u64 + 10;
        Self {
            session: ReadingSession::new(samples[0].book.as_ref()),
            books: samples,
            active_book_idx: 0,
            next_book_id,
            is_sample_mode: true,
            typography: TypographyConfig::default(),
            theme: ThemeKind::Sepia,
            mode: ReadingMode::default(),
            chapter_title: initial_title,
            frame_log: FrameLog::from_env(),
            viewport_phys: (0, 0),
            scale_factor: 1.0,
            cover: CoverLoader::default(),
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
            progress: progress_store.map(ProgressWriter::new),
            restore_failed: false,
            close_failed: false,
            worker_tx: None,
            worker_rx: None,
        }
    }

    pub(crate) fn from_epub_path(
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

    fn restore_saved_progress_for_active(&mut self) {
        self.restore_failed = false;
        let Some(writer) = &mut self.progress else {
            return;
        };
        let entry = &self.books[self.active_book_idx];
        let Some(key) = &entry.book_key else {
            writer.flush();
            return;
        };
        let Ok(saved) = writer.restore(key) else {
            // Don't overwrite an unreadable position with a fallback first page.
            self.restore_failed = true;
            return;
        };
        if let Some(anchor) = saved
            && let Some(index) = entry.book.spine_index_for_href(&anchor.spine_href)
        {
            self.session.restore(index, anchor);
        }
    }

    fn retry_progress(&mut self) {
        if self.restore_failed {
            self.restore_saved_progress_for_active();
            if !self.restore_failed {
                self.schedule(Action::Open);
            }
        } else if let Some(writer) = &self.progress {
            writer.retry();
        }
    }

    fn persist_progress(&mut self) {
        if self.restore_failed {
            return;
        }
        let entry = &self.books[self.active_book_idx];
        if let Some(writer) = &mut self.progress
            && let Some(key) = &entry.book_key
        {
            writer.submit(
                key,
                &entry.book.metadata().title,
                &self.session.current_anchor,
            );
        }
    }

    pub(crate) fn progress_error(&self) -> bool {
        self.restore_failed || self.progress.as_ref().is_some_and(ProgressWriter::failed)
    }

    fn clear_page(&mut self, error: Option<String>) {
        self.page_bitmap = None;
        self.status_error = error;
        if let Some(log) = &mut self.frame_log {
            log.clear_accepted();
        }
    }

    pub(crate) fn open_epub_file(&mut self, path: &Path) {
        match EpubBook::open(path) {
            Ok(epub) => {
                let id = BookId(self.next_book_id);
                self.next_book_id += 1;
                let book_key = book_key_for_path(path);
                let title = epub.metadata().title.clone();
                let entry = BookEntry::from_source(id, title, Some(book_key), Arc::new(epub));
                self.books = vec![entry];
                self.active_book_idx = 0;
                self.is_sample_mode = false;
                self.activate_book();
            }
            Err(e) => {
                self.clear_page(Some(format!("打开 EPUB 失败：{e}")));
            }
        }
    }

    fn start_worker(&mut self, waker: Waker) {
        if let Some(writer) = &mut self.progress {
            writer.waker = Some(waker.clone());
        }
        let (cmd_tx, cmd_rx) = unbounded();
        let (res_tx, res_rx) = unbounded();
        spawn_render_worker(
            cmd_rx,
            res_tx,
            Arc::clone(&self.session.latest_request),
            waker,
        );
        self.worker_tx = Some(cmd_tx);
        self.worker_rx = Some(res_rx);
    }

    pub(crate) fn schedule(&mut self, action: Action) {
        self.schedule_input(action, None);
    }

    fn schedule_input(&mut self, action: Action, queued: Trace) {
        // Explicit navigation supersedes the fallback used after a failed restore.
        if matches!(action, Action::Turn | Action::Jump) {
            self.restore_failed = false;
        }
        if let Some(log) = &mut self.frame_log {
            log.schedule(action, queued);
        }
        self.session.dirty = true;
    }

    pub(crate) fn dispatch_render(&mut self) {
        let Some(tx) = &self.worker_tx else {
            return;
        };
        let (w, h) = self.viewport_phys;
        if w == 0 || h == 0 {
            return;
        }
        let entry = &self.books[self.active_book_idx];
        let request_id = self.session.next_request();
        let _ = tx.send(RenderRequest {
            request_id,
            trace: self
                .frame_log
                .as_mut()
                .and_then(|log| log.dispatch(request_id)),
            book_id: entry.id,
            book: Arc::clone(&entry.book),
            spine_index: self.session.spine_index,
            layout_generation: self.session.gens.layout,
            paint_generation: self.session.gens.paint,
            params: LayoutParams {
                viewport_width_px: w,
                viewport_height_px: h,
                scale_factor: self.scale_factor,
                typography: self.typography.clone(),
            },
            palette: self.theme.palette(),
            mode: self.mode.effective(w, self.scale_factor),
            scroll: self.session.scroll,
            target: self.session.pending_target.clone(),
            prefetch_dir: self.session.pending_prefetch_dir,
        });
    }

    pub(crate) fn apply_result(&mut self, mut res: RenderResult) {
        let entry = self.active_entry();
        if !self.session.accepts(&res, entry.id, entry.book.as_ref()) {
            self.stale_drops += 1;
            return;
        }

        if let Some(err) = res.error {
            if let Some(trace) = &mut res.trace {
                trace.failed();
            }
            self.session.chapter_failed();
            self.clear_page(Some(format!("章节加载失败：{err}")));
            return;
        }

        if let Some(log) = &mut self.frame_log {
            log.accept(&mut res);
        }
        self.status_error = None;
        self.session.adopt(&res);
        if !res.chapter_title.is_empty() {
            self.chapter_title = res.chapter_title;
        }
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

        while let Some((delta, trace)) = self.session.next_queued_turn() {
            self.apply_turn(delta, trace);
        }
    }

    pub(crate) fn switch_sample(&mut self, index: usize) {
        if index == self.active_book_idx || index >= self.books.len() {
            return;
        }
        self.active_book_idx = index;
        self.activate_book();
    }

    fn activate_book(&mut self) {
        self.close_failed = false;
        self.cover.reset();
        self.clear_page(None);
        let book = &self.books[self.active_book_idx].book;
        self.chapter_title = book.metadata().title.clone();
        self.session.open(book.as_ref());
        self.restore_saved_progress_for_active();
        self.schedule(Action::Open);
    }

    fn set_theme(&mut self, theme: ThemeKind) {
        if self.theme == theme {
            return;
        }
        self.theme = theme;
        // Theme change ONLY bumps paint_generation — layout is reused verbatim.
        self.session.gens.bump_paint();
        self.session.pending_prefetch_dir = 0;
        self.schedule(Action::Theme);
    }

    fn set_mode(&mut self, mode: ReadingMode) {
        if self.mode != mode {
            self.mode = mode;
            self.request_reflow(Action::Reflow);
        }
    }

    fn scroll_by(&mut self, logical_pixels: f32) {
        if self
            .session
            .scroll_by((logical_pixels * self.scale_factor).round() as i64)
        {
            self.schedule(Action::Turn);
        }
    }

    fn request_reflow(&mut self, action: Action) {
        self.session.reset_scroll();
        self.session.gens.bump_layout();
        // apply_result already set an exact anchor for a settled page. Until then
        // keep the original destination, including fragment and last-page jumps.
        self.session.page_count = 0;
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

    pub(crate) fn jump_to_chapter(
        &mut self,
        spine_index: usize,
        fragment: Option<String>,
        target: PageTarget,
    ) {
        let spine_len = self.active_entry().book.spine().len();
        if spine_index >= spine_len {
            return;
        }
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
        self.session.jump(spine_index, target);
        self.schedule(Action::Jump);
    }

    fn navigate_toc_row(&mut self, index: usize) {
        let row = &self.active_entry().flat_toc[index];
        if row.is_group() {
            return;
        }
        let target_spine = row.spine_index.or_else(|| {
            self.active_entry()
                .book
                .resolve_href(self.session.spine_index, &row.href)
                .and_then(|r| r.spine_index)
        });
        let Some(spine_idx) = target_spine else {
            return;
        };
        self.jump_to_chapter(spine_idx, row.fragment.clone(), PageTarget::START);
    }

    pub(crate) fn turn_page(&mut self, delta: isize) {
        if delta == 0 {
            return;
        }
        if self.session.page_count == 0 {
            // Preserve the input time while waiting for the next page boundary.
            let trace = self.frame_log.as_mut().map(|log| log.input(Action::Turn));
            self.session.queue_turn(delta, trace);
            return;
        }
        self.apply_turn(delta, None);
    }

    pub(crate) fn apply_turn(&mut self, delta: isize, trace: Trace) {
        if self.session.turn(delta) {
            self.schedule_input(Action::Turn, trace);
        }
    }

    pub(crate) fn set_viewport(&mut self, size: (u32, u32), scale: f32) {
        if size == self.viewport_phys && (scale - self.scale_factor).abs() <= 0.001 {
            return;
        }
        let had_viewport = self.viewport_phys != (0, 0);
        self.viewport_phys = size;
        self.scale_factor = scale;
        if had_viewport {
            self.request_reflow(Action::Reflow);
        } else {
            self.session.gens.bump_layout();
            if !self.session.dirty {
                self.schedule(Action::Open);
            }
        }
    }
}

impl App for SepiaApp {
    fn close_requested(&mut self, _window: Window) -> bool {
        self.close_failed = self.progress.as_ref().is_some_and(|writer| !writer.flush());
        !self.close_failed
    }

    fn update(&mut self, app: &mut AppControl<'_>) {
        // A page that finished while close_requested was flushing never reached the reader.
        if app.windows().is_empty() {
            app.quit();
            return;
        }
        if self.worker_tx.is_none() {
            self.start_worker(app.waker());
        }

        while let Some(res) = self.worker_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.apply_result(res);
        }
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.draw(ui);
    }
}

fn default_progress_store() -> Option<JsonProgressStore> {
    ProjectDirs::from("io", "sepia", "Sepia")
        .map(|dirs| JsonProgressStore::new(dirs.data_local_dir().join("progress.json")))
}

pub(crate) fn load_samples() -> Vec<BookEntry> {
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

pub(crate) fn run(cli: CliArgs) -> Result<(), cpui::Error> {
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
