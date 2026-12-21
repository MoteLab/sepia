//! SEPIA-36 evaluation harness: compare Grayscale vs LCD RGB vs LCD BGR
//! across light/dark themes and 100%/125%/150%/200% DPI at 1:1 physical pixels.
use std::error::Error;
use std::fs::{self, File};
use std::path::Path;
use std::time::Instant;

use sepia_core::{ChapterDoc, SubpixelMode, ThemeKind, TypographyConfig};
use sepia_layout::{LayoutEngine, LayoutParams, discover_font_dir};
use sepia_render::PageRenderer;

const SAMPLE_TEXT: &str = "\
Sepia 排版清晰度评估 · Subpixel AA Evaluation

秋夜读书，窗外微风拂过梧桐树梢。中文横排与 Latin typography 混排测试：
The quick brown fox jumps over the lazy dog. 0123456789
小字号细节与细笔画：赢、饕、鬱、曦、繁；illumination, minimum, rhythm.
代码片段：fn render_page(dpi: f32) -> Result<Bitmap, Error> { Ok(buf) }";

const THEMES: [ThemeKind; 4] = [
    ThemeKind::Day,
    ThemeKind::Sepia,
    ThemeKind::Sage,
    ThemeKind::Night,
];
const DPIS: [(f32, &str); 4] = [(1.0, "100%"), (1.25, "125%"), (1.5, "150%"), (2.0, "200%")];
const MODES: [(SubpixelMode, &str); 3] = [
    (SubpixelMode::Grayscale, "gray"),
    (SubpixelMode::LcdRgb, "rgb"),
    (SubpixelMode::LcdBgr, "bgr"),
];

