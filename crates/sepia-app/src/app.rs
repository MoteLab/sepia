mod close;
mod cover;
mod library;
mod open;
mod progress;
mod settings;
#[cfg(test)]
pub(crate) mod tests;
pub(crate) mod toc;
pub(crate) mod view;
mod window;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use cpui::{App, AppControl, Frame, Rect, Ui, Waker, Window};
use crossbeam_channel::{Receiver, Sender, unbounded};
use sepia_core::{
    BookId, BookSource, JsonProgressStore, PlainTextBook, ReadingAnchor, SubpixelMode, ThemeKind,
    TocItem,
};
use sepia_render::RenderCacheStats;

use crate::cli::CliArgs;
use crate::frame_log::{Action, FrameLog, Trace};
use crate::presentation::ReadingMode;
use crate::scheduler::{Plan, Scheduler};
use crate::session::{PageTarget, ReadingSession, Turn};
use crate::worker::{RenderRequest, RenderResult, WorkerCommand, spawn_render_worker};
use cover::CoverLoader;
use progress::ProgressWriter;
use settings::{Settings, SettingsFile};
use view::SettingsView;
use view::{DEFAULT_SIZE, EmptyWindow, MIN_SIZE};
pub(crate) use window::interface_fonts;
use window::{TITLE, Windows};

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Accuracy {
    Estimated,
    Calculated,
}

pub(crate) struct BookEntry {
    id: BookId,
    label: String,
    /// Canonical path for opening the book and importing legacy progress (`None` for ephemeral built-in samples).
    book_key: Option<String>,
    probe: Option<sepia_storage::Probe>,
    pub(crate) book: Arc<dyn BookSource>,
    flat_toc: Vec<FlatTocRow>,
    toc_by_spine: Arc<[toc::ChapterToc]>,
    prefix: Vec<u64>,
    accuracy: Accuracy,
    painted: bool,
}

impl BookEntry {
    fn empty() -> Self {
        Self::from_source(
            BookId(0),
            "Sepia",
            None,
            Arc::new(PlainTextBook::single_chapter("Sepia", "empty", "")),
        )
    }

    fn from_source(
        id: BookId,
        label: impl Into<String>,
        book_key: Option<String>,
        book: Arc<dyn BookSource>,
    ) -> Self {
        let mut flat_toc = Vec::new();
        flatten_toc(book.toc(), 0, &mut flat_toc);
        let toc_by_spine = toc::index(&flat_toc, book.spine().len());
        let chapter_weights = book.estimated_chapter_weights();
        // In a single chapter its weight cancels out of every fraction.
        let accuracy = if chapter_weights.len() < 2 {
            Accuracy::Calculated
        } else {
            Accuracy::Estimated
        };
        Self {
            id,
            label: label.into(),
            book_key,
            probe: None,
            book,
            flat_toc,
            toc_by_spine,
            prefix: Self::prefix_sums(chapter_weights),
            accuracy,
            painted: false,
        }
    }

    fn calibrate(&mut self, weights: Vec<u64>) {
        self.prefix = Self::prefix_sums(weights);
        self.accuracy = Accuracy::Calculated;
    }

    fn prefix_sums(mut weights: Vec<u64>) -> Vec<u64> {
        let mut sum = 0u64;
        for weight in &mut weights {
            let current = *weight;
            *weight = sum;
            sum = sum.saturating_add(current.max(1));
        }
        weights.push(sum);
        weights
    }

    fn progress(&self, spine_index: usize, chapter_frac: f64) -> f32 {
        let Some(&total) = self.prefix.last().filter(|&&n| n > 0) else {
            return 0.0;
        };
        let Some([before, after, ..]) = self.prefix.get(spine_index..) else {
            return 0.0;
        };
        let weight = after - before;
        let done = *before as f64 + weight as f64 * chapter_frac;
        ((done / total as f64) * 100.0).clamp(0.0, 100.0) as f32
    }
}

pub(crate) struct SepiaApp {
    books: Vec<BookEntry>,
    pub(crate) active_book_idx: usize,
    next_book_id: u64,
    is_sample_mode: bool,

