use std::path::PathBuf;

use sepia_core::{
    BlockKind, BlockStyle, ChapterDoc, ImageBlockData, InlineSpan, InlineStyle, ReadingAnchor,
    TextBlock, TypographyConfig,
};

use crate::{FillKind, LayoutEngine, LayoutParams, discover_font_dir};

const FORBIDDEN_LINE_START: &[char] = &[
    '，', '。', '、', '；', '：', '！', '？', '）', '》', '】', '」', '』', '”', '’', '·', '…',
    '—', ',', '.', ';', ':', '!', '?', ')', ']',
];

fn load_fixture(name: &str) -> ChapterDoc {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    let raw = std::fs::read_to_string(root.join(name)).expect("fixture missing");
    ChapterDoc::from_plain_text(name, name, &raw)
}

#[test]
fn consecutive_inline_images_keep_distinct_page_anchors() {
    let mut paragraph = TextBlock::plain(
        0,
        BlockKind::Paragraph,
        String::new(),
        BlockStyle::default(),
    );
    for name in ["a.png", "b.png", "c.png"] {
        paragraph.spans.push(InlineSpan::InlineImage {
            resource_key: name.into(),
            alt: String::new(),
            byte_offset: 0,
        });
    }
    let doc = ChapterDoc::new("images", "Images", vec![paragraph]);
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let params = LayoutParams {
        viewport_width_px: 400,
        viewport_height_px: 360,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let layout = engine.layout_chapter_with_images(&doc, &params, &mut |_| Some((500, 500)));
    assert_eq!(layout.page_count(), 3);
    let wider = LayoutParams {
        viewport_width_px: 680,
        ..params
    };
    let reflow = engine.layout_chapter_with_images(&doc, &wider, &mut |_| Some((500, 500)));
    assert_eq!(reflow.page_count(), 2);
    for page in &layout.pages {
        let anchor = page.first_anchor_in_doc(&doc);
        assert_eq!(layout.page_for_anchor(&anchor), page.page_index);
        let restored = &reflow.pages[reflow.page_for_anchor(&anchor)];
        assert!(
            restored
                .images
                .iter()
                .any(|image| image.resource_key == page.images[0].resource_key)
        );
    }
}

#[test]
fn table_page_anchors_follow_normalized_rows_and_wrapped_cells() {
    let rows: Vec<Vec<String>> = (0..12)
        .map(|n| vec![format!("第{n}行"), "中文长单元格内容".repeat(4)])
        .collect();
    let text = rows
        .iter()
        .map(|row| row.join(" | "))
        .collect::<Vec<_>>()
        .join("\n");
    let block = TextBlock::plain(
        0,
        BlockKind::SimpleTable { rows },
        text,
        BlockStyle::default(),
    );
    let doc = ChapterDoc::new("table", "Table", vec![block]);
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let mut params = LayoutParams {
        viewport_width_px: 370,
        viewport_height_px: 260,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let layout = engine.layout_chapter(&doc, &params);
    assert!(layout.page_count() > 1);
    let text = &doc.blocks[0].text;
    let mut offset = 0;
    for line in layout.pages.iter().flat_map(|page| &page.lines) {
        assert_eq!(line.byte_start as usize, offset);
        offset = line.byte_end as usize;
        assert!(text.is_char_boundary(offset));
        if text[offset..].starts_with('\n') {
            offset += 1;
        }
    }
    assert_eq!(offset, text.len());

    params.typography.font_size += 5.0;
    let reflow = engine.layout_chapter(&doc, &params);
    for page in &layout.pages {
        let anchor = page.first_anchor_in_doc(&doc);
        assert_eq!(layout.page_for_anchor(&anchor), page.page_index);
        let restored = &reflow.pages[reflow.page_for_anchor(&anchor)];
        assert!(
            restored
                .lines
                .iter()
                .any(|line| { (line.byte_start..line.byte_end).contains(&anchor.byte_offset) })
        );
    }
}

#[test]
fn superscript_and_subscript_keep_their_baseline_shift() {
    let mut block = TextBlock::plain(0, BlockKind::Paragraph, "x23".into(), BlockStyle::default());
    for (byte_range, superscript) in [(1..2, true), (2..3, false)] {
        block.spans.push(InlineSpan::Text {
            byte_range,
            style: InlineStyle {
                superscript,
                subscript: !superscript,
                ..Default::default()
            },
        });
    }
    let doc = ChapterDoc::new("script", "Script", vec![block]);
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let params = LayoutParams {
        viewport_width_px: 450,
        viewport_height_px: 300,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let layout = engine.layout_chapter(&doc, &params);
    let runs = &layout.pages[0].lines[0].runs;
    let baseline = runs[0].glyphs[0].y_offset;
    assert!(runs[1].glyphs[0].y_offset < baseline);
    assert!(runs[2].glyphs[0].y_offset > baseline);
}

#[test]
fn loads_plan_a_fonts_and_paginates_all_fixtures() {
    let font_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
    let mut engine = LayoutEngine::new(Some(&font_dir));
    assert!(!engine.loaded_fonts().is_empty(), "expected Plan A fonts");
    assert!(engine.has_family("Literata"), "Literata should register");
    assert!(
        engine.has_family("LXGW WenKai GB Screen"),
        "LXGW WenKai GB Screen should register"
    );
    assert!(
        engine.has_family("JetBrains Mono"),
        "JetBrains Mono should register"
    );

    let params = LayoutParams {
        viewport_width_px: 900,
        viewport_height_px: 720,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };

    for fixture in [
        "chinese.txt",
        "english.txt",
        "mixed.txt",
        "long-paragraph.txt",
    ] {
        let doc = load_fixture(fixture);
        let layout = engine.layout_chapter(&doc, &params);
        assert!(layout.total_lines > 0, "{fixture} produced zero lines");
        assert!(!layout.pages.is_empty(), "{fixture} produced zero pages");

        let mut chunks = doc.blocks.iter();
        let mut chunk = chunks.next();
        let mut offset = 0;
        let mut counted = 0;
        let mut kinsoku_violations = 0;
        for (page_index, page) in layout.pages.iter().enumerate() {
            assert_eq!(page.page_index, page_index);
            let mut previous_bottom = params.margin_y_px();
            for line in &page.lines {
                assert!(
                    line.top_px >= previous_bottom,
                    "{fixture} overlap on page {page_index}"
                );
                previous_bottom = line.top_px + line.line_height_px;
                assert!(
                    previous_bottom <= params.margin_y_px() + params.content_height_px() + 0.01,
                    "{fixture} page {page_index} crossed bottom margin"
                );

                let block = chunk.expect("extra line after end of chapter");
                assert_eq!(line.block_index, block.block_index, "{fixture}");
                assert_eq!(
                    line.byte_start,
                    block.base_byte_offset + offset,
                    "{fixture}"
                );
                assert!(line.byte_end > line.byte_start, "{fixture} empty line");
                let end = line.byte_end - block.base_byte_offset;
                let text = &block.text[offset as usize..end as usize];
                if text.trim().starts_with(FORBIDDEN_LINE_START)
                    || text
                        .trim()
                        .ends_with(['（', '《', '【', '「', '『', '“', '‘', '(', '['])
                {
                    kinsoku_violations += 1;
                }
                if end as usize == block.text.len() {
                    chunk = chunks.next();
                    offset = 0;
                } else {
                    offset = end;
                }
                counted += 1;
            }
        }
        assert!(chunk.is_none(), "{fixture} missing trailing text");
        assert_eq!(counted, layout.total_lines);

        for page in layout.pages.iter().rev() {
            let first = page.first_anchor(&doc.spine_href);
            let last_line = page.lines.last().unwrap();
            let last =
                ReadingAnchor::at(&doc.spine_href, last_line.block_index, last_line.byte_start);
            assert_eq!(layout.page_for_anchor(&first), page.page_index);
            assert_eq!(layout.page_for_anchor(&last), page.page_index);
        }
        eprintln!(
            "[v0.1 layout] {fixture}: pages={}, lines={}, layout={}us, approx={}KB, kinsoku_violations={kinsoku_violations}",
            layout.pages.len(),
            layout.total_lines,
            layout.layout_elapsed_us,
            layout.approx_bytes() / 1024
        );
    }
}

#[test]
fn lays_out_rich_ir_blocks_images_decorations_and_page_breaks() {
    let font_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
    let mut engine = LayoutEngine::new(Some(&font_dir));
    let params = LayoutParams {
        viewport_width_px: 800,
        viewport_height_px: 640,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };

    let mut p_links = TextBlock::plain(
        1,
        BlockKind::Paragraph,
        "带粗体与链接的正文。".into(),
        BlockStyle::default(),
    );
    p_links.spans = vec![
        InlineSpan::Text {
            byte_range: 3..9,
            style: InlineStyle {
                bold: true,
                ..Default::default()
            },
        },
        InlineSpan::Link {
            target: "ch2.xhtml#sec".into(),
            is_footnote_ref: false,
            byte_range: 12..18,
            style: InlineStyle::default(),
        },
    ];

    let img_block = TextBlock::plain(
        5,
        BlockKind::Image(ImageBlockData {
            resource_key: "OEBPS/Images/fig.png".into(),
            alt: "Figure 1".into(),
            caption: Some("图 1：插图说明".into()),
            is_svg: false,
            inline_svg: None,
        }),
        "图 1：插图说明".into(),
        BlockStyle {
            page_break_before: true,
            ..Default::default()
        },
    );

    let doc = ChapterDoc::new(
        "ch1.xhtml",
        "Rich",
        vec![
            TextBlock::plain(
                0,
                BlockKind::Heading(1),
                "第一章".into(),
                BlockStyle::default(),
            ),
            p_links,
            TextBlock::plain(
                2,
                BlockKind::BlockQuote,
                "一段引用文字。".into(),
                BlockStyle::default(),
            ),
            TextBlock::plain(
                3,
                BlockKind::ListItem {
                    ordered: true,
                    index: 1,
                    depth: 0,
                },
                "列表项正文".into(),
                BlockStyle::default(),
            ),
            TextBlock::plain(
                4,
                BlockKind::CodeBlock,
                "let x = 42;".into(),
                BlockStyle::default(),
            ),
            img_block,
        ],
    );

    let layout = engine.layout_chapter_with_images(&doc, &params, &mut |_| Some((1200, 800)));
    assert_eq!(layout.page_count(), 2);
    assert!(
        layout.pages[0]
            .decorations
            .iter()
            .any(|d| d.kind == FillKind::QuoteBar)
    );
    assert!(
        layout.pages[0]
            .decorations
            .iter()
            .any(|d| d.kind == FillKind::CodeBg)
    );
    assert!(
        layout.pages[0]
            .decorations
            .iter()
            .any(|d| d.kind == FillKind::LinkUnderline)
    );
    assert_eq!(layout.pages[1].images.len(), 1);
    assert!(layout.pages[1].images[0].width <= params.content_width_px());
    assert_eq!(layout.page_for_position(5, 0), 1);
}

#[test]
fn chinese_dashes_stay_with_the_preceding_text_on_narrow_pages() {
    let font_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
    let mut engine = LayoutEngine::new(Some(&font_dir));
    for (fixture, width, height, scale, font_size) in [
        ("long-paragraph.txt", 650, 433, 1.25, 36.0),
        ("mixed.txt", 920, 666, 1.0, 20.0),
    ] {
        let doc = load_fixture(fixture);
        let params = LayoutParams {
            viewport_width_px: width,
            viewport_height_px: height,
            scale_factor: scale,
            typography: TypographyConfig {
                font_size,
                ..Default::default()
            },
        };
        let layout = engine.layout_chapter(&doc, &params);
        let mut lines = layout.pages.iter().flat_map(|page| &page.lines);
        for block in &doc.blocks {
            let mut offset = 0;
            while offset < block.text.len() {
                let line = lines.next().unwrap();
                assert_eq!(line.block_index, block.block_index);
                assert_eq!(line.byte_start, block.base_byte_offset + offset as u32);
                let end = (line.byte_end - block.base_byte_offset) as usize;
                let text = &block.text[offset..end];
                assert!(!text.is_empty());
                assert!(
                    !text.starts_with('—'),
                    "{fixture} at {}: {text}",
                    line.byte_start
                );
                offset = end;
            }
        }
        assert!(lines.next().is_none());
    }
}

#[test]
fn dashes_at_paragraph_starts_and_after_explicit_breaks_are_preserved() {
    let font_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
    let mut engine = LayoutEngine::new(Some(&font_dir));
    let params = LayoutParams {
        viewport_width_px: 920,
        viewport_height_px: 666,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let raw = "——第一句\n——第二句\n\n——第三句";
    let doc = ChapterDoc::from_plain_text("ch", "ch", raw);
    let layout = engine.layout_chapter(&doc, &params);
    let lines = &layout.pages[0].lines;
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0].byte_start, 0);
    assert_eq!(lines[1].byte_start as usize, "——第一句\n".len());
    assert_eq!((lines[2].block_index, lines[2].byte_start), (1, 0));
}

#[test]
fn chunk_boundaries_do_not_add_paragraph_gaps_or_blank_lines() {
    let font_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
    let mut engine = LayoutEngine::new(Some(&font_dir));
    let params = LayoutParams {
        viewport_width_px: 900,
        viewport_height_px: 1800,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };

    for separator in ["。", "\n"] {
        let raw = format!(
            "{}{separator}{}\n\n下一段",
            "你".repeat(1320),
            "嗨".repeat(60)
        );
        let doc = ChapterDoc::from_plain_text("chunk", "chunk", &raw);
        assert_eq!(doc.blocks.len(), 3);
        assert_eq!(doc.blocks[1].block_index, 0);
        let layout = engine.layout_chapter(&doc, &params);
        assert_eq!(layout.page_count(), 1);
        let lines = &layout.pages[0].lines;
        for pair in lines.windows(2) {
            let (previous, next) = (&pair[0], &pair[1]);
            assert!(previous.byte_end > previous.byte_start);
            let gap = next.top_px - (previous.top_px + previous.line_height_px);
            if previous.block_index == next.block_index {
                assert_eq!(previous.byte_end, next.byte_start);
                assert_eq!(gap, 0.0);
            } else {
                assert_eq!(gap, params.typography.paragraph_spacing);
            }
        }
    }
}

#[test]
fn regular_only_cjk_font_requests_synthetic_bold_for_headings() {
    let font_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
    let mut engine = LayoutEngine::new(Some(&font_dir));
    let params = LayoutParams {
        viewport_width_px: 900,
        viewport_height_px: 720,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let doc = ChapterDoc::from_plain_text("ch", "ch", "第一章\n\n正文");
    let layout = engine.layout_chapter(&doc, &params);
    let lines = &layout.pages[0].lines;
    assert!(lines[0].runs[0].embolden);
    assert!(!lines[1].runs[0].embolden);
}

#[test]
fn anchor_survives_font_size_and_width_changes() {
    let font_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
    let mut engine = LayoutEngine::new(Some(&font_dir));
    let doc = load_fixture("long-paragraph.txt");

    let p1 = LayoutParams {
        viewport_width_px: 900,
        viewport_height_px: 700,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let l1 = engine.layout_chapter(&doc, &p1);
    assert!(l1.pages.len() >= 2);
    let mid_page = l1.pages.len() / 2;
    let anchor = l1.pages[mid_page].first_anchor(&doc.spine_href);
    assert!(anchor.byte_offset > 0);

    let t2 = TypographyConfig {
        font_size: 26.0,
        ..Default::default()
    };
    let p2 = LayoutParams {
        viewport_width_px: 640,
        viewport_height_px: 700,
        scale_factor: 1.5,
        typography: t2,
    };
    let l2 = engine.layout_chapter(&doc, &p2);
    let restored_page = l2.page_for_anchor(&anchor);
    let restored_lines = &l2.pages[restored_page].lines;
    let first = restored_lines.first().unwrap();
    let last = restored_lines.last().unwrap();
    assert!(
        (first.block_index, first.byte_start) <= (anchor.block_index, anchor.byte_offset)
            && (anchor.block_index, anchor.byte_offset) < (last.block_index, last.byte_end),
        "anchor {anchor:?} not inside restored page {restored_page} ({:?}..{:?})",
        (first.block_index, first.byte_start),
        (last.block_index, last.byte_end)
    );
}
