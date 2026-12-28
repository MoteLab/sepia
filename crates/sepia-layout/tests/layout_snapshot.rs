use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;

use sepia_core::{
    BlockKind, BlockStyle, ChapterDoc, ImageBlockData, InlineSpan, TextBlock,
    snap_to_grapheme_boundary,
};
use sepia_layout::{ChapterLayout, LayoutEngine, LayoutParams};

fn engine() -> LayoutEngine {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
    let mut engine = LayoutEngine::new(Some(&dir));
    for name in ["LXGW WenKai GB Screen", "Literata", "JetBrains Mono"] {
        assert!(engine.has_family(name), "missing {name}");
    }
    engine
}

fn params() -> LayoutParams {
    LayoutParams {
        viewport_width_px: 1200,
        viewport_height_px: 900,
        scale_factor: 1.5,
        typography: Default::default(),
    }
}

const PHRASE: &str = "中英混排 Cafe\u{301} 👩‍💻 末尾。";

fn illustrated_paragraph() -> ChapterDoc {
    let mut paragraph = TextBlock::plain(
        0,
        BlockKind::Paragraph,
        PHRASE.repeat(6400),
        BlockStyle::default(),
    );
    for index in [1, 6300] {
        paragraph.spans.push(InlineSpan::InlineImage {
            resource_key: "icon.png".into(),
            alt: "图标".into(),
            byte_offset: (index * PHRASE.len()) as u32,
        });
    }
    let figure = TextBlock::plain(
        1,
        BlockKind::Image(ImageBlockData {
            resource_key: "figure.png".into(),
            alt: "illustration".into(),
            caption: Some("图一".into()),
            is_svg: false,
            inline_svg: None,
        }),
        "图一".into(),
        BlockStyle::default(),
    );
    ChapterDoc::new("illustrated", "illustrated", vec![paragraph, figure])
}

fn layout(engine: &mut LayoutEngine, doc: &ChapterDoc) -> Vec<ChapterLayout> {
    let mut size = |image: &ImageBlockData| match image.resource_key.as_str() {
        "icon.png" => Some((24, 24)),
        _ => Some((800, 400)),
    };
    (0..doc.virtual_chunks.len())
        .map(|chunk| engine.layout_chunk_with_images(doc, chunk, &params(), &mut size))
        .collect()
}

#[test]
fn inline_images_preserve_graphemes_and_anchors_across_chunks() {
    let doc = illustrated_paragraph();
    let chunks = layout(&mut engine(), &doc);
    assert!(chunks.len() > 1);
    let mut offset = 0;
    let mut images = Vec::new();
    for (index, chunk) in chunks.iter().enumerate() {
        for page in &chunk.pages {
            let anchor = page.first_anchor_in_doc(&doc);
            assert_eq!(
                doc.chunk_for_position(anchor.block_index, anchor.byte_offset),
                index
            );
            assert_eq!(chunk.page_for_anchor(&anchor), page.page_index);
            for line in page.lines.iter().filter(|line| line.block_index == 0) {
                assert_eq!(line.byte_start, offset);
                assert!(line.byte_end > offset);
                offset = line.byte_end;
                let boundary = offset as usize % PHRASE.len();
                assert_eq!(snap_to_grapheme_boundary(PHRASE, boundary), boundary);
            }
            images.extend(
                page.images
                    .iter()
                    .map(|img| (img.block_index, img.byte_offset)),
            );
        }
    }
    let phrase_len = PHRASE.len() as u32;
    assert_eq!(offset, phrase_len * 6400);
    assert_eq!(images, [(0, phrase_len), (0, phrase_len * 6300), (1, 0)]);
}

// The hash excludes timing, font allocation IDs and other process-specific state.
fn snapshot(doc: &ChapterDoc, chunks: &[ChapterLayout]) -> u64 {
    let mut state = DefaultHasher::new();
    for chunk in chunks {
        chunk.page_count().hash(&mut state);
        for page in &chunk.pages {
            let anchor = page.first_anchor_in_doc(doc);
            (anchor.block_index, anchor.byte_offset, anchor.context).hash(&mut state);
            for line in &page.lines {
                (line.block_index, line.byte_start, line.byte_end).hash(&mut state);
                [
                    line.top_px,
                    line.baseline_px,
                    line.line_height_px,
                    line.x_offset_px,
                ]
                .map(f32::to_bits)
                .hash(&mut state);
                for run in line.positioned_runs().iter() {
                    for glyph in &run.glyphs {
                        (glyph.id, glyph.x.to_bits(), glyph.y_offset.to_bits()).hash(&mut state);
                    }
                }
            }
            for image in &page.images {
                (image.block_index, image.byte_offset, &image.resource_key).hash(&mut state);
                [image.x, image.y, image.width, image.height]
                    .map(f32::to_bits)
                    .hash(&mut state);
            }
        }
    }
    state.finish()
}

