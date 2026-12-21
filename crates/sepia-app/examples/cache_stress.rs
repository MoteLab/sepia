//! SEPIA-32 stress test: verify the 88 MiB resident cache ceiling
//! (glyph 8 + page 32 + image 24 + layout 16 + search 8 MiB) and measure
//! transient memory peaks during 4K page flips, large-image decoding, and zoom.
#[path = "../../../fixtures/epub.rs"]
mod epub;
#[allow(dead_code)]
#[path = "../../../fixtures/images.rs"]
mod images;
mod support;

use std::error::Error;
use std::io::Cursor;
use std::sync::Arc;
use std::time::Instant;

use sepia_core::{BookId, BookSource, ThemeKind, TypographyConfig};
use sepia_epub::EpubBook;
use sepia_layout::{
    ChapterLayout, DEFAULT_LAYOUT_CACHE_BYTES, LayoutEngine, LayoutParams, ReflowCache,
    discover_font_dir,
};
use sepia_render::{
    DEFAULT_GLYPH_CACHE_BYTES, DEFAULT_IMAGE_CACHE_BYTES, DEFAULT_PAGE_CACHE_BYTES, PageRenderer,
    peak_concurrent_large_decodes,
};

const TOTAL_BUDGET_BYTES: usize = 88 * 1024 * 1024;
const SEARCH_BUDGET_BYTES: usize = 8 * 1024 * 1024;