fn save_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), Box<dyn Error>> {
    let file = File::create(path)?;
    let mut encoder = png::Encoder::new(file, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(rgba)?;
    Ok(())
}

/// Nearest-neighbor 4x magnification crop to inspect subpixel fringes directly.
fn zoom_4x(
    rgba: &[u8],
    w: u32,
    h: u32,
    crop_x: u32,
    crop_y: u32,
    cw: u32,
    ch: u32,
) -> (u32, u32, Vec<u8>) {
    let cw = cw.min(w.saturating_sub(crop_x)).max(1);
    let ch = ch.min(h.saturating_sub(crop_y)).max(1);
    let out_w = cw * 4;
    let out_h = ch * 4;
    let mut out = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
    for y in 0..ch {
        for x in 0..cw {
            let s = (((crop_y + y) * w + (crop_x + x)) as usize) * 4;
            let px = &rgba[s..s + 4];
            for dy in 0..4 {
                for dx in 0..4 {
                    let d = ((((y * 4 + dy) * out_w) + (x * 4 + dx)) as usize) * 4;
                    out[d..d + 4].copy_from_slice(px);
                }
            }
        }
    }
    (out_w, out_h, out)
}

/// Measure chromatic fringe energy and ink coverage on rendered text pixels.
fn analyze_pixels(rgba: &[u8], bg: [u8; 4], fg: [u8; 4]) -> (usize, f64, f64) {
    let bg_chroma =
        (i32::from(bg[0]) - i32::from(bg[1])).abs() + (i32::from(bg[1]) - i32::from(bg[2])).abs();
    let fg_chroma =
        (i32::from(fg[0]) - i32::from(fg[1])).abs() + (i32::from(fg[1]) - i32::from(fg[2])).abs();
    let baseline_chroma = bg_chroma.max(fg_chroma) as f64;
    let mut active = 0usize;
    let mut excess_chroma_sum = 0.0f64;
    let mut ink_strength_sum = 0.0f64;
    let bg_luma = 0.2126 * f64::from(bg[0]) + 0.7152 * f64::from(bg[1]) + 0.0722 * f64::from(bg[2]);
    let fg_luma = 0.2126 * f64::from(fg[0]) + 0.7152 * f64::from(fg[1]) + 0.0722 * f64::from(fg[2]);
    let luma_span = (bg_luma - fg_luma).abs().max(1.0);

    for px in rgba.as_chunks::<4>().0 {
        if *px == bg {
            continue;
        }
        active += 1;
        let chroma = ((i32::from(px[0]) - i32::from(px[1])).abs()
            + (i32::from(px[1]) - i32::from(px[2])).abs()) as f64;
        excess_chroma_sum += (chroma - baseline_chroma).max(0.0);
        let luma =
            0.2126 * f64::from(px[0]) + 0.7152 * f64::from(px[1]) + 0.0722 * f64::from(px[2]);
        ink_strength_sum += ((luma - bg_luma).abs() / luma_span).clamp(0.0, 1.0);
    }
    let avg_fringe = if active > 0 {
        excess_chroma_sum / active as f64
    } else {
        0.0
    };
    let avg_ink = if active > 0 {
        ink_strength_sum / active as f64
    } else {
        0.0
    };
    (active, avg_fringe, avg_ink)
}

fn main() -> Result<(), Box<dyn Error>> {
    let out_dir = Path::new("target/lcd-eval");
    fs::create_dir_all(out_dir)?;

    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let doc = ChapterDoc::from_plain_text("lcd-eval", "LCD Eval", SAMPLE_TEXT);
    let typography = TypographyConfig {
        font_size: 18.0,
        margin_x: 32.0,
        margin_y: 24.0,
        ..Default::default()
    };

    println!(
        "dpi   | theme | mode | glyph_kib | cold_us | warm_us | active_px | avg_fringe | avg_ink"
    );
    println!(
        "------|-------|------|-----------|---------|---------|-----------|------------|--------"
    );

    for (scale, dpi_label) in DPIS {
        let w = (720.0 * scale).round() as u32;
        let h = (320.0 * scale).round() as u32;
        let params = LayoutParams {
            viewport_width_px: w,
            viewport_height_px: h,
            scale_factor: scale,
            typography: typography.clone(),
        };
        let chapter = engine.layout_chapter(&doc, &params);

        for theme in THEMES {
            let palette = theme.palette();
            for (mode, mode_label) in MODES {
                let mut renderer = PageRenderer::default();
                renderer.set_subpixel_mode(mode);

                // Cold render (includes Swash glyph rasterization into cache).
                let t0 = Instant::now();
                let cold = renderer.render_page(&chapter, 0, palette, 1, 1);
                let cold_us = t0.elapsed().as_micros() as u64;
                let glyph_kib = renderer.stats().glyph_bytes as f64 / 1024.0;

                // Warm glyph cache render (new paint_generation forces page re-blit without re-rasterizing glyphs).
                let mut warm_times = Vec::with_capacity(15);
                for run in 2..=16u64 {
                    let tw = Instant::now();
                    let _ = renderer.render_page(&chapter, 0, palette, 1, run);
                    warm_times.push(tw.elapsed().as_micros() as u64);
                }
                warm_times.sort_unstable();
                let warm_p50 = warm_times[warm_times.len() / 2];

                let (active, avg_fringe, avg_ink) =
                    analyze_pixels(&cold.rgba, palette.bg, palette.fg);
                println!(
                    "{dpi_label:<5} | {theme:<5?} | {mode_label:<4} | {glyph_kib:>9.1} | {cold_us:>7} | {warm_p50:>7} | {active:>9} | {avg_fringe:>10.2} | {avg_ink:>7.3}"
                );

                // Save 1:1 and 4x crops for Day & Night at 100% and 150% DPI.
                if matches!(theme, ThemeKind::Day | ThemeKind::Night)
                    && (dpi_label == "100%" || dpi_label == "150%")
                {
                    let stem = format!(
                        "{}_{:?}_{}",
                        dpi_label.trim_end_matches('%'),
                        theme,
                        mode_label
                    );
                    save_png(
                        &out_dir.join(format!("{stem}_1x.png")),
                        cold.width,
                        cold.height,
                        &cold.rgba,
                    )?;
                    let (zw, zh, zoomed) = zoom_4x(
                        &cold.rgba,
                        cold.width,
                        cold.height,
                        (28.0 * scale) as u32,
                        (20.0 * scale) as u32,
                        (260.0 * scale) as u32,
                        (120.0 * scale) as u32,
                    );
                    save_png(&out_dir.join(format!("{stem}_4x.png")), zw, zh, &zoomed)?;
                }
            }
        }
    }
    println!("\nSaved comparison PNGs to {}", out_dir.display());
    Ok(())
}
