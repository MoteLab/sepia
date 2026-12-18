//! Compare chunk sizes on xtask's two text-only 2 MiB chapters.
mod support;

use std::env;
use std::error::Error;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use sepia_core::{
    BlockKind, BlockSpacing, BookId, BookSource, ChapterDoc, JsonProgressStore, ReadingAnchor,
    ThemeKind, build_virtual_chunks,
};
use sepia_epub::EpubBook;
use sepia_layout::{ChapterLayout, LayoutEngine, LayoutParams, PageLayout, discover_font_dir};
use sepia_render::PageRenderer;

const WARMUP: usize = 3;
const RUNS: usize = 30;
const SAMPLES: [&str; 2] = ["equal-2mib", "varied-2mib"];
const SIZES: [usize; 3] = [200, 64, 48];

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let Some(sample) = args.next() else {
        // Peak working set is cumulative. Give each case its own process.
        for name in SAMPLES {
            for kib in SIZES {
                let status = Command::new(env::current_exe()?)
                    .arg(name)
                    .arg(kib.to_string())
                    .status()?;
                if !status.success() {
                    return Err(format!("failed {name} {kib} KiB").into());
                }
            }
        }
        return Ok(());
    };
    let kib: usize = args.next().ok_or("missing chunk size")?.parse()?;
    if !SAMPLES.contains(&sample.as_str()) || !SIZES.contains(&kib) {
        return Err("expected equal-2mib or varied-2mib and 200, 64 or 48".into());
    }
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
    let path = target.join("samples").join(format!("{sample}.epub"));
    let book = EpubBook::open(&path)?;
    let mut doc = book.load_chapter(0)?;
    assert_eq!(doc.total_text_bytes(), 2 * 1024 * 1024);
    doc.virtual_chunks = build_virtual_chunks(&doc.blocks, kib * 1024);
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    if engine.loaded_fonts().len() < 5
        || engine
            .loaded_fonts()
            .iter()
            .any(|f| f.registered_families.is_empty())
    {
        return Err("missing bundled fonts, check Git LFS".into());
    }
    let params = LayoutParams {
        viewport_width_px: 1200,
        viewport_height_px: 900,
        scale_factor: 1.5,
        typography: Default::default(),
    };
    println!(
        "{sample} kib={kib} chunks={} warmup={WARMUP} n={RUNS}",
        doc.virtual_chunks.len()
    );
    measure(&book, &doc, &params, &mut engine);
    if let Some(kib) = support::peak_rss_kib() {
        println!("peak_rss_kib={kib}");
    }
    // The whole-chapter reference and verification buffers must not affect peak RSS.
    verify(&path, &doc, kib, &params, &mut engine)?;
    Ok(())
}

fn measure(book: &EpubBook, doc: &ChapterDoc, params: &LayoutParams, engine: &mut LayoutEngine) {
    let mut renderer = PageRenderer::default();
    renderer.set_book(BookId(1), book);
    let mut first = Vec::new();
    let mut cross = Vec::new();
    for i in 0..WARMUP + RUNS {
        let mut current = engine.layout_chunk_with_images(doc, 0, params, &mut |_| None);
        if i >= WARMUP {
            first.push(current.layout_elapsed_us);
        }
        // Retain the previous layout while building its successor as the worker does.
        let generation = i as u64 * 2 + 1;
        let palette = ThemeKind::Sepia.palette();
        let last = current.pages.last().unwrap();
        renderer.retain_generation(generation, 1);
        let previous = renderer.render_page(&current, last.page_index, palette, generation, 1);
        let start = Instant::now();
        current = engine.layout_chunk_with_images(doc, 1, params, &mut |_| None);
        let anchor = current.pages[0].first_anchor_in_doc(doc);
        renderer.retain_generation(generation + 1, 1);
        let next = renderer.render_page(&current, 0, palette, generation + 1, 1);
        let elapsed = start.elapsed().as_micros() as u64;
        assert!(!next.from_cache);
        assert_eq!(
            doc.chunk_for_position(anchor.block_index, anchor.byte_offset),
            1
        );
        drop(previous);
        if i >= WARMUP {
            cross.push(elapsed);
        }
    }
    for (label, mut times) in [("first_layout", first), ("turn_0_to_1", cross)] {
        times.sort_unstable();
        let p = |q: usize| times[(times.len() * q).div_ceil(100) - 1];
        println!("{label}_us p50={} p95={}", p(50), p(95));
    }
}

