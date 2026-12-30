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
    ChapterDoc::from_plain_text(name, name, sepia_core::test_fixtures::by_name(name))
}

#[test]
fn highlight_only_reshapes_the_active_chunk_and_can_be_cancelled() {
    use sepia_core::{MAX_PARAGRAPH_CHUNK_BYTES, build_virtual_chunks};
    use std::cell::Cell;

    let mut doc = ChapterDoc::from_plain_text("long", "Long", &"one two ".repeat(4096));
    // Keep several fragments per chunk without having to lay out 200 KiB in the test.
    doc.virtual_chunks = build_virtual_chunks(&doc.blocks, 2 * MAX_PARAGRAPH_CHUNK_BYTES);
    assert!(doc.virtual_chunks.len() >= 3);
    let range = doc.virtual_chunks[1].block_slice.clone();
    assert_eq!(range.len(), 2);
    let mut engine = LayoutEngine::new_lazy(discover_font_dir().as_deref());
    let params = LayoutParams {
        viewport_width_px: 800,
        viewport_height_px: 600,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let mut layout = engine.layout_chunk_with_images(&doc, 1, &params, &mut |_| None);
    let checks = Cell::new(0);
    let before = engine.text_passes.shaped;
    let result =
        engine.try_populate_block_clusters(&doc, &mut layout, &params, 0, &mut |_| None, &|| {
            checks.set(checks.get() + 1);
            checks.get() > 1
        });
    assert!(result.is_none());
    assert_eq!(engine.text_passes.shaped - before, 1);
    assert!(
        layout
            .pages
            .iter()
            .flat_map(|p| &p.lines)
            .all(|l| l.clusters.is_empty())
    );

    let before = engine.text_passes.shaped;
    engine.populate_block_clusters(&doc, &mut layout, &params, 0, &mut |_| None);
    assert_eq!(engine.text_passes.shaped - before, range.len());
    let first = &layout.pages[0].lines[0];
    assert_eq!(
        first.clusters[0].start,
        doc.blocks[range.start].base_byte_offset
    );
    assert!(
        layout
            .pages
            .iter()
            .flat_map(|p| &p.lines)
            .all(|l| !l.clusters.is_empty())
    );
    engine.populate_block_clusters(&doc, &mut layout, &params, 0, &mut |_| None);
    assert_eq!(engine.text_passes.shaped - before, range.len());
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
fn long_table_uses_available_space_after_a_paragraph() {
    let rows: Vec<_> = (0..21).map(|i| vec![format!("Row {i}")]).collect();
    let text = rows
        .iter()
        .map(|row| row[0].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let doc = ChapterDoc::new(
        "table",
        "Table",
        vec![
            TextBlock::plain(
                0,
                BlockKind::Paragraph,
                "Intro".into(),
                BlockStyle::default(),
            ),
            TextBlock::plain(
                1,
                BlockKind::SimpleTable { rows },
                text,
                BlockStyle::default(),
            ),
        ],
    );
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let params = LayoutParams {
        viewport_width_px: 680,
        viewport_height_px: 480,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let layout = engine.layout_chapter(&doc, &params);
    assert_eq!(layout.total_lines, 22);
    assert_eq!(layout.page_count(), 2);
    let first = &layout.pages[0].lines;
    assert!(first.len() >= 4);
    assert!(first[1].is_heading);
    assert!(!first[2].is_heading && !first[3].is_heading);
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
    let runs = &layout.pages[0].lines[0].positioned_runs();
    let baseline = runs[0].glyphs[0].y_offset;
    assert!(runs[1].glyphs[0].y_offset < baseline);
    assert!(runs[2].glyphs[0].y_offset > baseline);
}

#[test]
fn system_fonts_keep_bundled_files_lazy_and_cover_chinese() {
    let mut engine = LayoutEngine::new_lazy(discover_font_dir().as_deref());
    let mut params = LayoutParams {
        viewport_width_px: 800,
        viewport_height_px: 600,
        scale_factor: 1.0,
        typography: TypographyConfig::system(),
    };
    let latin = ChapterDoc::from_plain_text("latin", "Sample", "Reading");
    let page = engine.layout_chapter(&latin, &params);
    assert!(!page.pages[0].lines[0].positioned_runs().is_empty());
    assert!(engine.loaded_fonts().is_empty());

    let han = ChapterDoc::from_plain_text("han", "Sample", "中文");
    let page = engine.layout_chapter(&han, &params);
    let glyph = &page.pages[0].lines[0].positioned_runs()[0].glyphs[0];
    assert_ne!(glyph.id, 0, "use the bundled fallback if the OS lacks Han");
    if engine.system_han.as_deref() != Some(crate::fonts::BUNDLED_HAN) {
        assert!(engine.loaded_fonts().is_empty());
    }

    params.typography.latin_font = "Missing primary font".into();
    params
        .typography
        .fallback_fonts
        .push("JetBrains Mono".into());
    let page = engine.layout_chapter(&latin, &params);
    let data = &page.pages[0].lines[0].positioned_runs()[0].font_data.data;
    let mono = discover_font_dir()
        .unwrap()
        .join("JetBrainsMono-Regular.ttf");
    assert_eq!(data.len(), std::fs::metadata(mono).unwrap().len() as usize);
}

#[test]
fn lazy_fonts_follow_configured_families_across_roles() {
    let font_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
    let defaults = TypographyConfig::default();
    for (kind, family, file_name) in [
        (
            BlockKind::Paragraph,
            &defaults.latin_font,
            "Literata[opsz,wght].ttf",
        ),
        (
            BlockKind::Paragraph,
            &defaults.cjk_font,
            "LXGWWenKaiGBScreen.ttf",
        ),
        (
            BlockKind::CodeBlock,
            &defaults.latin_font,
            "Literata[opsz,wght].ttf",
        ),
    ] {
        let mut engine = LayoutEngine::new_lazy(Some(&font_dir));
        let mut typography = defaults.clone();
        if matches!(kind, BlockKind::CodeBlock) {
            typography.mono_font.clone_from(family);
        } else {
            typography.latin_font.clone_from(family);
        }
        let params = LayoutParams {
            viewport_width_px: 800,
            viewport_height_px: 600,
            scale_factor: 1.0,
            typography,
        };
        let block = TextBlock::plain(0, kind, "ASCII".into(), BlockStyle::default());
        let doc = ChapterDoc::new("fonts", "Fonts", vec![block]);
        let layout = engine.layout_chapter(&doc, &params);
        let run = &layout.pages[0].lines[0].positioned_runs()[0];
        let expected = std::fs::read(font_dir.join(file_name)).unwrap();
        assert!(
            run.font_data.data.as_ref() == expected.as_slice(),
            "expected {family}"
        );
        assert_eq!(
            engine.loaded_fonts().len(),
            1,
            "unrelated fonts should stay lazy"
        );
    }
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
            "[v0.2 layout] {fixture}: pages={}, lines={}, layout={}us, approx={}KB, kinsoku_violations={kinsoku_violations}",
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
    assert!(lines[0].positioned_runs()[0].embolden);
    assert!(!lines[1].positioned_runs()[0].embolden);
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

fn paragraph(text: &str, align: sepia_core::TextAlign) -> ChapterDoc {
    let style = BlockStyle {
        align,
        ..Default::default()
    };
    ChapterDoc::new(
        "ch",
        "chapter",
        vec![TextBlock::plain(
            0,
            BlockKind::Paragraph,
            text.into(),
            style,
        )],
    )
}

#[test]
fn chinese_paragraphs_keep_the_last_two_ideographs_together_when_they_fit() {
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let doc = load_fixture("chinese.txt");
    let block = doc
        .blocks
        .iter()
        .find(|b| b.text.ends_with("差别："))
        .unwrap();
    let params = LayoutParams {
        viewport_width_px: 2225,
        viewport_height_px: 1250,
        scale_factor: 1.25,
        typography: TypographyConfig::default(),
    };
    let layout = engine.layout_chapter(&doc, &params);
    let lines: Vec<_> = layout
        .pages
        .iter()
        .flat_map(|page| &page.lines)
        .filter(|line| line.block_index == block.block_index)
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0].byte_end, lines[1].byte_start);
    assert_eq!(&block.text[lines[1].byte_start as usize..], "差别：");
}

#[test]
fn chinese_paragraph_ends_respect_graphemes_forced_breaks_and_narrow_columns() {
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    for (text, scale, expected) in [
        ("春夏秋冬日差别", 1.0, "差别"),
        ("春夏秋冬日差别。”", 1.0, "差别。”"),
        ("春夏秋冬，差\u{fe00}别：", 1.0, "差\u{fe00}别："),
        ("春夏秋冬日差别\u{fe00}：", 1.0, "差别\u{fe00}："),
        ("春夏秋冬日差\n别：", 1.0, "别："),
        ("春夏秋冬差别：", 2.5, "别："),
    ] {
        let params = LayoutParams {
            viewport_width_px: 120,
            viewport_height_px: 600,
            scale_factor: scale,
            typography: TypographyConfig {
                margin_x: 0.0,
                ..Default::default()
            },
        };
        let layout =
            engine.layout_chapter(&paragraph(text, sepia_core::TextAlign::Justify), &params);
        let mut lines = layout.pages.iter().flat_map(|p| &p.lines).rev();
        let last = lines.next().unwrap();
        assert_eq!(
            &text[last.byte_start as usize..last.byte_end as usize],
            expected
        );
        assert_eq!(lines.next().unwrap().byte_end, last.byte_start);
    }
}

#[test]
fn chinese_punctuation_and_long_urls_keep_source_positions() {
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let raw = format!(
        "清晨的“书页”……随风翻动——她说：「这是《春天》。」请看https://example.org/{}\n“再见！”",
        "abcdef".repeat(20)
    );
    let doc = paragraph(&raw, sepia_core::TextAlign::Justify);
    for width in (132..=296).step_by(9) {
        let params = LayoutParams {
            viewport_width_px: width + 112,
            viewport_height_px: 400,
            scale_factor: 1.0,
            typography: TypographyConfig::default(),
        };
        let layout = engine.layout_chapter(&doc, &params);
        let mut offset = 0;
        for line in layout.pages.iter().flat_map(|p| &p.lines) {
            assert_eq!(line.byte_start, offset);
            offset = line.byte_end;
            let part = &raw[line.byte_start as usize..offset as usize];
            assert!(!part.starts_with(FORBIDDEN_LINE_START), "{width}: {part}");
            assert!(
                !part.trim_end().ends_with(['“', '「', '《']),
                "{width}: {part}"
            );
            assert!(
                line.positioned_runs()
                    .iter()
                    .flat_map(|r| &r.glyphs)
                    .all(|g| g.x < params.content_width_px()),
                "{width}: {part}"
            );
        }
        assert_eq!(offset as usize, raw.len());
    }
    assert_eq!(doc.blocks[0].text, raw);
}

#[test]
fn mixed_spacing_counts_before_wrapping_and_justification_respects_breaks() {
    use sepia_core::TextAlign::{Justify, Start};
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let mut params = LayoutParams {
        viewport_width_px: 500,
        viewport_height_px: 500,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let positions = |l: &crate::PositionedLine| {
        l.positioned_runs()
            .iter()
            .flat_map(|r| &r.glyphs)
            .map(|g| g.x)
            .collect::<Vec<_>>()
    };
    let text = "春夏秋冬天A山";
    let doc = paragraph(text, Start);
    let wide = engine.layout_chapter(&doc, &params);
    let x = positions(&wide.pages[0].lines[0]);
    assert!((x[5] - x[4] - 22.5).abs() < 0.1, "{x:?}");
    // There would be room for the last ideograph without the two 1/8 em gaps.
    params.viewport_width_px = 112 + (x[6] + 18.0) as u32;
    let narrow = engine.layout_chapter(&doc, &params);
    assert_eq!(narrow.total_lines, 2);
    assert_eq!(narrow.pages[0].lines[1].byte_start as usize, text.len() - 3);

    params.viewport_width_px = 112 + 155;
    let justified =
        engine.layout_chapter(&paragraph("春夏秋冬春夏秋冬春夏\n春夏", Justify), &params);
    let lines = &justified.pages[0].lines;
    assert_eq!(lines.len(), 3);
    assert!((positions(&lines[0])[6] - 135.0).abs() < 0.1);
    for line in &lines[1..] {
        assert!((positions(line)[1] - 20.0).abs() < 0.1);
    }
}

#[test]
fn line_spacing_tracks_scaled_runs_without_reshaping_plain_text() {
    let mut doc = ChapterDoc::from_plain_text("ch", "ch", "前文\n\n放大的正文");
    let scaled = &mut doc.blocks[1];
    scaled.spans.push(InlineSpan::Text {
        byte_range: 0..scaled.text.len() as u32,
        style: InlineStyle {
            scale_pct: 150,
            ..Default::default()
        },
    });
    let doc = std::sync::Arc::new(doc);
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let mut cache = crate::ReflowCache::default();
    let mut params = LayoutParams {
        viewport_width_px: 680,
        viewport_height_px: 560,
        scale_factor: 1.0,
        typography: TypographyConfig {
            font_size: 32.,
            ..Default::default()
        },
    };
    for (ratio, shaped) in [(1.65, 2), (1.2, 3), (2.2, 4), (2.2, 4)] {
        params.typography.line_height_ratio = ratio;
        params.viewport_height_px += 10;
        let layout = cache.layout_chunk(&mut engine, &doc, 0, &params, &mut |_| None);
        let line = &layout.pages[0].lines[1];
        assert_eq!(line.positioned_runs()[0].font_size_px, 48.);
        assert!((line.line_height_px - 48. * ratio).abs() < 0.01);
        assert_eq!(engine.text_passes.shaped, shaped);
    }
}

#[test]
fn text_reflow_only_repeats_the_passes_that_changed() {
    let doc = std::sync::Arc::new(paragraph(
        &"夜读Sepia书页。".repeat(60),
        sepia_core::TextAlign::Justify,
    ));
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let mut cache = crate::ReflowCache::default();
    let mut params = LayoutParams {
        viewport_width_px: 520,
        viewport_height_px: 640,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let mut render = |params: &LayoutParams, shaped, broken| {
        let layout = cache.layout_chunk(&mut engine, &doc, 0, params, &mut |_| None);
        assert_eq!(engine.text_passes.shaped, shaped);
        assert_eq!(engine.text_passes.broken, broken);
        layout
    };
    let first = render(&params, 1, 1);
    params.viewport_height_px = 320;
    let shorter = render(&params, 1, 1);
    assert!(shorter.page_count() > first.page_count());
    params.typography.line_height_ratio = 2.1;
    let spaced = render(&params, 1, 1);
    assert!(spaced.pages[0].lines[1].top_px > shorter.pages[0].lines[1].top_px);
    params.viewport_width_px = 800;
    let wider = render(&params, 1, 2);
    assert!(wider.total_lines < first.total_lines);
    params.typography.font_size = 26.0;
    render(&params, 2, 3);
    params.typography.latin_font = "JetBrains Mono".into();
    render(&params, 3, 4);
}

#[test]
fn punctuation_before_dashes_and_ellipses_stays_attached() {
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let params = LayoutParams {
        viewport_width_px: 312,
        viewport_height_px: 480,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    for marks in ["，——", "，……", "。——", "”……"] {
        let text = format!("美丽的早晨春光明媚{marks}细碎的雨丝正纷纷落下");
        let doc = paragraph(&text, sepia_core::TextAlign::Justify);
        let layout = engine.layout_chapter(&doc, &params);
        assert!(
            layout.pages[0]
                .lines
                .iter()
                .any(|l| { text[l.byte_start as usize..l.byte_end as usize].contains(marks) }),
            "{marks}"
        );
    }
}

#[test]
fn overlong_punctuation_can_wrap_without_splitting_pairs() {
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let params = LayoutParams {
        viewport_width_px: 232,
        viewport_height_px: 600,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    for marks in ["……", "——", "！", "！？"] {
        let raw = format!("你好{}", marks.repeat(14));
        let doc = paragraph(&raw, sepia_core::TextAlign::Justify);
        let layout = engine.layout_chapter(&doc, &params);
        assert!(layout.total_lines > 2);
        for line in layout.pages.iter().flat_map(|p| &p.lines) {
            assert!(
                line.positioned_runs()
                    .iter()
                    .flat_map(|r| &r.glyphs)
                    .all(|g| g.x < params.content_width_px()),
                "{marks}"
            );
            if matches!(marks, "……" | "——") {
                let part = &raw[line.byte_start as usize..line.byte_end as usize];
                assert_eq!(part.trim_start_matches(['你', '好']).chars().count() % 2, 0);
            }
        }
    }
}

#[test]
fn heading_stays_with_two_body_lines_unless_a_break_is_explicit() {
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let params = LayoutParams {
        viewport_width_px: 400,
        viewport_height_px: 280,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let mut doc = ChapterDoc::from_plain_text(
        "ch",
        "ch",
        "上文一\n上文二\n\n第二章\n\n正文一\n正文二\n正文三",
    );
    doc.blocks[1].kind = BlockKind::Heading(1);
    let layout = engine.layout_chapter(&doc, &params);
    assert_eq!(layout.pages[0].lines.len(), 2);
    let lines = &layout.pages[1].lines;
    assert!(lines[0].is_heading);
    assert_eq!((lines[1].block_index, lines[2].block_index), (2, 2));

    doc.blocks[2].style.page_break_before = true;
    let layout = engine.layout_chapter(&doc, &params);
    assert!(layout.pages[0].lines.last().unwrap().is_heading);
    assert_eq!(layout.pages[1].lines[0].block_index, 2);
}

#[test]
fn wrapped_caption_fits_below_figure_on_short_page() {
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let params = LayoutParams {
        viewport_width_px: 300,
        viewport_height_px: 208,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let caption = "一幅非常特别的插图，图注需要两行";
    let figure = TextBlock::plain(
        1,
        BlockKind::Image(ImageBlockData {
            resource_key: "plate.png".into(),
            alt: String::new(),
            caption: Some(caption.into()),
            is_svg: false,
            inline_svg: None,
        }),
        caption.into(),
        BlockStyle::default(),
    );
    let doc = ChapterDoc::new(
        "fig",
        "fig",
        vec![
            TextBlock::plain(
                0,
                BlockKind::Paragraph,
                "前文".into(),
                BlockStyle::default(),
            ),
            figure,
        ],
    );
    let layout = engine.layout_chapter_with_images(&doc, &params, &mut |_| Some((600, 800)));
    assert_eq!(layout.page_count(), 2);
    let page = &layout.pages[1];
    assert_eq!(page.images.len(), 1);
    assert_eq!(page.lines.len(), 2);
    assert!(page.images[0].y + page.images[0].height <= page.lines[0].top_px);
    assert!(
        page.lines[1].top_px + page.lines[1].line_height_px
            <= params.margin_y_px() + params.content_height_px()
    );
}

#[test]
fn interrupted_reflow_resumes_without_losing_paragraphs() {
    let doc = std::sync::Arc::new(ChapterDoc::from_plain_text(
        "a",
        "a",
        "春风\n\n夏雨\n\n秋霜",
    ));
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let mut cache = crate::ReflowCache::default();
    let params = LayoutParams {
        viewport_width_px: 520,
        viewport_height_px: 640,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let checks = std::cell::Cell::new(0);
    let interrupted = cache.try_layout_chunk(&mut engine, &doc, 0, &params, &mut |_| None, &|| {
        checks.set(checks.get() + 1);
        checks.get() == 2
    });
    assert!(interrupted.is_none());
    assert_eq!(engine.text_passes.shaped, 1);
    let resumed = cache.layout_chunk(&mut engine, &doc, 0, &params, &mut |_| None);
    assert_eq!(resumed.total_lines, 3);
    assert_eq!(engine.text_passes.shaped, 3);
}

#[test]
fn multi_digit_ordered_list_markers_keep_gap_and_stay_inside_margin() {
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let params = LayoutParams {
        viewport_width_px: 640,
        viewport_height_px: 800,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let doc = ChapterDoc::new(
        "list.xhtml",
        "List",
        vec![
            TextBlock::plain(
                0,
                BlockKind::ListItem {
                    ordered: true,
                    index: 19,
                    depth: 0,
                },
                "De las discretas razones que Sancho pasaba con su amo".into(),
                BlockStyle::default(),
            ),
            TextBlock::plain(
                1,
                BlockKind::ListItem {
                    ordered: true,
                    index: 120,
                    depth: 0,
                },
                "Three digit ordered entry text".into(),
                BlockStyle::default(),
            ),
        ],
    );
    let layout = engine.layout_chapter(&doc, &params);
    for block_idx in [0u32, 1u32] {
        let line = layout.pages[0]
            .lines
            .iter()
            .find(|l| l.block_index == block_idx)
            .unwrap();
        let runs = line.positioned_runs();
        let marker_run = runs
            .iter()
            .find(|r| r.color_kind == crate::RunColorKind::Muted)
            .expect("marker run");
        let text_run = runs
            .iter()
            .find(|r| r.color_kind == crate::RunColorKind::Normal)
            .expect("text run");
        let marker_left = marker_run.glyphs.first().unwrap().x;
        let marker_right = marker_run.glyphs.last().unwrap().x + marker_run.font_size_px * 0.35;
        let text_left = text_run.glyphs.first().unwrap().x;
        assert!(
            line.x_offset_px + marker_left >= 0.0,
            "block {block_idx}: marker should stay inside content left edge (offset={}, marker_left={marker_left})",
            line.x_offset_px
        );
        assert!(
            marker_right < text_left,
            "block {block_idx}: marker_right ({marker_right}) should not collide with text_left ({text_left})"
        );
    }
}

#[test]
fn rtl_text_align_right_stays_on_right_edge() {
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let params = LayoutParams {
        viewport_width_px: 640,
        viewport_height_px: 800,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let doc = ChapterDoc::new(
        "rtl.xhtml",
        "RTL",
        vec![
            TextBlock::plain(
                0,
                BlockKind::Paragraph,
                "פרק ראשון".into(),
                BlockStyle {
                    align: sepia_core::TextAlign::Right,
                    ..Default::default()
                },
            ),
            TextBlock::plain(
                1,
                BlockKind::Paragraph,
                "פרק ראשון".into(),
                BlockStyle {
                    align: sepia_core::TextAlign::Left,
                    ..Default::default()
                },
            ),
        ],
    );
    let layout = engine.layout_chapter(&doc, &params);
    let right_line = &layout.pages[0].lines[0];
    let left_line = &layout.pages[0].lines[1];
    let right_x = right_line.positioned_runs()[0].glyphs[0].x;
    let left_x = left_line.positioned_runs()[0].glyphs[0].x;
    assert!(
        right_x > params.content_width_px() * 0.5,
        "RTL text-align: right must align to the right half (right_x={right_x}, width={})",
        params.content_width_px()
    );
    assert!(
        left_x < params.content_width_px() * 0.2,
        "RTL text-align: left must align to the left edge (left_x={left_x})"
    );
}

#[test]
fn repeated_paragraphs_share_shape_but_not_source_ranges_or_styles() {
    use std::sync::Arc;

    let text = "春天的早晨。".repeat(90);
    let mut doc =
        ChapterDoc::from_plain_text("poem", "Poem", &format!("{text}\n\n{text}\n\n{text}"));
    doc.blocks[2].style.relative_scale = 1.25;
    let doc = Arc::new(doc);
    let mut engine = LayoutEngine::new_lazy(discover_font_dir().as_deref());
    let mut cache = crate::ReflowCache::default();
    let params = LayoutParams {
        viewport_width_px: 600,
        viewport_height_px: 420,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let mut layout = cache.layout_chunk(&mut engine, &doc, 0, &params, &mut |_| None);
    assert_eq!(engine.text_passes.shaped, 2);
    let lines = layout.pages.iter().flat_map(|p| &p.lines);
    let first = |id| lines.clone().find(|line| line.block_index == id).unwrap();
    assert_eq!(first(1).byte_start, 0);
    assert_eq!(first(0).positioned_runs()[0].font_size_px, 20.);
    assert_eq!(first(2).positioned_runs()[0].font_size_px, 25.);
    let bytes_before = layout.approx_bytes();
    let checks = std::cell::Cell::new(0);
    let interrupted =
        engine.try_populate_block_clusters(&doc, &mut layout, &params, 1, &mut |_| None, &|| {
            checks.set(checks.get() + 1);
            checks.get() == 2
        });
    assert!(interrupted.is_none());
    assert_eq!(layout.approx_bytes(), bytes_before);
    engine.populate_block_clusters(&doc, &mut layout, &params, 1, &mut |_| None);
    assert_eq!(engine.text_passes.shaped, 2);
    assert!(layout.approx_bytes() > bytes_before);
    for line in layout.pages.iter().flat_map(|p| &p.lines) {
        assert_eq!(!line.clusters.is_empty(), line.block_index == 1);
    }
}
