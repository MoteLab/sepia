use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use parley::fontique::{Blob, Collection, CollectionOptions, SourceCache};
use parley::{
    Alignment, AlignmentOptions, FontContext, FontData, FontFamily, FontWeight, IndentOptions,
    Layout, LayoutContext, LineHeight, OverflowWrap, PositionedLayoutItem, StyleProperty,
    TextWrapMode,
};
use sepia_core::{BlockKind, ChapterDoc, ReadingAnchor, TypographyConfig, has_cjk};

#[derive(Debug, Clone, PartialEq)]
pub struct LayoutParams {
    pub viewport_width_px: u32,
    pub viewport_height_px: u32,
    pub scale_factor: f32,
    pub typography: TypographyConfig,
}

impl LayoutParams {
    pub fn content_width_px(&self) -> f32 {
        let margin = (self.typography.margin_x * self.scale_factor).round();
        (self.viewport_width_px as f32 - margin * 2.0).max(120.0)
    }

    pub fn content_height_px(&self) -> f32 {
        let margin = (self.typography.margin_y * self.scale_factor).round();
        (self.viewport_height_px as f32 - margin * 2.0).max(120.0)
    }

    pub fn margin_x_px(&self) -> f32 {
        (self.typography.margin_x * self.scale_factor).round()
    }

    pub fn margin_y_px(&self) -> f32 {
        (self.typography.margin_y * self.scale_factor).round()
    }
}

#[derive(Debug, Clone)]
pub struct PositionedGlyph {
    pub id: u16,
    /// Horizontal position in physical pixels relative to content left edge.
    pub x: f32,
    /// Vertical offset in physical pixels relative to the line baseline.
    pub y_offset: f32,
}

#[derive(Debug, Clone)]
pub struct PositionedGlyphRun {
    pub font_data: FontData,
    pub font_size_px: f32,
    pub normalized_coords: Vec<i16>,
    /// Synthetic bold requested by Parley when the selected face lacks a bold weight.
    pub embolden: bool,
    pub glyphs: Vec<PositionedGlyph>,
}

#[derive(Debug, Clone)]
pub struct PositionedLine {
    /// Physical Y coordinate of the top of this line box on the page.
    pub top_px: f32,
    /// Physical Y coordinate of the baseline on the page.
    pub baseline_px: f32,
    /// Physical line box height.
    pub line_height_px: f32,
    /// Original semantic block index.
    pub block_index: u32,
    /// UTF-8 byte range in the original normalized semantic block.
    pub byte_start: u32,
    pub byte_end: u32,
    pub is_heading: bool,
    pub runs: Vec<PositionedGlyphRun>,
}

#[derive(Debug, Clone)]
pub struct PageLayout {
    pub page_index: usize,
    pub lines: Vec<PositionedLine>,
}

