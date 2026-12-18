use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Instant;

use cpui::{App, AppControl, Bitmap, Color, Key, Options, Theme, Ui, Waker};
use crossbeam_channel::{Receiver, Sender, unbounded};
use sepia_core::{
    BookId, ChapterDoc, Generations, ReadingAnchor, ThemeKind, ThemePalette, TypographyConfig,
};
use sepia_layout::{ChapterLayout, LayoutEngine, LayoutParams, discover_font_dir};
use sepia_render::{PageRenderer, RenderCacheStats};

const TOOLBAR_H: f32 = 44.0;
const STATUSBAR_H: f32 = 30.0;
const DEFAULT_SIZE: (f32, f32) = (960.0, 740.0);
const MIN_SIZE: (f32, f32) = (520.0, 420.0);

fn initial_client_size(work_width: f32, work_height: f32) -> (f32, f32) {
    // CPUI reports the work area in logical pixels. Leave room for the native
    // frame, title bar and a small gap around the centered client area.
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
    // Options::centered places the window on the primary screen before showing it.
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

struct FixtureSample {
    id: BookId,
    label: &'static str,
    file_name: &'static str,
    doc: Arc<ChapterDoc>,
}

struct RenderRequest {
    request_id: u64,
    book_id: BookId,
    doc: Arc<ChapterDoc>,
    layout_generation: u64,
    paint_generation: u64,
    params: LayoutParams,
    palette: ThemePalette,
    target_page: usize,
    restore_anchor: Option<ReadingAnchor>,
    prefetch_dir: i8,
}

struct RenderResult {
    request_id: u64,
    book_id: BookId,
    layout_generation: u64,
    paint_generation: u64,
    page_index: usize,
    page_count: usize,
    anchor: ReadingAnchor,
    layout_elapsed_us: u64,
    render_elapsed_us: u64,
    layout_reused: bool,
    from_cache: bool,
    stats: RenderCacheStats,
    width: u32,
    height: u32,
    rgba: Arc<[u8]>,
}

fn spawn_render_worker(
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
            let mut cached_layout: Option<(BookId, u64, ChapterLayout)> = None;

            while let Ok(mut req) = cmd_rx.recv() {
                // Coalesce burst requests (rapid page flips / window resize drags).
                while let Ok(newer) = cmd_rx.try_recv() {
                    req = newer;
                }
                let cancelled = || latest_request.load(Ordering::Relaxed) != req.request_id;
                if cancelled() {
                    continue;
                }

                let (layout_reused, layout_elapsed_us) = match &cached_layout {
                    Some((bid, lgen, _))
                        if *bid == req.book_id && *lgen == req.layout_generation =>
                    {
                        (true, 0)
                    }
                    _ => {
                        let ch = layout_engine.layout_chapter(&req.doc, &req.params);
                        let elapsed = ch.layout_elapsed_us;
                        cached_layout = Some((req.book_id, req.layout_generation, ch));
                        (false, elapsed)
                    }
                };

                if cancelled() {
                    continue;
                }
                let (_, _, chapter) = cached_layout.as_ref().unwrap();
                let page_count = chapter.page_count();
                // Reflow moves page boundaries. Only explicit navigation chooses a new anchor.
                let (page_index, anchor) = match req.restore_anchor {
                    Some(anchor) => (chapter.page_for_anchor(&anchor), anchor),
                    None => {
                        let index = req.target_page.min(page_count.saturating_sub(1));
                        (
                            index,
                            chapter.pages[index].first_anchor(&chapter.spine_href),
                        )
                    }
                };

                renderer.retain_generation(req.layout_generation, req.paint_generation);
                let rendered = renderer.render_page(
                    chapter,
                    page_index,
                    req.palette,
                    req.layout_generation,
                    req.paint_generation,
                );
                if cancelled() {
                    continue;
                }

                let _ = res_tx.send(RenderResult {
                    request_id: req.request_id,
                    book_id: req.book_id,
                    layout_generation: req.layout_generation,
                    paint_generation: req.paint_generation,
                    page_index,
                    page_count,
                    anchor,
                    layout_elapsed_us,
                    render_elapsed_us: rendered.render_elapsed_us,
                    layout_reused,
                    from_cache: rendered.from_cache,
                    stats: renderer.stats(),
                    width: rendered.width,
                    height: rendered.height,
                    rgba: rendered.rgba,
                });
                waker.wake();

                // P1 prefetch: if no newer user command arrived, pre-render adjacent page into L2 cache.
                if req.prefetch_dir != 0 && !cancelled() {
                    let next_page = (page_index as isize + req.prefetch_dir as isize)
                        .clamp(0, page_count.saturating_sub(1) as isize)
                        as usize;
                    if next_page != page_index {
                        let _ = renderer.render_page(
                            chapter,
                            next_page,
                            req.palette,
                            req.layout_generation,
                            req.paint_generation,
                        );
                    }
                }
            }
        })
        .expect("spawn render worker");
}

