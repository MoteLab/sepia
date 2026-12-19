use std::path::Path;
use std::time::Instant;

use sepia_core::{BookSource, ThemeKind, TypographyConfig};
use sepia_epub::EpubBook;
use sepia_layout::{LayoutEngine, LayoutParams, discover_font_dir};
use sepia_render::PageRenderer;

use crate::{app::load_samples, epub_bench};

pub(crate) fn run_benchmark(epub_path: Option<&Path>) {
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