impl PageLayout {
    pub fn first_anchor(&self, spine_href: &str) -> ReadingAnchor {
        match self.lines.first() {
            Some(line) => ReadingAnchor::at(spine_href, line.block_index, line.byte_start),
            None => ReadingAnchor::start_of(spine_href),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ChapterLayout {
    pub spine_href: String,
    pub viewport_width_px: u32,
    pub viewport_height_px: u32,
    pub scale_factor: f32,
    pub margin_x_px: f32,
    pub margin_y_px: f32,
    pub pages: Vec<PageLayout>,
    pub total_lines: usize,
    pub layout_elapsed_us: u64,
}

impl ChapterLayout {
    pub fn page_count(&self) -> usize {
        self.pages.len().max(1)
    }

    /// Finds the page containing `anchor` (or the nearest preceding line if text reflowed).
    pub fn page_for_anchor(&self, anchor: &ReadingAnchor) -> usize {
        let target = (anchor.block_index, anchor.byte_offset);
        let mut best_page = 0usize;

        for page in &self.pages {
            for line in &page.lines {
                let start = (line.block_index, line.byte_start);
                let end = (line.block_index, line.byte_end);
                if target >= start && target < end {
                    return page.page_index;
                }
                if start <= target {
                    best_page = page.page_index;
                } else {
                    return best_page;
                }
            }
        }
        best_page
    }

    /// Approximate memory footprint of this laid-out chapter in bytes (for budget tracking).
    pub fn approx_bytes(&self) -> usize {
        let mut total = std::mem::size_of::<Self>() + self.spine_href.capacity();
        for page in &self.pages {
            total += std::mem::size_of::<PageLayout>()
                + page.lines.capacity() * std::mem::size_of::<PositionedLine>();
            for line in &page.lines {
                total += line.runs.capacity() * std::mem::size_of::<PositionedGlyphRun>();
                for run in &line.runs {
                    total += run.normalized_coords.capacity() * std::mem::size_of::<i16>()
                        + run.glyphs.capacity() * std::mem::size_of::<PositionedGlyph>();
                }
            }
        }
        total
    }
}

#[derive(Debug, Clone)]
pub struct LoadedFontInfo {
    pub file_name: String,
    pub byte_len: usize,
    pub registered_families: Vec<String>,
}

pub struct LayoutEngine {
    font_cx: FontContext,
    layout_cx: LayoutContext<()>,
    loaded_fonts: Vec<LoadedFontInfo>,
}

impl LayoutEngine {
    /// Creates a `LayoutEngine` loading bundled fonts from `font_dir` (if present)
    /// while keeping system font discovery enabled for fallback coverage (e.g. rare CJK).
    pub fn new(font_dir: Option<&Path>) -> Self {
        let mut collection = Collection::new(CollectionOptions {
            shared: false,
            system_fonts: true,
        });
        let mut loaded_fonts = Vec::new();

        if let Some(dir) = font_dir {
            loaded_fonts = register_font_dir(&mut collection, dir);
        }

        Self {
            font_cx: FontContext {
                collection,
                source_cache: SourceCache::default(),
            },
            layout_cx: LayoutContext::new(),
            loaded_fonts,
        }
    }

    pub fn loaded_fonts(&self) -> &[LoadedFontInfo] {
        &self.loaded_fonts
    }

    pub fn has_family(&mut self, name: &str) -> bool {
        self.font_cx.collection.family_id(name).is_some()
    }

    /// Lays out and paginates `doc` into physical-pixel `PageLayout`s.
    pub fn layout_chapter(&mut self, doc: &ChapterDoc, params: &LayoutParams) -> ChapterLayout {
        let started = Instant::now();
        let scale = params.scale_factor.max(0.5);
        let content_w = params.content_width_px();
        let content_h = params.content_height_px();
        let margin_x = params.margin_x_px();
        let margin_y = params.margin_y_px();
        let para_gap = (params.typography.paragraph_spacing * scale).round();

        let cjk_stack = format!(
            "\"{}\", \"{}\", \"Microsoft YaHei\", \"Noto Serif CJK SC\", serif",
            params.typography.cjk_font, params.typography.latin_font
        );
        let latin_stack = format!(
            "\"{}\", \"{}\", \"Georgia\", \"Microsoft YaHei\", serif",
            params.typography.latin_font, params.typography.cjk_font
        );
        let mono_stack = format!(
            "\"{}\", \"{}\", monospace",
            params.typography.mono_font, params.typography.cjk_font
        );

        let mut flat_lines: Vec<RawLine> = Vec::new();

        for (i, block) in doc.blocks.iter().enumerate() {
            let is_heading = matches!(block.kind, BlockKind::Heading(_));
            let block_cjk = has_cjk(&block.text);
            let font_size = match block.kind {
                BlockKind::Heading(1) => params.typography.font_size * 1.38,
                BlockKind::Heading(_) => params.typography.font_size * 1.18,
                BlockKind::CodeBlock => params.typography.font_size * 0.9,
                BlockKind::Paragraph => params.typography.font_size,
            };
            let weight = if is_heading {
                FontWeight::BOLD
            } else {
                FontWeight::NORMAL
            };
            let line_height = if is_heading {
                LineHeight::FontSizeRelative(1.4)
            } else {
                LineHeight::FontSizeRelative(params.typography.line_height_ratio)
            };

            let default_family = match block.kind {
                BlockKind::CodeBlock => mono_stack.as_str(),
                _ if block_cjk => cjk_stack.as_str(),
                _ => latin_stack.as_str(),
            };

            let mut builder =
                self.layout_cx
                    .ranged_builder(&mut self.font_cx, &block.text, scale, true);
            builder.push_default(StyleProperty::FontFamily(FontFamily::Source(
                Cow::Borrowed(default_family),
            )));
            builder.push_default(StyleProperty::FontSize(font_size));
            builder.push_default(StyleProperty::FontWeight(weight));
            builder.push_default(StyleProperty::LineHeight(line_height));
            builder.push_default(StyleProperty::OverflowWrap(OverflowWrap::BreakWord));

            // In CJK paragraphs, style contiguous ASCII/Latin runs with the Latin serif font
            // while keeping fullwidth Chinese punctuation in the CJK reading font.
            if block_cjk && !matches!(block.kind, BlockKind::CodeBlock) {
                for range in ascii_latin_runs(&block.text) {
                    builder.push(
                        StyleProperty::FontFamily(FontFamily::Source(Cow::Borrowed(
                            latin_stack.as_str(),
                        ))),
                        range,
                    );
                }
            }

            if !matches!(block.kind, BlockKind::CodeBlock) {
                // Parley uses the preceding character's wrap mode at each boundary.
                // Keep the dash pair with the preceding Chinese character without
                // inserting joiners or suppressing the break after the final dash.
                for (dash, _) in block.text.match_indices('—') {
                    let Some((start, previous)) = block.text[..dash].char_indices().next_back()
                    else {
                        continue;
                    };
                    if has_cjk(&block.text[start..dash])
                        || (block_cjk && matches!(previous, '”' | '’'))
                    {
                        let last_dash = if block.text[dash..].starts_with("——") {
                            dash + '—'.len_utf8()
                        } else {
                            dash
                        };
                        builder.push(
                            StyleProperty::TextWrapMode(TextWrapMode::NoWrap),
                            start..last_dash,
                        );
                    }
                }
            }

            let mut layout: Layout<()> = builder.build(&block.text);
            if block.first_line_indent && params.typography.first_line_indent_em > 0.0 {
                let indent_px =
                    (params.typography.first_line_indent_em * font_size * scale).round();
                layout.set_text_indent(indent_px, IndentOptions::default());
            }
            // v0.0 uses Start alignment (Parley's built-in Justify stretches only ASCII spaces,
            // creating rivers on CJK+Latin lines; CJK-aware justification lands in v0.2).
            layout.set_alignment(Alignment::Start, AlignmentOptions::default());
            layout.break_all_lines(Some(content_w));

            let line_count = layout.len();
            let continues = doc
                .blocks
                .get(i + 1)
                .is_some_and(|next| next.block_index == block.block_index);
            let space_before = if is_heading && i > 0 && block.base_byte_offset == 0 {
                (para_gap * 1.4).round()
            } else {
                0.0
            };
            let space_after = if continues {
                0.0
            } else if is_heading {
                (para_gap * 0.9).round()
            } else {
                para_gap
            };

            for (line_idx, line) in layout.lines().enumerate() {
                let metrics = line.metrics();
                let text_range = line.text_range();
                // A newline at the end of a chunk creates a trailing empty Parley line.
                // Its content is already laid out by the next chunk of the same block.
                if continues && text_range.start == block.text.len() && text_range.is_empty() {
                    continue;
                }
                let baseline_in_line = metrics.baseline - metrics.block_min_coord;
                let mut runs = Vec::new();

                for item in line.items() {
                    if let PositionedLayoutItem::GlyphRun(glyph_run) = item {
                        let run = glyph_run.run();
                        let font_data = run.font().clone();
                        let font_size_px = run.font_size();
                        let normalized_coords: Vec<i16> = run
                            .normalized_coords()
                            .iter()
                            .map(|c| c.to_bits())
                            .collect();
                        let run_baseline = glyph_run.baseline();

                        let glyphs: Vec<PositionedGlyph> = glyph_run
                            .positioned_glyphs()
                            .map(|g| PositionedGlyph {
                                id: g.id as u16,
                                x: g.x,
                                y_offset: g.y - run_baseline,
                            })
                            .collect();

                        if !glyphs.is_empty() {
                            runs.push(PositionedGlyphRun {
                                font_data,
                                font_size_px,
                                normalized_coords,
                                embolden: run.synthesis().embolden(),
                                glyphs,
                            });
                        }
                    }
                }

                flat_lines.push(RawLine {
                    line_height_px: metrics.line_height,
                    baseline_in_line,
                    space_before: if line_idx == 0 { space_before } else { 0.0 },
                    space_after: if line_idx + 1 == line_count {
                        space_after
                    } else {
                        0.0
                    },
                    block_index: block.block_index,
                    byte_start: block.base_byte_offset + text_range.start as u32,
                    byte_end: block.base_byte_offset + text_range.end as u32,
                    is_heading,
                    runs,
                });
            }
        }

        let total_lines = flat_lines.len();
        let pages = paginate_lines(flat_lines, margin_y, content_h);

        ChapterLayout {
            spine_href: doc.spine_href.clone(),
            viewport_width_px: params.viewport_width_px,
            viewport_height_px: params.viewport_height_px,
            scale_factor: scale,
            margin_x_px: margin_x,
            margin_y_px: margin_y,
            pages,
            total_lines,
            layout_elapsed_us: started.elapsed().as_micros() as u64,
        }
    }
}

struct RawLine {
    line_height_px: f32,
    baseline_in_line: f32,
    space_before: f32,
    space_after: f32,
    block_index: u32,
    byte_start: u32,
    byte_end: u32,
    is_heading: bool,
    runs: Vec<PositionedGlyphRun>,
}

fn paginate_lines(lines: Vec<RawLine>, margin_y: f32, content_h: f32) -> Vec<PageLayout> {
    if lines.is_empty() {
        return vec![PageLayout {
            page_index: 0,
            lines: Vec::new(),
        }];
    }

    let max_y = margin_y + content_h;
    let mut pages: Vec<PageLayout> = Vec::new();
    let mut cur_lines: Vec<PositionedLine> = Vec::new();
    let mut cursor_y = margin_y;

    let mut iter = lines.into_iter().peekable();
    while let Some(line) = iter.next() {
        let top_gap = if cur_lines.is_empty() {
            0.0
        } else {
            line.space_before
        };

        // Keep headings attached to at least one following body line (avoid orphan heading at bottom).
        let keep_with_next_h = if line.is_heading {
            iter.peek()
                .map_or(0.0, |next| line.space_after + next.line_height_px)
        } else {
            0.0
        };

        let needed_bottom = cursor_y + top_gap + line.line_height_px + keep_with_next_h;
        if !cur_lines.is_empty() && needed_bottom > max_y {
            let page_index = pages.len();
            pages.push(PageLayout {
                page_index,
                lines: std::mem::take(&mut cur_lines),
            });
            cursor_y = margin_y;
        } else {
            cursor_y += top_gap;
        }

        let top_px = cursor_y;
        let baseline_px = top_px + line.baseline_in_line;
        cur_lines.push(PositionedLine {
            top_px,
            baseline_px,
            line_height_px: line.line_height_px,
            block_index: line.block_index,
            byte_start: line.byte_start,
            byte_end: line.byte_end,
            is_heading: line.is_heading,
            runs: line.runs,
        });
        cursor_y += line.line_height_px + line.space_after;
    }

    if !cur_lines.is_empty() {
        let page_index = pages.len();
        pages.push(PageLayout {
            page_index,
            lines: cur_lines,
        });
    }

    pages
}

fn ascii_latin_runs(text: &str) -> Vec<std::ops::Range<usize>> {
    let bytes = text.as_bytes();
    let mut ranges = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphanumeric() {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric()
                    || matches!(bytes[i], b'.' | b'-' | b'_' | b'/' | b':' | b'%' | b'+'))
            {
                i += 1;
            }
            // Trim trailing ASCII punctuation so sentence periods stay clean.
            let mut end = i;
            while end > start && !bytes[end - 1].is_ascii_alphanumeric() && bytes[end - 1] != b'%' {
                end -= 1;
            }
            if end > start {
                ranges.push(start..end);
            }
        } else {
            i += 1;
        }
    }
    ranges
}

fn register_font_dir(collection: &mut Collection, dir: &Path) -> Vec<LoadedFontInfo> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
                    matches!(
                        ext.to_ascii_lowercase().as_str(),
                        "ttf" | "otf" | "ttc" | "otc"
                    )
                })
        })
        .collect();
    paths.sort();

    let mut loaded = Vec::new();
    for path in paths {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let byte_len = bytes.len();
        let registered = collection.register_fonts(Blob::new(Arc::new(bytes)), None);
        let families: Vec<String> = registered
            .iter()
            .filter_map(|(id, _)| collection.family_name(*id).map(str::to_owned))
            .collect();
        loaded.push(LoadedFontInfo {
            file_name: path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            byte_len,
            registered_families: families,
        });
    }
    loaded
}