    pub(crate) settings: Settings,
    settings_file: Option<SettingsFile>,
    settings_result: Option<Receiver<bool>>,
    windows: Windows,
    notice: Option<&'static str>,
    pub(crate) session: ReadingSession,
    chapter_title: String,
    pub(crate) frame_log: Option<FrameLog>,
    viewport_phys: (u32, u32),
    scale_factor: f32,

    scheduler: Scheduler,
    opening: Option<open::PendingOpen>,
    failed_path: Option<PathBuf>,
    presented: Option<u64>,
    after_paint: Option<Plan>,
    cover: CoverLoader,
    shelf: Option<view::Shelf>,
    shelf_cache: view::ShelfCache,
    marks: Option<view::Marks>,
    note: Option<view::Note>,
    search: Option<crate::search::Search>,
    selection: Option<crate::search::Selection>,
    regions: crate::regions::Regions,
    show_toc: bool,
    toc_sliding: bool,
    deferred_page: Option<RenderResult>,
    settings_view: SettingsView,
    pub(crate) status_error: Option<String>,

    pub(crate) page_bitmap: Option<Arc<crate::presentation::PageView>>,
    page_theme: Option<ThemeKind>,
    page_width_limit: u32,
    page_revision: u64,
    page_clip_left: f32,
    last_layout_us: u64,
    last_render_us: u64,
    last_layout_reused: bool,
    last_from_cache: bool,
    last_stats: RenderCacheStats,
    last_layout_cache_bytes: usize,
    pub(crate) stale_drops: u64,

    library_dir: Option<PathBuf>,
    library: Option<library::Client>,
    progress: Option<ProgressWriter>,
    restoring_json: Option<Receiver<progress::RestoreResult>>,
    navigation_at: Option<i64>,
    restore_failed: bool,
    closing: Option<close::Closing>,
    close_error: Option<&'static str>,
    waker: Option<Waker>,