type LineRange = (u32, u32, u32);

fn ranges(page: &PageLayout) -> Vec<LineRange> {
    page.lines
        .iter()
        .map(|line| (line.block_index, line.byte_start, line.byte_end))
        .collect()
}

// These two fixtures only contain regular paragraphs. Carry the unfinished page
// between chunks, accounting for paragraph spacing even at a chunk boundary.
#[derive(Default)]
struct Continued {
    pages: Vec<PageLayout>,
    height: f32,
}

impl Continued {
    fn append(&mut self, layout: ChapterLayout, params: &LayoutParams) {
        let gap = (params.typography.paragraph_spacing * params.scale_factor).round();
        for page in layout.pages {
            assert!(page.images.is_empty() && page.decorations.is_empty());
            for mut line in page.lines {
                if let Some(previous) = self.pages.last().and_then(|page| page.lines.last())
                    && previous.block_index != line.block_index
                {
                    self.height += gap;
                }
                if self.pages.is_empty()
                    || self.height + line.line_height_px > params.content_height_px()
                {
                    self.pages.push(PageLayout {
                        page_index: self.pages.len(),
                        lines: Vec::new(),
                        images: Vec::new(),
                        decorations: Vec::new(),
                    });
                    self.height = 0.0;
                }
                let top = params.margin_y_px() + self.height;
                line.baseline_px += top - line.top_px;
                line.top_px = top;
                self.height += line.line_height_px;
                self.pages.last_mut().unwrap().lines.push(line);
            }
        }
    }

    fn check(&self, reference: &ChapterLayout) {
        assert_eq!(self.pages.len(), reference.pages.len());
        for (page, expected) in self.pages.iter().zip(&reference.pages) {
            assert_eq!(page.page_index, expected.page_index);
            assert_eq!(ranges(page), ranges(expected));
            for (line, expected) in page.lines.iter().zip(&expected.lines) {
                assert_eq!(line.top_px, expected.top_px);
                assert!((line.baseline_px - expected.baseline_px).abs() < 0.001);
            }
        }
    }
}

fn verify(
    path: &Path,
    doc: &ChapterDoc,
    kib: usize,
    params: &LayoutParams,
    engine: &mut LayoutEngine,
) -> Result<(), Box<dyn Error>> {
    let mut pages = Vec::new();
    let mut ends = Vec::new();
    let mut continued = Continued::default();
    let mut anchors = Vec::new();
    for index in 0..doc.virtual_chunks.len() {
        let chunk = engine.layout_chunk_with_images(doc, index, params, &mut |_| None);
        for page in &chunk.pages {
            let anchor = page.first_anchor_in_doc(doc);
            assert_eq!(
                doc.chunk_for_position(anchor.block_index, anchor.byte_offset),
                index
            );
            assert_eq!(chunk.page_for_anchor(&anchor), page.page_index);
            pages.push(ranges(page));
        }
        ends.push(chunk.pages.last().unwrap().lines.len());
        anchors.push(chunk.pages.last().unwrap().first_anchor_in_doc(doc));
        continued.append(chunk, params);
    }
    println!("pages={} last_lines={ends:?}", pages.len());

    check_text(doc, &pages);

    continued.check(&engine.layout_chapter(doc, params));
    println!("continued_pages={}", continued.pages.len());
    drop(continued);

    let run = tempfile::tempdir()?;
    let progress = JsonProgressStore::new(run.path().join("progress.json"));
    progress.save_anchor("sample", "", anchors[0].clone())?;
    let mut reopened = EpubBook::open(path)?.load_chapter(0)?;
    reopened.virtual_chunks = build_virtual_chunks(&reopened.blocks, kib * 1024);
    assert_eq!(progress.get("sample")?.unwrap().anchor, anchors[0]);
    let mut zoomed_pages = Vec::new();
    let mut zoomed = params.clone();
    zoomed.scale_factor = 1.75;
    for (index, anchor) in anchors.iter().enumerate().rev() {
        let pos = reopened.resolve_anchor(anchor);
        assert_eq!(pos, (anchor.block_index, anchor.byte_offset));
        assert_eq!(reopened.chunk_for_position(pos.0, pos.1), index);
        let chunk = engine.layout_chunk_with_images(&reopened, index, params, &mut |_| None);
        assert_eq!(chunk.page_for_anchor(anchor), chunk.page_count() - 1);
        for page in chunk.pages.iter().rev() {
            assert_eq!(pages.pop().unwrap(), ranges(page));
        }
        let larger = engine.layout_chunk_with_images(&reopened, index, &zoomed, &mut |_| None);
        assert_contains(&larger, anchor);
        zoomed_pages.extend(larger.pages.iter().rev().map(ranges));
    }
    assert!(pages.is_empty());
    zoomed_pages.reverse();
    check_text(&reopened, &zoomed_pages);
    prelayout(doc, params, engine);
    Ok(())
}