struct SepiaSpikeApp {
    samples: Vec<FixtureSample>,
    active_sample: usize,
    typography: TypographyConfig,
    theme: ThemeKind,
    gens: Generations,

    page_index: usize,
    page_count: usize,
    current_anchor: ReadingAnchor,
    viewport_phys: (u32, u32),
    scale_factor: f32,

    /// Cached CPUI Bitmap reused verbatim across idle frames.
    page_bitmap: Option<Bitmap>,
    last_layout_us: u64,
    last_render_us: u64,
    last_layout_reused: bool,
    last_from_cache: bool,
    last_stats: RenderCacheStats,
    stale_drops: u64,

    worker_tx: Option<Sender<RenderRequest>>,
    worker_rx: Option<Receiver<RenderResult>>,
    latest_request: Arc<AtomicU64>,
    pending_prefetch_dir: i8,
    restore_position: bool,
    dirty: bool,
}

impl SepiaSpikeApp {
    fn new(samples: Vec<FixtureSample>) -> Self {
        let initial_anchor = ReadingAnchor::start_of(samples[0].file_name);
        Self {
            samples,
            active_sample: 0,
            typography: TypographyConfig::default(),
            theme: ThemeKind::Sepia,
            gens: Generations {
                layout: 1,
                paint: 1,
            },
            page_index: 0,
            page_count: 1,
            current_anchor: initial_anchor,
            viewport_phys: (0, 0),
            scale_factor: 1.0,
            page_bitmap: None,
            last_layout_us: 0,
            last_render_us: 0,
            last_layout_reused: false,
            last_from_cache: false,
            last_stats: RenderCacheStats::default(),
            stale_drops: 0,
            worker_tx: None,
            worker_rx: None,
            latest_request: Arc::new(AtomicU64::new(0)),
            pending_prefetch_dir: 1,
            restore_position: false,
            dirty: true,
        }
    }

    fn active_book(&self) -> &FixtureSample {
        &self.samples[self.active_sample]
    }

    fn start_worker(&mut self, waker: Waker) {
        let (cmd_tx, cmd_rx) = unbounded();
        let (res_tx, res_rx) = unbounded();
        spawn_render_worker(cmd_rx, res_tx, Arc::clone(&self.latest_request), waker);
        self.worker_tx = Some(cmd_tx);
        self.worker_rx = Some(res_rx);
    }

    fn dispatch_render(&mut self) {
        let Some(tx) = &self.worker_tx else {
            return;
        };
        let (w, h) = self.viewport_phys;
        if w == 0 || h == 0 {
            return;
        }
        let sample = &self.samples[self.active_sample];
        let _ = tx.send(RenderRequest {
            request_id: self.latest_request.fetch_add(1, Ordering::Relaxed) + 1,
            book_id: sample.id,
            doc: Arc::clone(&sample.doc),
            layout_generation: self.gens.layout,
            paint_generation: self.gens.paint,
            params: LayoutParams {
                viewport_width_px: w,
                viewport_height_px: h,
                scale_factor: self.scale_factor,
                typography: self.typography.clone(),
            },
            palette: self.theme.palette(),
            target_page: self.page_index,
            restore_anchor: self.restore_position.then(|| self.current_anchor.clone()),
            prefetch_dir: self.pending_prefetch_dir,
        });
        self.dirty = false;
    }

    fn apply_result(&mut self, res: RenderResult) {
        let target_matches = if self.restore_position {
            res.anchor == self.current_anchor
        } else {
            res.page_index == self.page_index.min(res.page_count.saturating_sub(1))
        };
        if res.request_id != self.latest_request.load(Ordering::Relaxed)
            || res.book_id != self.active_book().id
            || res.anchor.spine_href != self.active_book().doc.spine_href
            || res.layout_generation != self.gens.layout
            || res.paint_generation != self.gens.paint
            || !target_matches
        {
            self.stale_drops += 1;
            return;
        }
        self.page_index = res.page_index;
        self.page_count = res.page_count;
        self.current_anchor = res.anchor;
        self.last_layout_us = res.layout_elapsed_us;
        self.last_render_us = res.render_elapsed_us;
        self.last_layout_reused = res.layout_reused;
        self.last_from_cache = res.from_cache;
        self.last_stats = res.stats;
        self.page_bitmap = Bitmap::from_rgba(res.width, res.height, res.rgba);
    }