    worker_tx: Option<Sender<WorkerCommand>>,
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
            settings: Settings::default(),
            settings_file: None,
            settings_result: None,
            windows: Windows::default(),
            notice: None,
            chapter_title: initial_title,
            frame_log: FrameLog::from_env(),
            viewport_phys: (0, 0),
            scale_factor: 1.0,
            scheduler: Scheduler::default(),
            opening: None,
            failed_path: None,
            presented: None,
            after_paint: None,
            cover: CoverLoader::default(),
            shelf: None,
            shelf_cache: view::ShelfCache::default(),
            marks: None,
            note: None,
            search: None,
            selection: None,
            regions: Default::default(),
            show_toc: false,
            toc_sliding: false,
            deferred_page: None,
            settings_view: SettingsView::default(),
            status_error: None,
            page_bitmap: None,
            page_theme: None,
            page_width_limit: u32::MAX,
            page_revision: 0,
            page_clip_left: 0.0,
            last_layout_us: 0,
            last_render_us: 0,
            last_layout_reused: false,
            last_from_cache: false,
            last_stats: RenderCacheStats::default(),
            last_layout_cache_bytes: 0,
            stale_drops: 0,
            library_dir: None,
            library: None,
            progress: progress_store.map(ProgressWriter::new),
            restoring_json: None,
            navigation_at: None,
            restore_failed: false,
            closing: None,
            close_error: None,
            waker: None,
            worker_tx: None,
            worker_rx: None,
        }
    }

    pub(crate) fn empty(progress_store: Option<JsonProgressStore>) -> Self {
        let mut app = Self::from_samples(vec![BookEntry::empty()], progress_store);
        app.is_sample_mode = false;
        app
    }

    pub(crate) fn from_epub_path(
        path: &Path,
        progress_store: Option<JsonProgressStore>,
    ) -> Result<Self, String> {
        let entry = BookEntry::from_epub(BookId(1), path)?;
        let mut app = Self::from_samples(vec![entry], progress_store);
        app.is_sample_mode = false;
        app.restore_saved_progress_for_active();
        Ok(app)
    }

    fn has_book(&self) -> bool {
        self.active_entry().id != BookId(0)
    }

    fn active_entry(&self) -> &BookEntry {
        &self.books[self.active_book_idx]
    }

    fn restore_saved_progress_for_active(&mut self) {
        self.restore_failed = false;
        if self.library.is_some() {
            self.open_library_entry();
            return;
        }
        let Some(writer) = &mut self.progress else {
            return;
        };
        let entry = &self.books[self.active_book_idx];
        let Some(key) = &entry.book_key else {
            writer.flush();
            return;
        };
        if !self.is_sample_mode
            && let Some(waker) = &self.waker
        {
            self.restoring_json = Some(writer.begin_restore(key, &self.scheduler, waker.clone()));
            return;
        }
        let saved = writer.restore(key);
        self.restore_json(saved);
    }

    fn poll_json(&mut self) {
        let Some(pending) = &self.restoring_json else {
            return;
        };
        let result = match pending.try_recv() {
            Ok(result) => result,
            Err(crossbeam_channel::TryRecvError::Empty) => return,
            Err(crossbeam_channel::TryRecvError::Disconnected) => Err(()),
        };
        self.restoring_json = None;
        if let Some(writer) = &mut self.progress {
            writer.remember(&result);
        }
        self.restore_json(result);
        self.schedule(Action::Open);
    }

    fn restore_json(&mut self, result: progress::RestoreResult) {
        let entry = self.active_entry();
        let Ok(saved) = result else {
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
        if self.restore_failed && self.library.is_some() {
            if let Some(path) = self.active_entry().book_key.clone() {
                self.open_epub_file(Path::new(&path));
            }
        } else if self.restore_failed {
            self.restore_saved_progress_for_active();
            if !self.restore_failed {
                self.schedule(Action::Open);
            }
        } else if let Some(client) = &self.library {
            client.retry();
        } else if let Some(writer) = &self.progress {
            writer.retry();
        }
    }

    fn persist_progress(&mut self) {
        let at = self.navigation_at.take();
        if self.restore_failed {
            return;
        }
        let entry = &self.books[self.active_book_idx];
        if let (Some(client), Some(at)) = (&self.library, at) {
            client.adopted(entry, &self.session, at);
            if let Some(shelf) = &mut self.shelf {
                // The reader can return to the shelf before a turn finishes.
                // Read after the save, including any newer position from another window.
                shelf.refresh(client, None);
            }
        }
        if let Some(writer) = &mut self.progress
            && let Some(key) = &entry.book_key
        {
            writer.submit(
                key,
                &entry.book.metadata().title,
                &self.session.current_anchor,
                at,
            );
        }
    }

    pub(crate) fn progress_error(&self) -> bool {
        self.restore_failed
            || self.close_error.is_some()
            || self.library.as_ref().is_some_and(library::Client::failed)
            || self.progress.as_ref().is_some_and(ProgressWriter::failed)
    }

    fn clear_page(&mut self, error: Option<String>) {
        self.presented = None;
        self.after_paint = None;
        self.deferred_page = None;
        self.regions = Default::default();
        self.page_bitmap = None;
        self.page_theme = None;
        self.status_error = error;
        if let Some(log) = &mut self.frame_log {
            log.clear_accepted();
        }
    }

    fn navigation_in_flight(&self) -> bool {
        self.navigation_at.is_some() || self.session.has_queued_turns()
    }

    pub(crate) fn start_worker(&mut self, waker: Waker) {
        self.waker = Some(waker.clone());
        if let Some(dir) = self.library_dir.take() {
            self.library = Some(library::Client::start(dir, waker.clone()));
            if self.shelf.is_some() {
                self.show_shelf();
            } else {
                self.open_library_entry();
            }
        }
        if let Some(writer) = &mut self.progress {
            writer.waker = Some(waker.clone());
        }
        let (cmd_tx, cmd_rx) = unbounded();
        let (res_tx, res_rx) = unbounded();
        let preload_fonts = self.shelf.is_none();
        spawn_render_worker(
            self.scheduler.shared.clone(),
            cmd_rx,
            res_tx,
            Arc::clone(&self.session.latest_request),
            waker,
            preload_fonts,
        );
        self.worker_tx = Some(cmd_tx);
        self.worker_rx = Some(res_rx);
    }

    pub(crate) fn init_shelf_for_bench(&mut self, dir: PathBuf) {
        self.library_dir = Some(dir.clone());
        self.shelf = Some(view::Shelf::default());
        self.load_settings(dir.join("config.toml"));
        let _ = self.windows.load(dir.join("window_state.toml"));
    }

    pub(crate) fn init_library_for_bench(&mut self, dir: PathBuf) {
        self.library_dir = Some(dir.clone());
        self.load_settings(dir.join("config.toml"));
        let _ = self.windows.load(dir.join("window_state.toml"));
    }

    pub(crate) fn flush_library_for_bench(&self) {
        if let Some(client) = &self.library {
            let _ = client.flush();
        }
    }

    pub(crate) fn last_cache_summary(&self) -> (usize, usize, usize, usize, usize) {
        let s = self.last_stats;
        let search = self
            .search
            .as_ref()
            .map_or(0, crate::search::Search::approx_bytes);
        (
            s.glyph_bytes,
            s.page_bytes,
            s.image_bytes,
            self.last_layout_cache_bytes,
            search,
        )
    }

    pub(crate) fn schedule(&mut self, action: Action) {
        self.schedule_input(action, None, None);
    }

    fn schedule_input(&mut self, action: Action, queued: Trace, at: Option<i64>) {
        // A reversal or a new destination supersedes any page waiting for the drawer.
        self.deferred_page = None;
        // Explicit navigation supersedes the fallback used after a failed restore.
        if matches!(action, Action::Turn | Action::Jump) {
            self.navigation_at = Some(at.unwrap_or_else(sepia_storage::interaction_time));
            if let Some(client) = &mut self.library {
                client.navigation();
            } else {
                self.restore_failed = false;
                self.restoring_json = None;
            }
        }
        if let Some(log) = &mut self.frame_log {
            log.schedule(action, queued);
        }
        self.session.dirty = true;
    }

    pub(crate) fn dispatch_render(&mut self) {
        if self.restoring_json.is_some() {
            return;
        }
        let Some(tx) = &self.worker_tx else {
            return;
        };
        let (w, h) = self.viewport_phys;
        if w == 0 || h == 0 {
            return;
        }
        let entry = &self.books[self.active_book_idx];
        let request_id = self.session.next_request();
        let _ = tx.send(WorkerCommand::Render(Box::new(RenderRequest {
            selection: self.selection.clone(),
            request_id,
            trace: self
                .frame_log
                .as_mut()
                .and_then(|log| log.dispatch(request_id)),
            book_id: entry.id,
            book: Arc::clone(&entry.book),
            toc_by_spine: Arc::clone(&entry.toc_by_spine),
            spine_index: self.session.spine_index,
            layout_generation: self.session.gens.layout,
            paint_generation: self.session.gens.paint,
            params: self
                .settings
                .page_params(self.show_toc, (w, h), self.scale_factor),
            palette: self.settings.theme.palette(),
            subpixel_mode: self.settings.subpixel_mode,
            mode: self.settings.mode.effective(w, self.scale_factor),
            scroll: self.session.scroll,
            scroll_anchor_delta: self.session.scroll_anchor_delta(),
            spread_left_odd: self.session.spread_left_odd,
            target: self.session.pending_target.clone(),
            prefetch_dir: self.session.pending_prefetch_dir,
        })));
    }

    fn poll_render_results(&mut self) {
        while let Some(res) = self.worker_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.apply_result(res);
        }
    }

    fn set_toc_sliding(&mut self, sliding: bool) {
        self.toc_sliding = sliding;
        if !sliding && let Some(page) = self.deferred_page.take() {
            self.apply_result(page);
        }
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
            self.navigation_at = None;
            if self.shelf.is_some() {
                self.release_reader();
            } else {
                self.clear_page(Some(format!("章节加载失败：{err}")));
            }
            return;
        }

        // Keep the current line breaks, progress and bitmap together until the
        // drawer reaches its destination. The first page can appear immediately.
        if self.toc_sliding && self.page_bitmap.is_some() && self.session.page_count == 0 {
            self.deferred_page = Some(res);
            return;
        }

        if let Some(log) = &mut self.frame_log {
            log.accept(&mut res);
        }
        self.status_error = None;
        let mode = self
            .settings
            .mode
            .effective(self.viewport_phys.0, self.scale_factor);
        self.session.adopt(&res, mode);
        self.presented = Some(res.request_id);
        if !res.chapter_title.is_empty() {
            self.chapter_title = res.chapter_title;
        }
        self.last_layout_us = res.layout_elapsed_us;
        self.last_render_us = res.render_elapsed_us;
        self.last_layout_reused = res.layout_reused;
        self.last_from_cache = res.from_cache;
        self.last_stats = res.stats;
        self.last_layout_cache_bytes = res.layout_cache_bytes;
        self.regions = res.regions;
        self.page_bitmap = res.page;
        self.page_theme = self.page_bitmap.as_ref().map(|_| self.settings.theme);
        self.page_revision = res.request_id;
        let persist_start = self.frame_log.as_ref().map(|_| Instant::now());
        self.persist_progress();
        if let (Some(log), Some(start)) = (&mut self.frame_log, persist_start) {
            log.record_persist(start.elapsed());
        }

        self.replay_turns();
    }

    fn restoring_position(&self) -> bool {
        self.restoring_json.is_some()
            || self
                .library
                .as_ref()
                .is_some_and(library::Client::restoring)
    }

    fn replay_turns(&mut self) {
        // A relative turn belongs to the restored page. Only an explicit jump
        // can supersede an earlier reading position before verification.
        if !self.restoring_position() {
            while let Some((delta, at, trace)) = self.session.next_queued_turn() {
                self.apply_turn(delta, at, trace);
            }
        }
        if self.shelf.is_some() {
            self.finish_shelf_return();
        }
    }

    fn schedule_background(&mut self, waker: Waker) {
        let Some(request) = self.presented.take() else {
            return;
        };
        let entry = self.active_entry();
        let len = entry.book.spine().len();
        if len < 2 || self.page_bitmap.is_none() {
            return;
        }
        let index = self.session.spine_index;
        let neighbor = if self.session.pending_prefetch_dir < 0 {
            index.checked_sub(1)
        } else {
            (index + 1 < len).then_some(index + 1)
        };
        let plan = Plan {
            id: entry.id,
            book: Arc::downgrade(&entry.book),
            request,
            latest: Arc::downgrade(&self.session.latest_request),
            neighbor,
            calculate: entry.accuracy == Accuracy::Estimated,
            waker,
        };
        if entry.painted {
            self.scheduler.presented(plan);
        } else {
            // CPUI can run several UI passes before painting. A wake runs
            // App::update only after this frame, so no scan races first paint.
            plan.waker.wake();
            self.after_paint = Some(plan);
        }
    }

    pub(crate) fn start_after_paint(&mut self) {
        if let Some(plan) = self.after_paint.take() {
            self.books[self.active_book_idx].painted = true;
            self.scheduler.presented(plan);
        }
    }

    fn poll_calculation(&mut self) {
        while let Ok((id, weights)) = self.scheduler.calculated.try_recv() {
            let entry = &mut self.books[self.active_book_idx];
            if entry.id == id && weights.len() == entry.book.spine().len() {
                if let Some(client) = &self.library {
                    client.cache(id, &weights);
                }
                entry.calibrate(weights);
            }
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
        self.navigation_at = None;
        self.restoring_json = None;
        self.close_error = None;
        self.note = None;
        self.search = None;
        self.selection = None;
        self.marks = None;
        self.cover.reset();
        self.clear_page(None);
        let book = &self.books[self.active_book_idx].book;
        self.chapter_title = book.metadata().title.clone();
        self.session.open(book.as_ref());
        self.restore_saved_progress_for_active();
        self.schedule(Action::Open);
    }

    fn set_theme(&mut self, theme: ThemeKind) {
        if self.settings.theme == theme {
            return;
        }
        self.settings.theme = theme;
        if self.shelf.is_some() {
            return;
        }
        // Theme change ONLY bumps paint_generation — layout is reused verbatim.
        self.session.gens.bump_paint();
        self.session.pending_prefetch_dir = 0;
        self.schedule(Action::Theme);
    }

    fn set_subpixel_mode(&mut self, mode: SubpixelMode) {
        if self.settings.subpixel_mode == mode {
            return;
        }
        self.settings.subpixel_mode = mode;
        if self.shelf.is_some() {
            return;
        }
        // Subpixel AA change ONLY bumps paint_generation — layout is reused verbatim.
        self.session.gens.bump_paint();
        self.session.pending_prefetch_dir = 0;
        self.schedule(Action::Theme);
    }

    fn set_mode(&mut self, mode: ReadingMode) {
        if self.settings.mode != mode {
            self.settings.mode = mode;
            self.request_reflow(Action::Reflow);
        }
    }

    fn scroll_by(&mut self, logical_pixels: f32) {
        if logical_pixels != 0. && self.settings.mode == ReadingMode::Scroll {
            self.relative_turn(Turn::Scroll(logical_pixels));
        }
    }

    fn request_reflow(&mut self, action: Action) {
        if self.shelf.is_some() {
            return;
        }
        self.session.reset_scroll();
        self.session.gens.bump_layout();
        // apply_result already set an exact anchor for a settled page. Until then
        // keep the original destination, including fragment and last-page jumps.
        self.session.page_count = 0;
        // A font edit can also change the width cap in the next UI pass.
        // Coalesce the two changes without losing the original input time.
        if !self.session.dirty {
            self.schedule(action);
        }
    }

    fn adjust_font_size(&mut self, delta: f32) {
        let next = (self.settings.typography.font_size + delta).clamp(12.0, 36.0);
        if (next - self.settings.typography.font_size).abs() < 0.01 {
            return;
        }
        self.settings.typography.font_size = next;
        self.request_reflow(Action::FontSize);
    }

    fn adjust_line_height(&mut self, next: f32) {
        let clamped = (next * 20.0).round() / 20.0;
        let clamped = clamped.clamp(1.2, 2.2);
        if (clamped - self.settings.typography.line_height_ratio).abs() < 0.005 {
            return;
        }
        self.settings.typography.line_height_ratio = clamped;
        self.request_reflow(Action::Reflow);
    }

    fn adjust_margin_x(&mut self, next: f32) {
        let clamped = next.clamp(16.0, 160.0).round();
        if (clamped - self.settings.typography.margin_x).abs() < 0.5 {
            return;
        }
        self.settings.typography.margin_x = clamped;
        self.request_reflow(Action::Reflow);
    }

    fn adjust_margin_y(&mut self, next: f32) {
        let clamped = next.clamp(16.0, 100.0).round();
        if (clamped - self.settings.typography.margin_y).abs() < 0.5 {
            return;
        }
        self.settings.typography.margin_y = clamped;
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
        if delta != 0 {
            self.relative_turn(Turn::Page(delta));
        }
    }

    fn relative_turn(&mut self, delta: Turn) {
        if !self.has_book() {
            return;
        }
        let at = sepia_storage::interaction_time();
        if self.session.has_queued_turns()
            || self.session.waiting_for_page(delta)
            || self.restoring_position()
        {
            // A turn queued before a newer write in another window must never win on replay.
            let trace = self.frame_log.as_mut().map(|log| log.input(delta.action()));
            self.session.queue_turn(delta, at, trace);
            return;
        }
        self.apply_turn(delta, at, None);
    }

    pub(crate) fn apply_turn(&mut self, delta: Turn, at: i64, trace: Trace) {
        let moved = match delta {
            Turn::ChapterStart(offset) => self.session.turn_chapter(offset, PageTarget::START),
            Turn::ChapterEnd => self.session.turn_chapter(0, PageTarget::LastPage),
            Turn::Page(direction) => self.session.turn(direction),
            Turn::Line(pixels) | Turn::Scroll(pixels) => self
                .session
                .scroll_by((pixels * self.scale_factor).round() as i64),
        };
        if moved {
            self.schedule_input(delta.action(), trace, Some(at));
        }
    }

    pub(super) fn open_in_new_window(&mut self, path: Option<&Path>) {
        let Ok(exe) = std::env::current_exe() else {
            self.notice = Some("无法打开新窗口");
            return;
        };
        let mut cmd = std::process::Command::new(exe);
        if let Some(book) = path {
            cmd.arg(book);
        }
        if cmd.spawn().is_err() {
            self.notice = Some("无法打开新窗口");
        }
    }

    pub(crate) fn set_viewport(&mut self, size: (u32, u32), scale: f32) {
        if size == self.viewport_phys && (scale - self.scale_factor).abs() <= 0.001 {
            return;
        }
        let had_viewport = self.viewport_phys != (0, 0);
        let old_scale = self.scale_factor;
        if had_viewport {
            // A native resize can trigger a redraw before the worker's wake.
            // Present a completed frame before superseding its request.
            self.poll_render_results();
            if (scale - old_scale).abs() > 0.001 && old_scale > 0.0 {
                self.session.rescale_scroll_anchor(scale / old_scale);
            }
        }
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
        self.request_close();
        false
    }

    fn update(&mut self, app: &mut AppControl<'_>) {
        if !app.windows().contains(&Window::MAIN) {
            app.quit();
            return;
        }
        if self.closing.is_some() {
            if self.poll_close() {
                app.close_window(Window::MAIN);
            }
            return;
        }
        self.start_after_paint();
        if self.worker_tx.is_none() {
            self.start_worker(app.waker());
        }

        self.poll_library();

        self.poll_render_results();
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        if self.closing.is_some() {
            ui.column().fill().bg_surface().center().children(|ui| {
                ui.text("正在保存…").muted();
            });
        } else {
            self.draw(ui);
        }
    }

    fn paint(&mut self, tag: u32, frame: &mut Frame<'_>, rect: Rect) {
        if tag == view::PAGE
            && let Some(page) = &self.page_bitmap
        {
            // The drawer covers the page up to this edge. Its own damage
            // exposes the strip we need to repaint as it slides back.
            let left = rect.x.max(self.page_clip_left);
            let clip = Rect::new(left, rect.y, rect.right() - left, rect.h);
            // The worker already rasterized at device resolution.
            page.paint(frame, rect, clip);
        }
    }
}