fn check_text(doc: &ChapterDoc, pages: &[Vec<LineRange>]) {
    // Check every UTF-8 byte against the parsed chapter, independent of pagination.
    let mut lines = pages.iter().flatten().peekable();
    for (index, block) in doc.blocks.iter().enumerate() {
        assert_eq!(index, block.block_index as usize);
        assert_eq!(block.kind, BlockKind::Paragraph);
        assert_eq!(block.style.margin_bottom, BlockSpacing::Normal);
        let mut cursor = 0;
        while let Some(&&(b, start, end)) = lines.peek() {
            if b != block.block_index {
                break;
            }
            assert_eq!(cursor, start);
            assert!(end > start && block.text.is_char_boundary(end as usize));
            cursor = end;
            lines.next();
        }
        assert_eq!(cursor as usize, block.text.len());
    }
    assert!(lines.next().is_none());
}

fn assert_contains(layout: &ChapterLayout, anchor: &ReadingAnchor) {
    let page = &layout.pages[layout.page_for_anchor(anchor)];
    assert!(page.lines.iter().any(|line| {
        line.block_index == anchor.block_index
            && (line.byte_start..line.byte_end).contains(&anchor.byte_offset)
    }));
}

fn prelayout(doc: &ChapterDoc, params: &LayoutParams, engine: &mut LayoutEngine) {
    let range = doc.virtual_chunks[1].block_slice.clone();
    let mut next = ChapterDoc::new(&doc.spine_href, "", doc.blocks[range].to_vec());
    next.virtual_chunks = build_virtual_chunks(&next.blocks, 16 * 1024);
    assert!(next.virtual_chunks.len() > 1);
    let expected = engine.layout_chunk_with_images(doc, 1, params, &mut |_| None);
    for cancel in [true, false] {
        let mut prepared = Continued::default();
        // A rendezvous bounds speculative work. Dropping the receiver cancels the next
        // send and discards unpublished pages without waiting for the rest of the chunk.
        std::thread::scope(|scope| {
            let (tx, rx) = std::sync::mpsc::sync_channel(0);
            let next = &next;
            let worker = scope.spawn(move || {
                let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
                for index in 0..next.virtual_chunks.len() {
                    let part = engine.layout_chunk_with_images(next, index, params, &mut |_| None);
                    if tx.send(part).is_err() {
                        return false;
                    }
                }
                true
            });
            for part in rx {
                if cancel {
                    break;
                }
                prepared.append(part, params);
            }
            assert_eq!(worker.join().unwrap(), !cancel);
        });
        if cancel {
            assert!(prepared.pages.is_empty());
        } else {
            prepared.check(&expected);
        }
    }
    println!("reverse=ok zoom=ok reopen=ok prelayout=ok cancellation=ok");
}