    fn switch_sample(&mut self, index: usize) {
        if index == self.active_sample || index >= self.samples.len() {
            return;
        }
        self.active_sample = index;
        self.page_index = 0;
        self.page_count = 1;
        self.page_bitmap = None;
        self.current_anchor = ReadingAnchor::start_of(self.samples[index].file_name);
        self.gens.bump_layout();
        self.restore_position = false;
        self.pending_prefetch_dir = 1;
        self.dirty = true;
    }

    fn set_theme(&mut self, theme: ThemeKind) {
        if self.theme == theme {
            return;
        }
        self.theme = theme;
        // Theme change ONLY bumps paint_generation — layout is reused verbatim.
        self.gens.bump_paint();
        self.pending_prefetch_dir = 0;
        self.dirty = true;
    }

    fn adjust_font_size(&mut self, delta: f32) {
        let next = (self.typography.font_size + delta).clamp(12.0, 36.0);
        if (next - self.typography.font_size).abs() < 0.01 {
            return;
        }
        self.typography.font_size = next;
        self.gens.bump_layout();
        self.restore_position = true;
        self.pending_prefetch_dir = 1;
        self.dirty = true;
    }

    fn turn_page(&mut self, delta: isize) {
        let target = (self.page_index as isize + delta)
            .clamp(0, self.page_count.saturating_sub(1) as isize) as usize;
        if target == self.page_index {
            return;
        }
        self.go_to_page(target, if delta >= 0 { 1 } else { -1 });
    }

    fn go_to_page(&mut self, target: usize, prefetch_dir: i8) {
        self.page_index = target;
        self.restore_position = false;
        self.pending_prefetch_dir = prefetch_dir;
        self.dirty = true;
    }