#[cfg(test)]
pub(crate) fn load_samples() -> Vec<BookEntry> {
    let specs = [
        (
            BookId(1),
            "中文",
            "chinese.txt",
            "秋夜读书",
            sepia_core::test_fixtures::CHINESE,
        ),
        (
            BookId(2),
            "English",
            "english.txt",
            "On Quiet Typography",
            sepia_core::test_fixtures::ENGLISH,
        ),
        (
            BookId(3),
            "中英混排",
            "mixed.txt",
            "Sepia 混排测试",
            sepia_core::test_fixtures::MIXED,
        ),
        (
            BookId(4),
            "超长段落",
            "long-paragraph.txt",
            "超长单段落压测",
            sepia_core::test_fixtures::LONG_PARAGRAPH,
        ),
    ];

    specs
        .into_iter()
        .map(|(id, label, file_name, title, raw)| {
            let book = Arc::new(PlainTextBook::single_chapter(title, file_name, raw));
            BookEntry::from_source(id, label, None, book)
        })
        .collect()
}

pub(crate) fn run(cli: CliArgs) -> Result<(), cpui::Error> {
    let progress_store = cli.progress_file.map(JsonProgressStore::new);

    if cli.empty_window {
        let options = window::app_options(format!("{TITLE} — 空窗基线"))
            .size(DEFAULT_SIZE.0, DEFAULT_SIZE.1)
            .min_size(MIN_SIZE.0, MIN_SIZE.1)
            .centered();
        return cpui::run(options, EmptyWindow);
    }

    let mut app = SepiaApp::empty(progress_store);
    if let Some(path) = cli.epub_path.as_deref() {
        app.open_epub_file(path);
    }
    if let Some(dirs) = crate::paths::app_dirs() {
        if app.progress.is_none() {
            app.library_dir = Some(dirs.data_local_dir.clone());
            if cli.epub_path.is_none() {
                app.shelf = Some(view::Shelf::default());
            }
        }
        app.load_settings(dirs.config_dir.join("config.toml"));
        if app
            .windows
            .load(dirs.data_local_dir.join("window_state.toml"))
            .is_err()
        {
            app.notice = Some("无法读取窗口尺寸，本次使用默认尺寸");
        }
    }
    cpui::run(app.window_options(), app)
}