#[test]
#[ignore = "manual release comparison on the same host and toolchain"]
fn layout_snapshot() {
    let mut engine = engine();
    for name in [
        "chinese.txt",
        "english.txt",
        "mixed.txt",
        "long-paragraph.txt",
        "illustrated",
    ] {
        let doc = if name == "illustrated" {
            illustrated_paragraph()
        } else {
            ChapterDoc::from_plain_text(name, name, sepia_core::test_fixtures::by_name(name))
        };
        for _ in 0..3 {
            layout(&mut engine, &doc);
        }
        let mut times = Vec::new();
        for _ in 0..30 {
            let chunks = layout(&mut engine, &doc);
            times.push(
                chunks
                    .iter()
                    .map(|chunk| chunk.layout_elapsed_us)
                    .sum::<u64>(),
            );
        }
        times.sort_unstable();
        let chunks = layout(&mut engine, &doc);
        let lines: usize = chunks.iter().map(|chunk| chunk.total_lines).sum();
        let pages: usize = chunks.iter().map(ChapterLayout::page_count).sum();
        eprintln!(
            "{name}: {pages} pages, {lines} lines, {:016x}, P50/P95 {}/{} us",
            snapshot(&doc, &chunks),
            times[14],
            times[28]
        );
    }
}

#[test]
fn cached_reflow_matches_fresh_layout_across_viewports_and_books() {
    use sepia_layout::ReflowCache;
    use std::sync::Arc;

    let mut engine = engine();
    let mut cache = ReflowCache::default();
    let mut params = params();
    let mut doc = illustrated_paragraph();
    // A small chunk exercises both inline images and reusable text without
    // repeatedly shaping a full 200 KiB sample in a debug build.
    doc.virtual_chunks = sepia_core::build_virtual_chunks(&doc.blocks, 12 * 1024);
    let doc = Arc::new(doc);
    let other = Arc::new(ChapterDoc::from_plain_text(
        "illustrated",
        "illustrated",
        "另一本书",
    ));
    let mut compare = |doc: &Arc<ChapterDoc>, idx, params: &LayoutParams| {
        let mut size = |_: &ImageBlockData| Some((600, 400));
        let cached = cache.layout_chunk(&mut engine, doc, idx, params, &mut size);
        let fresh = engine.layout_chunk_with_images(doc, idx, params, &mut size);
        assert_eq!(snapshot(doc, &[cached]), snapshot(doc, &[fresh]));
    };
    compare(&doc, 0, &params);
    params.viewport_height_px -= 240;
    compare(&doc, 0, &params);
    params.typography.line_height_ratio = 2.0;
    compare(&doc, 0, &params);
    params.viewport_width_px -= 350;
    compare(&doc, 0, &params);
    params.typography.font_size += 3.0;
    compare(&doc, 0, &params);
    params.typography.latin_font = "JetBrains Mono".to_owned();
    compare(&doc, 0, &params);
    params.scale_factor = 1.0;
    compare(&doc, 0, &params);
    compare(&doc, 1, &params);
    compare(&other, 0, &params);
}

#[test]
fn deferred_lines_retain_anchors_and_style_after_reflow_and_cache_eviction() {
    use sepia_core::{InlineStyle, TextAlign};
    use sepia_layout::ReflowCache;
    use std::sync::Arc;

    let text = "城南的风，吹过 Stone Bridge，来到窗前。".repeat(20);
    let paragraph = |id| {
        TextBlock::plain(
            id,
            BlockKind::Paragraph,
            text.clone(),
            BlockStyle {
                align: TextAlign::Justify,
                first_line_indent: true,
                ..Default::default()
            },
        )
    };
    let mut changed = paragraph(2);
    changed.spans.push(InlineSpan::Text {
        byte_range: 0..9,
        style: InlineStyle {
            bold: true,
            ..Default::default()
        },
    });
    let mut link = paragraph(3);
    link.spans.push(InlineSpan::Link {
        target: "#note".into(),
        byte_range: 0..9,
        is_footnote_ref: true,
        style: InlineStyle::default(),
    });
    let doc = Arc::new(ChapterDoc::new(
        "chapter",
        "Chapter",
        vec![
            paragraph(0),
            paragraph(1),
            changed,
            link,
            TextBlock::plain(
                4,
                BlockKind::Paragraph,
                "أول فقرة في الفصل".into(),
                BlockStyle::default(),
            ),
        ],
    ));
    let mut engine = engine();
    let mut cache = ReflowCache::default();
    let mut p = params();
    let original = engine.layout_chapter(&doc, &p);
    let first = cache.layout_chunk(&mut engine, &doc, 0, &p, &mut |_| None);
    let before = snapshot(&doc, &[original]);
    assert_eq!(snapshot(&doc, std::slice::from_ref(&first)), before);
    assert!(
        first
            .pages
            .iter()
            .flat_map(|p| &p.lines)
            .filter(|line| line.block_index == 3)
            .any(|line| !line.clusters.is_empty())
    );
    p.viewport_width_px /= 2;
    let narrow = cache.layout_chunk(&mut engine, &doc, 0, &p, &mut |_| None);
    assert!(narrow.page_count() > first.page_count());
    let expected = engine.layout_chapter(&doc, &p);
    cache.clear();
    drop(engine);
    assert_eq!(snapshot(&doc, &[first]), before);
    assert_eq!(snapshot(&doc, &[narrow]), snapshot(&doc, &[expected]));
}