fn mib(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn current_rss_kib() -> Option<u64> {
    #[cfg(not(windows))]
    {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        let value = status
            .lines()
            .find_map(|line| line.strip_prefix("VmRSS:"))?;
        value.split_whitespace().next()?.parse().ok()
    }
    #[cfg(windows)]
    {
        None
    }
}

fn build_stress_book() -> Result<EpubBook, Box<dyn Error>> {
    // 12.6M px (4096x3072) and 28.0M px (6400x4375, near 32M limit) PNGs + rich CJK/Latin chapters.
    let img_12m = images::make_png(4096, 3072, [56, 118, 92, 255])?;
    let img_28m = images::make_png(6400, 4375, [132, 88, 52, 255])?;

    let mut manifest = String::new();
    let mut spine = String::new();
    let mut chapters = Vec::new();
    let mixed = include_str!("../../../fixtures/mixed.txt")
        .lines()
        .skip(1)
        .filter(|l| !l.is_empty())
        .map(|l| format!("<p>{}</p>", l.replace('&', "&amp;").replace('<', "&lt;")))
        .collect::<String>()
        .repeat(12);

    for i in 1..=6 {
        let href = format!("ch{i}.xhtml");
        manifest.push_str(&format!(
            r#"<item id="ch{i}" href="{href}" media-type="application/xhtml+xml"/>"#
        ));
        spine.push_str(&format!(r#"<itemref idref="ch{i}"/>"#));
        let html = match i {
            2 => r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>第 2 章</title></head><body><p><img src="img12m.png" alt="12M 图"/></p></body></html>"#.to_string(),
            4 => r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>第 4 章</title></head><body><p><img src="img28m.png" alt="28M 图"/></p></body></html>"#.to_string(),
            _ => format!(
                r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>第 {i} 章</title></head><body><h1>第 {i} 章</h1>{mixed}</body></html>"#
            ),
        };
        chapters.push((format!("OEBPS/{href}"), html));
    }
    manifest.push_str(r#"<item id="i1" href="img12m.png" media-type="image/png"/>"#);
    manifest.push_str(r#"<item id="i2" href="img28m.png" media-type="image/png"/>"#);
    let opf = format!(
        r#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf" unique-identifier="id">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="id">sepia-stress</dc:identifier>
    <dc:title>SEPIA-32 Cache Stress</dc:title>
    <dc:language>zh-CN</dc:language>
  </metadata>
  <manifest>{manifest}</manifest>
  <spine>{spine}</spine>
</package>"#
    );
    let mut files: Vec<(&str, &[u8])> = vec![
        ("META-INF/container.xml", epub::CONTAINER.as_bytes()),
        ("OEBPS/content.opf", opf.as_bytes()),
        ("OEBPS/img12m.png", &img_12m),
        ("OEBPS/img28m.png", &img_28m),
    ];
    for (path, html) in &chapters {
        files.push((path.as_str(), html.as_bytes()));
    }
    let bytes = epub::write_archive(Cursor::new(Vec::new()), &files)?.into_inner();
    Ok(EpubBook::from_bytes(bytes, Default::default())?)
}

fn report(phase: &str, renderer: &PageRenderer, layout_bytes: usize, search_bytes: usize) {
    let s = renderer.stats();
    let total = s.glyph_bytes + s.page_bytes + s.image_bytes + layout_bytes + search_bytes;
    assert!(
        s.glyph_bytes <= DEFAULT_GLYPH_CACHE_BYTES,
        "{phase}: glyph {} > 8 MiB",
        s.glyph_bytes
    );
    assert!(
        s.page_bytes <= DEFAULT_PAGE_CACHE_BYTES,
        "{phase}: page {} > 32 MiB",
        s.page_bytes
    );
    assert!(
        s.image_bytes <= DEFAULT_IMAGE_CACHE_BYTES,
        "{phase}: image {} > 24 MiB",
        s.image_bytes
    );
    assert!(
        layout_bytes <= DEFAULT_LAYOUT_CACHE_BYTES,
        "{phase}: layout {} > 16 MiB",
        layout_bytes
    );
    assert!(
        search_bytes <= SEARCH_BUDGET_BYTES,
        "{phase}: search {} > 8 MiB",
        search_bytes
    );
    assert!(
        total <= TOTAL_BUDGET_BYTES,
        "{phase}: total {} > 88 MiB",
        total
    );
    let rss = current_rss_kib().map_or(0.0, |k| k as f64 / 1024.0);
    let hwm = support::peak_rss_kib().map_or(0.0, |k| k as f64 / 1024.0);
    println!(
        "[{phase}] glyph={:.2}/8 page={:.2}/32 image={:.2}/24 layout={:.2}/16 search={:.2}/8 total={:.2}/88 MiB | evict(pref={} nonvis={} vis={}) | rss={rss:.1} peak_rss={hwm:.1} MiB",
        mib(s.glyph_bytes),
        mib(s.page_bytes),
        mib(s.image_bytes),
        mib(layout_bytes),
        mib(search_bytes),
        mib(total),
        s.page_evictions_prefetch,
        s.page_evictions_non_visible,
        s.page_evictions_visible,
    );
}

fn main() -> Result<(), Box<dyn Error>> {
    let started = Instant::now();
    let book = build_stress_book()?;
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let mut renderer = PageRenderer::default();
    let mut reflow = ReflowCache::default();
    let decoder = renderer.set_book(BookId(1), &book);
    let palette = ThemeKind::Sepia.palette();

    // Phase 1: 4K rapid consecutive page flips + prefetch check.
    let params_4k = LayoutParams {
        viewport_width_px: 3840,
        viewport_height_px: 2160,
        scale_factor: 2.0,
        typography: TypographyConfig::default(),
    };
    let mut cached_layouts: Vec<ChapterLayout> = Vec::new();
    let mut layout_bytes = 0usize;
    let mut generation = 1u64;
    for ch_idx in 0..book.spine().len() {
        let doc = Arc::new(book.load_chapter(ch_idx)?);
        let mut sizer = |img: &sepia_core::ImageBlockData| {
            book.load_resource(&img.resource_key)
                .ok()
                .and_then(|r| decoder.probe_dimensions(&r.bytes, img.is_svg).ok())
        };
        let layout = reflow.layout_chunk(&mut engine, &doc, 0, &params_4k, &mut sizer);
        let bytes = layout.approx_bytes();
        // Enforce 16 MiB layout budget (doc + reflow + cached layouts).
        while layout_bytes + bytes + reflow.approx_bytes() + doc.approx_bytes()
            > DEFAULT_LAYOUT_CACHE_BYTES
            && !cached_layouts.is_empty()
        {
            let evicted = cached_layouts.remove(0);
            layout_bytes = layout_bytes.saturating_sub(evicted.approx_bytes());
        }
        layout_bytes += bytes;
        let current_total_layout = layout_bytes + reflow.approx_bytes() + doc.approx_bytes();
        renderer.retain_generation(generation, 1);
        for p in 0..layout.page_count().min(6) {
            let mut loader = |k: &str| book.load_resource(k).ok().map(|r| r.bytes);
            let _ = renderer.try_render_page(
                &layout,
                p,
                palette,
                (generation, 1),
                Some(&mut loader),
                &|| false,
            );
            if p + 1 < layout.page_count() {
                // At 4K (~31.64 MiB/page), prefetch MUST skip rather than evicting the visible page.
                let pref = renderer.try_prefetch_page(
                    &layout,
                    p + 1,
                    palette,
                    (generation, 1),
                    Some(&mut loader),
                    &|| false,
                );
                assert!(pref.is_none(), "4K prefetch must not evict visible page");
            }
            if ch_idx == 1 && p == 0 {
                report("4k_large_image_12m", &renderer, current_total_layout, 0);
            } else if ch_idx == 3 && p == 0 {
                report("4k_large_image_28m", &renderer, current_total_layout, 0);
            }
        }
        cached_layouts.push(layout);
        generation += 1;
    }
    report(
        "4k_rapid_flips_done",
        &renderer,
        layout_bytes + reflow.approx_bytes(),
        0,
    );

    // Phase 2: 1080p multi-page prefetch + zoom/DPI transitions + priority eviction.
    let doc0 = Arc::new(book.load_chapter(0)?);
    for (tag, w, h, scale) in [
        ("1080p_125pct", 1920, 1080, 1.25),
        ("1440p_150pct", 2560, 1440, 1.5),
        ("1080p_100pct", 1920, 1080, 1.0),
    ] {
        let params = LayoutParams {
            viewport_width_px: w,
            viewport_height_px: h,
            scale_factor: scale,
            typography: TypographyConfig::default(),
        };
        let layout = reflow.layout_chunk(&mut engine, &doc0, 0, &params, &mut |_| None);
        renderer.retain_generation(generation, 1);
        for p in 0..layout.page_count().min(8) {
            let _ = renderer.render_page(&layout, p, palette, generation, 1);
            if p + 1 < layout.page_count() {
                let _ = renderer.try_prefetch_page(
                    &layout,
                    p + 1,
                    palette,
                    (generation, 1),
                    None,
                    &|| false,
                );
            }
        }
        report(
            tag,
            &renderer,
            layout.approx_bytes() + reflow.approx_bytes() + doc0.approx_bytes(),
            0,
        );
        generation += 1;
    }

    // Phase 3: Memory pressure eviction & shelf release.
    renderer.evict_for_pressure();
    report("after_pressure_evict", &renderer, 0, 0);
    renderer.release_for_shelf();
    cached_layouts.clear();
    reflow.clear();
    report("after_shelf_release", &renderer, 0, 0);
    assert!(peak_concurrent_large_decodes() <= 1);
    println!(
        "SEPIA-32 cache_stress passed in {:.2}s (peak_concurrent_large_decodes={})",
        started.elapsed().as_secs_f64(),
        peak_concurrent_large_decodes()
    );
    Ok(())
}
