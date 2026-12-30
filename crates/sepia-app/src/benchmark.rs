use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use cpui::{Context, Key, Offscreen, Theme, Waker};
use crossbeam_channel::unbounded;
use sepia_core::{BookSource, ChapterDoc, ThemeKind, TypographyConfig};
use sepia_epub::EpubBook;
use sepia_layout::{LayoutEngine, LayoutParams, discover_font_dir};
use sepia_render::PageRenderer;

use crate::{app::SepiaApp, epub_bench};

const BENCH_SAMPLE_TEXT: &str = "\
Sepia 排版渲染基准样本

在 Rust 生态中构建零 GPU 依赖的桌面阅读器，核心渲染链路拆解为：CPUI 窗口宿主 → Parley 文本塑形（Text Shaping）→ Swash 灰度光栅化 → RGBA Bitmap 1:1 物理像素呈现。

当一句话里同时出现“中文引号”、（全角括号）、《书名号》、英文缩写（如 EPUB 3.3、UTF-8、DPI 125%/150%）、长标识符 `ReadingAnchor::from_byte_index` 以及破折号——例如“这是一段测试文本”——排版引擎需保证中文禁则与中英混排微距准确对齐。";

pub(crate) fn run_benchmark(mode: Option<&str>, epub_path: Option<&Path>) {
    match mode {
        Some("shelf") => {
            bench_cold_shelf();
            return;
        }
        Some("open") => {
            bench_open_first_screen(epub_path.expect("--bench-mode open requires an EPUB path"));
            return;
        }
        Some("idle") => {
            bench_idle_cpu(epub_path.expect("--bench-mode idle requires an EPUB path"));
            return;
        }
        Some("rss-1080p") => {
            bench_reading_rss(
                epub_path.expect("--bench-mode rss-1080p requires an EPUB path"),
                1920,
                1080,
                1.5,
            );
            return;
        }
        Some("rss-4k") => {
            bench_reading_rss(
                epub_path.expect("--bench-mode rss-4k requires an EPUB path"),
                3840,
                2160,
                2.0,
            );
            return;
        }
        Some(other) => {
            eprintln!("unknown --bench-mode: {other}");
            std::process::exit(2);
        }
        None => {}
    }

    let t_boot = Instant::now();
    let font_dir = discover_font_dir();
    let mut layout_engine = LayoutEngine::new(font_dir.as_deref());
    let mut renderer = PageRenderer::default();
    let init_ms = t_boot.elapsed().as_secs_f64() * 1000.0;

    println!(
        "=== Sepia v{} Core Pipeline Benchmark ===",
        env!("CARGO_PKG_VERSION")
    );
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

    let doc = ChapterDoc::from_plain_text("bench", "Benchmark", BENCH_SAMPLE_TEXT);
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

fn bench_cold_shelf() {
    let start = Instant::now();
    let dir = tempfile::tempdir().expect("temp shelf dir");
    let mut app = SepiaApp::empty(None);
    app.settings.motion = false;
    app.init_shelf_for_bench(dir.path().to_owned());
    let (wake_tx, _wakes) = unbounded();
    app.start_worker(Waker::new(move || {
        let _ = wake_tx.send(());
    }));
    app.flush_library_for_bench();
    let mut ctx = Context::new(Theme::light());
    let mut surface = Offscreen::with_fonts(1040.0, 760.0, 1.0, &crate::app::interface_fonts())
        .expect("offscreen shelf");
    ctx.frame(&mut surface, &mut app);
    app.poll_library();
    let frame = ctx.frame(&mut surface, &mut app);
    let elapsed_us = start.elapsed().as_micros();
    let rss_kib = read_vm_rss_kb().unwrap_or(0);
    let hwm_kib = read_vm_hwm_kb().unwrap_or(rss_kib);
    println!(
        "bench_shelf elapsed_us={elapsed_us} drawn={} rss_kib={rss_kib} peak_rss_kib={hwm_kib}",
        frame.drawn
    );
}

fn bench_open_first_screen(path: &Path) {
    let start = Instant::now();
    let dir = tempfile::tempdir().expect("temp reader dir");
    let mut app = SepiaApp::from_epub_path(path, None).expect("open epub");
    app.settings.motion = false;
    app.init_library_for_bench(dir.path().to_owned());
    let (wake_tx, wakes) = unbounded();
    app.start_worker(Waker::new(move || {
        let _ = wake_tx.send(());
    }));
    let mut ctx = Context::new(Theme::light());
    let mut surface = Offscreen::with_fonts(1040.0, 760.0, 1.0, &crate::app::interface_fonts())
        .expect("offscreen reader");
    ctx.frame(&mut surface, &mut app);
    wakes
        .recv_timeout(Duration::from_secs(10))
        .expect("worker wake");
    let page = app
        .worker_rx
        .as_ref()
        .unwrap()
        .recv_timeout(Duration::from_secs(10))
        .expect("first page");
    app.apply_result(page);
    let painted = ctx.frame(&mut surface, &mut app);
    assert!(painted.drawn && app.page_bitmap.is_some());
    let elapsed_us = start.elapsed().as_micros();
    let rss_kib = read_vm_rss_kb().unwrap_or(0);
    let hwm_kib = read_vm_hwm_kb().unwrap_or(rss_kib);
    println!("bench_open elapsed_us={elapsed_us} rss_kib={rss_kib} peak_rss_kib={hwm_kib}");
}

fn bench_reading_rss(path: &Path, phys_w: u32, phys_h: u32, scale: f32) {
    let dir = tempfile::tempdir().expect("temp rss dir");
    let mut app = SepiaApp::from_epub_path(path, None).expect("open epub");
    app.settings.motion = false;
    app.init_library_for_bench(dir.path().to_owned());
    let (wake_tx, wakes) = unbounded();
    app.start_worker(Waker::new(move || {
        let _ = wake_tx.send(());
    }));
    let mut ctx = Context::new(Theme::light());
    let mut surface = Offscreen::with_fonts(
        phys_w as f32 / scale,
        phys_h as f32 / scale,
        scale,
        &crate::app::interface_fonts(),
    )
    .expect("offscreen rss");

    let step = |app: &mut SepiaApp, ctx: &mut Context, surface: &mut Offscreen| -> bool {
        let before = app.session.latest_request.load(Ordering::Relaxed);
        ctx.frame(surface, app);
        if app.session.latest_request.load(Ordering::Relaxed) == before {
            return false;
        }
        let page = app
            .worker_rx
            .as_ref()
            .unwrap()
            .recv_timeout(Duration::from_secs(10))
            .expect("page");
        while wakes.try_recv().is_ok() {}
        app.apply_result(page);
        ctx.frame(surface, app);
        app.start_after_paint();
        true
    };
    assert!(step(&mut app, &mut ctx, &mut surface), "initial page");
    // Offscreen frames do not call App::update. Apply the initial restore
    // explicitly so that the first page turn cannot stay queued.
    app.flush_library_for_bench();
    app.poll_library();
    for _ in 0..8 {
        ctx.input.keys.push(Key::PageDown);
        if !step(&mut app, &mut ctx, &mut surface) {
            break;
        }
    }
    app.flush_library_for_bench();
    // Let P2 prefetch / background tasks settle before sampling resident RSS.
    std::thread::sleep(Duration::from_millis(150));
    let (glyph, page, image, layout, search) = app.last_cache_summary();
    let rss_kib = read_vm_rss_kb().unwrap_or(0);
    let hwm_kib = read_vm_hwm_kb().unwrap_or(rss_kib);
    println!(
        "bench_rss viewport={phys_w}x{phys_h} scale={scale} rss_kib={rss_kib} peak_rss_kib={hwm_kib} glyph_b={glyph} page_b={page} image_b={image} layout_b={layout} search_b={search}"
    );
}

fn bench_idle_cpu(path: &Path) {
    let dir = tempfile::tempdir().expect("temp idle dir");
    let mut app = SepiaApp::from_epub_path(path, None).expect("open epub");
    app.settings.motion = false;
    app.init_library_for_bench(dir.path().to_owned());
    let (wake_tx, wakes) = unbounded();
    app.start_worker(Waker::new(move || {
        let _ = wake_tx.send(());
    }));
    let mut ctx = Context::new(Theme::light());
    let mut surface = Offscreen::with_fonts(1040.0, 760.0, 1.0, &crate::app::interface_fonts())
        .expect("offscreen idle");
    ctx.frame(&mut surface, &mut app);
    let page = app
        .worker_rx
        .as_ref()
        .unwrap()
        .recv_timeout(Duration::from_secs(10))
        .expect("first page");
    app.apply_result(page);
    ctx.frame(&mut surface, &mut app);
    app.start_after_paint();
    // Allow initial prefetch, weight scan, and library verification to finish completely.
    app.flush_library_for_bench();
    std::thread::sleep(Duration::from_millis(300));
    app.poll_library();
    let settled = ctx.frame(&mut surface, &mut app);
    let idle_repaint = settled.repaint;
    while wakes.try_recv().is_ok() {}

    let cpu_before = read_proc_cpu_sec().unwrap_or(0.0);
    let wall_start = Instant::now();
    std::thread::sleep(Duration::from_secs(5));
    let wall_sec = wall_start.elapsed().as_secs_f64();
    let cpu_after = read_proc_cpu_sec().unwrap_or(cpu_before);
    let spurious_wakes = wakes.try_iter().count();
    let cpu_pct = ((cpu_after - cpu_before).max(0.0) / wall_sec) * 100.0;
    let rss_kib = read_vm_rss_kb().unwrap_or(0);
    println!(
        "bench_idle wall_s={wall_sec:.2} cpu_pct={cpu_pct:.4} idle_repaint={idle_repaint} spurious_wakes={spurious_wakes} rss_kib={rss_kib}"
    );
}

fn read_proc_cpu_sec() -> Option<f64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let rparen = stat.rfind(')')?;
    let fields: Vec<&str> = stat[rparen + 2..].split_whitespace().collect();
    // Field 14 = utime, Field 15 = stime (1-indexed; after comm + space, utime is index 11, stime is 12).
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    // Linux USER_HZ is 100 ticks/sec on x86_64.
    Some((utime + stime) as f64 / 100.0)
}

fn read_vm_hwm_kb() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            return rest.split_whitespace().next()?.parse().ok();
        }
    }
    None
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::epub;

    #[test]
    fn bench_reading_rss_stops_cleanly_on_single_page_book() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("short.epub");
        let opf = br#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
            <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Short</dc:title></metadata>
            <manifest><item id="c" href="ch.xhtml" media-type="application/xhtml+xml"/></manifest>
            <spine><itemref idref="c"/></spine>
        </package>"#;
        let chapter = br#"<html><body><h1>Short</h1><p>Single page.</p></body></html>"#;
        epub::write_archive(
            std::fs::File::create(&path).unwrap(),
            &[
                ("META-INF/container.xml", epub::CONTAINER.as_bytes()),
                ("OEBPS/content.opf", opf),
                ("OEBPS/ch.xhtml", chapter),
            ],
        )
        .unwrap();
        bench_reading_rss(&path, 1040, 760, 1.0);
    }
}