    fn toolbar(&mut self, ui: &mut Ui<'_>, compact: bool) {
        if compact {
            let samples: Vec<_> = self
                .samples
                .iter()
                .enumerate()
                .map(|(idx, sample)| (idx, sample.label))
                .collect();
            let mut index = self.active_sample;
            if ui.select(&mut index, &samples).small().changed() {
                release_pointer_focus(ui);
                self.switch_sample(index);
            }
        } else {
            for idx in 0..self.samples.len() {
                if reader_button(ui, self.samples[idx].label, idx == self.active_sample) {
                    self.switch_sample(idx);
                }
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
        ui.spacer();

        if compact {
            let themes = ThemeKind::ALL.map(|theme| (theme, theme.label()));
            let mut theme = self.theme;
            if ui.select(&mut theme, &themes).small().changed() {
                release_pointer_focus(ui);
                self.set_theme(theme);
            }
        } else {
            for theme in ThemeKind::ALL {
                if reader_button(ui, theme.label(), theme == self.theme) {
                    self.set_theme(theme);
                }
            }
        }
    }

    fn set_viewport(&mut self, size: (u32, u32), scale: f32) {
        if size == self.viewport_phys && (scale - self.scale_factor).abs() <= 0.001 {
            return;
        }
        self.restore_position = self.viewport_phys != (0, 0);
        self.viewport_phys = size;
        self.scale_factor = scale;
        self.gens.bump_layout();
        self.dirty = true;
    }
}

impl App for SepiaSpikeApp {
    fn update(&mut self, app: &mut AppControl<'_>) {
        if self.worker_tx.is_none() {
            self.start_worker(app.waker());
        }

        while let Some(res) = self.worker_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.apply_result(res);
        }

        if app.windows().is_empty() {
            app.quit();
        }
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        fit_initial_window(ui);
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
        ];
        if let Some(key) = navigation.into_iter().find(|&key| ui.key_pressed(key)) {
            ui.clear_focus();
            match key {
                Key::Home => self.go_to_page(0, 1),
                Key::End => self.go_to_page(self.page_count.saturating_sub(1), -1),
                Key::Left | Key::PageUp | Key::Up => self.turn_page(-1),
                _ => self.turn_page(1),
            }
        }

        let (win_w, win_h) = ui.window_size();
        let scale = ui.scale_factor();
        let vp_w_logical = win_w.max(240.0);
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
        let controls = Theme {
            foreground: rgba_to_color(palette.fg),
            muted_foreground: rgba_to_color(palette.muted),
            ..if self.theme == ThemeKind::Night {
                Theme::dark()
            } else {
                Theme::light()
            }
        };

        ui.with_theme(controls, |ui| {
            let compact = win_w < 680.0 * ui.theme().text_scale;
            ui.column().w_fill().h_fill().bg(page_bg).children(|ui| {
                ui.row()
                    .w_fill()
                    .h(TOOLBAR_H)
                    .px(12)
                    .gap(6)
                    .bg(bar_bg)
                    .items_center()
                    .children(|ui| self.toolbar(ui, compact));

                // Main reading viewport (1:1 physical pixel bitmap)
                ui.column()
                    .w_fill()
                    .h(vp_h_logical)
                    .bg(page_bg)
                    .center()
                    .children(|ui| {
                        if let Some(bitmap) = self.page_bitmap.clone() {
                            let resp = ui
                                .image(&bitmap)
                                .size(vp_w_logical, vp_h_logical)
                                .alt("Sepia reading page")
                                .response();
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

                // Bottom status bar with v0.0 telemetry
                ui.row()
                    .w_fill()
                    .h(STATUSBAR_H)
                    .px(14)
                    .gap(12)
                    .bg(bar_bg)
                    .items_center()
                    .children(|ui| {
                        if reader_button(ui, "◀", false) {
                            self.turn_page(-1);
                        }
                        ui.text(format_args!(
                            "第 {} / {} 页",
                            self.page_index + 1,
                            self.page_count
                        ));
                        if reader_button(ui, "▶", false) {
                            self.turn_page(1);
                        }

                        ui.spacer();

                        if win_w < 900.0 * ui.theme().text_scale {
                            ui.text(format_args!(
                                "B{}:@{} | DPI {:.0}%",
                                self.current_anchor.block_index,
                                self.current_anchor.byte_offset,
                                self.scale_factor * 100.0
                            )).muted();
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
                            "Anchor B{}:@{} | DPI {:.0}% ({}x{}) | {} | {} | 字形 {:.0}KB 页缓存 {:.1}MB",
                            self.current_anchor.block_index,
                            self.current_anchor.byte_offset,
                            self.scale_factor * 100.0,
                            self.viewport_phys.0,
                            self.viewport_phys.1,
                            layout_tag,
                            render_tag,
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
    // Return Space to the reader after mouse clicks, keeping keyboard navigation intact.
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

fn load_samples() -> Vec<FixtureSample> {
    let fixture_dir = discover_fixture_dir();
    let specs = [
        (BookId(1), "中文", "chinese.txt", "秋夜读书"),
        (BookId(2), "English", "english.txt", "On Quiet Typography"),
        (BookId(3), "中英混排", "mixed.txt", "Sepia v0.0 混排测试"),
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
            FixtureSample {
                id,
                label,
                file_name,
                doc: Arc::new(ChapterDoc::from_plain_text(file_name, title, &raw)),
            }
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

/// Runs headless end-to-end v0.0 benchmarks & reports real timings, cache budgets, and RSS memory.
fn run_v0_benchmark() {
    let t_boot = Instant::now();
    let samples = load_samples();
    let font_dir = discover_font_dir();
    let mut layout_engine = LayoutEngine::new(font_dir.as_deref());
    let mut renderer = PageRenderer::default();
    let init_ms = t_boot.elapsed().as_secs_f64() * 1000.0;

    println!("=== Sepia v0.0 Core Pipeline Benchmark ===");
    println!("Font dir: {:?}", font_dir);
    for info in layout_engine.loaded_fonts() {
        println!(
            "  Loaded font: {} ({:.2} MiB) -> {:?}",
            info.file_name,
            info.byte_len as f64 / (1024.0 * 1024.0),
            info.registered_families
        );
    }
    println!("Init (fixtures + FontContext + Plan A fonts): {init_ms:.2} ms");
    if let Some(rss_kb) = read_vm_rss_kb() {
        println!("RSS after init: {:.1} MiB", rss_kb as f64 / 1024.0);
    }

    let mut pgen = 1u64;
    for (idx, (w, h, scale, tag)) in [
        (900u32, 700u32, 1.0f32, "100% 900x700"),
        (1125, 875, 1.25, "125% 1125x875"),
        (1350, 1050, 1.5, "150% 1350x1050"),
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
        let doc = &samples[2].doc; // mixed.txt
        let ch = layout_engine.layout_chapter(doc, &params);
        let p0_cold = renderer.render_page(&ch, 0, ThemeKind::Sepia.palette(), lgen, pgen);
        let p0_hit = renderer.render_page(&ch, 0, ThemeKind::Sepia.palette(), lgen, pgen);
        // Theme switch (paint_gen only — no relayout!)
        pgen += 1;
        let p0_night = renderer.render_page(&ch, 0, ThemeKind::Night.palette(), lgen, pgen);
        let _bmp = Bitmap::from_rgba(p0_night.width, p0_night.height, p0_night.rgba.clone())
            .expect("valid bitmap");

        let stats = renderer.stats();
        println!(
            "[{tag}] pages={}, lines={}, layout={:.2}ms, cold_render={:.2}ms, cache_hit={} ({:.3}ms), theme_repaint={:.2}ms | glyph={:.0}KiB ({}), page_cache={:.1}MiB ({})",
            ch.page_count(),
            ch.total_lines,
            ch.layout_elapsed_us as f64 / 1000.0,
            p0_cold.render_elapsed_us as f64 / 1000.0,
            p0_hit.from_cache,
            p0_hit.render_elapsed_us as f64 / 1000.0,
            p0_night.render_elapsed_us as f64 / 1000.0,
            stats.glyph_bytes as f64 / 1024.0,
            stats.glyph_entries,
            stats.page_bytes as f64 / (1024.0 * 1024.0),
            stats.page_entries,
        );
        pgen += 1;
    }

    // Stress repeated page flipping across long-paragraph.txt at 1080p
    let params_1080 = LayoutParams {
        viewport_width_px: 1920,
        viewport_height_px: 1080,
        scale_factor: 1.5,
        typography: TypographyConfig::default(),
    };
    let ch_long = layout_engine.layout_chapter(&samples[3].doc, &params_1080);
    renderer.retain_generation(999, 999);
    let t_flip = Instant::now();
    for round in 0..20 {
        let p = round % ch_long.page_count();
        let _ = renderer.render_page(&ch_long, p, ThemeKind::Sepia.palette(), 999, 999);
    }
    let avg_flip_ms = t_flip.elapsed().as_secs_f64() * 1000.0 / 20.0;
    println!(
        "20x page flips (1080p long-paragraph, {} pages): avg={avg_flip_ms:.2}ms/flip, stats={:?}",
        ch_long.page_count(),
        renderer.stats()
    );
    if let Some(rss_kb) = read_vm_rss_kb() {
        println!(
            "RSS after 1080p+4K benchmark: {:.1} MiB",
            rss_kb as f64 / 1024.0
        );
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

/// CPUI baseline without fixtures, bundled reading fonts or a render worker.
struct EmptyWindow;

impl App for EmptyWindow {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        fit_initial_window(ui);
    }
}

fn main() -> Result<(), cpui::Error> {
    if std::env::args().any(|a| a == "--bench") {
        run_v0_benchmark();
        return Ok(());
    }

    let options = Options::new("Sepia v0.0 — 核心排版管线验证")
        .size(DEFAULT_SIZE.0, DEFAULT_SIZE.1)
        .min_size(MIN_SIZE.0, MIN_SIZE.1)
        .centered();
    if std::env::args().any(|a| a == "--empty-window") {
        return cpui::run(options, EmptyWindow);
    }
    cpui::run(options, SepiaSpikeApp::new(load_samples()))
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
        let mut app = SepiaSpikeApp::new(load_samples());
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
        let mut app = SepiaSpikeApp::new(load_samples());
        app.page_count = 3;
        let mut ctx = cpui::Context::new(Theme::light());
        let mut target = cpui::Offscreen::new(960.0, 740.0, 1.25).unwrap();
        ctx.frame(&mut target, &mut app);
        for key in [Key::Tab, Key::Enter, Key::Home, Key::Space] {
            ctx.input.keys.push(key);
            ctx.frame(&mut target, &mut app);
        }
        assert_eq!(app.page_index, 1);
    }

    fn reader(size: (u32, u32)) -> (SepiaSpikeApp, Receiver<()>) {
        let mut app = SepiaSpikeApp::new(load_samples());
        let (wake_tx, wakes) = unbounded();
        app.start_worker(Waker::new(move || {
            let _ = wake_tx.send(());
        }));
        app.switch_sample(3);
        app.set_viewport(size, 1.0);
        (app, wakes)
    }

    fn request(app: &mut SepiaSpikeApp) -> RenderResult {
        assert!(app.dirty);
        app.dispatch_render();
        app.worker_rx
            .as_ref()
            .unwrap()
            .recv_timeout(TIMEOUT)
            .unwrap()
    }

    fn render(app: &mut SepiaSpikeApp) {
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

        // Return to the same page. Only the request ID distinguishes these results.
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
            app.adjust_font_size(-2.0);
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
}