/// Discovers `assets/fonts` starting from current directory or executable ancestors.
pub fn discover_font_dir() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("assets/fonts"));
        for anc in cwd.ancestors().skip(1).take(4) {
            candidates.push(anc.join("assets/fonts"));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().skip(1).take(4) {
            candidates.push(anc.join("assets/fonts"));
        }
    }
    candidates.into_iter().find(|p| p.is_dir())
}

#[cfg(test)]
mod tests {
    use super::*;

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

            // Returning from the last page must resolve both edges to the same page.
            for page in layout.pages.iter().rev() {
                let first = page.first_anchor(&doc.spine_href);
                let last_line = page.lines.last().unwrap();
                let last =
                    ReadingAnchor::at(&doc.spine_href, last_line.block_index, last_line.byte_start);
                assert_eq!(layout.page_for_anchor(&first), page.page_index);
                assert_eq!(layout.page_for_anchor(&last), page.page_index);
            }
            eprintln!(
                "[v0.0 layout] {fixture}: pages={}, lines={}, layout={}us, approx={}KB, kinsoku_violations={kinsoku_violations}",
                layout.pages.len(),
                layout.total_lines,
                layout.layout_elapsed_us,
                layout.approx_bytes() / 1024
            );
        }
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

        // Increase font size & narrow viewport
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
}
