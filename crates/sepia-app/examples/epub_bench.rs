#[path = "../src/epub_bench.rs"]
mod epub_bench;

use std::env;
use std::error::Error;
use std::path::PathBuf;
use std::time::Instant;

use epub_bench::{HEIGHT, SCALE, WIDTH};
use sepia_core::{BookSource, TocItem};
use sepia_epub::EpubBook;
use sepia_layout::{LayoutEngine, discover_font_dir};
use sepia_render::PageRenderer;

const WARMUP: usize = 3;
const RUNS: usize = 30;

fn main() -> Result<(), Box<dyn Error>> {
    let path = PathBuf::from(env::args_os().nth(1).ok_or("missing sample")?);
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    if engine.loaded_fonts().len() < 5
        || engine
            .loaded_fonts()
            .iter()
            .any(|f| f.registered_families.is_empty())
    {
        return Err("missing bundled fonts, check Git LFS".into());
    }

    let mut times = Vec::with_capacity(RUNS);
    for i in 0..WARMUP + RUNS {
        let start = Instant::now();
        let book = EpubBook::open(&path)?;
        let open_us = start.elapsed().as_micros() as u64;
        // Keep the font context warm, but never reuse page, glyph or image caches.
        let mut renderer = PageRenderer::default();
        let first = epub_bench::first_page(&book, &mut engine, &mut renderer)?;
        if i == 0 {
            println!(
                "{} viewport={WIDTH}x{HEIGHT} scale={SCALE} warmup={WARMUP} n={RUNS} spine={} toc={} chunks={} first_chunk_pages={} image_bytes={}",
                path.file_name().unwrap().to_string_lossy(),
                book.spine().len(),
                count_toc(book.toc()),
                first.chunks,
                first.pages,
                renderer.stats().image_bytes
            );
        }
        if i >= WARMUP {
            times.push([open_us, first.parse_us, first.layout_us, first.render_us]);
        }
    }
    for (index, stage) in ["open", "parse_ch0", "layout_chunk0", "render_page0"]
        .iter()
        .enumerate()
    {
        times.sort_unstable_by_key(|row| row[index]);
        let percentile = |p: usize| times[(RUNS * p).div_ceil(100) - 1][index];
        println!("{stage}_us p50={} p95={}", percentile(50), percentile(95));
    }
    if let Some(kib) = peak_rss_kib() {
        println!("peak_rss_kib={kib}");
    } else {
        println!("peak_rss_kib=unavailable");
    }
    Ok(())
}

fn count_toc(items: &[TocItem]) -> usize {
    items.iter().map(|item| 1 + count_toc(&item.children)).sum()
}

#[cfg(windows)]
fn peak_rss_kib() -> Option<u64> {
    let query = format!("(Get-Process -Id {}).PeakWorkingSet64", std::process::id());
    let output = std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &query])
        .output()
        .ok()?;
    let bytes: u64 = std::str::from_utf8(&output.stdout)
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(bytes / 1024)
}

#[cfg(not(windows))]
fn peak_rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let value = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))?;
    value.split_whitespace().next()?.parse().ok()
}
