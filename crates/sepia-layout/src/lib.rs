use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use parley::fontique::{Blob, Collection, CollectionOptions, SourceCache};
use parley::{
    Alignment, AlignmentOptions, FontContext, FontData, FontFamily, FontStyle, FontWeight,
    IndentOptions, InlineBox, Layout, LayoutContext, LineHeight, OverflowWrap,
    PositionedLayoutItem, StyleProperty, TextWrapMode, VerticalAlign,
};
use sepia_core::{
    BlockKind, BlockSpacing, ChapterDoc, ImageBlockData, InlineSpan, ReadingAnchor, TextAlign,
    TypographyConfig, has_cjk,
};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RunColorKind {
    #[default]
    Normal,
    Muted,
    Accent,
}

#[derive(Debug, Clone)]
pub struct PositionedGlyph {
    pub id: u16,
    /// Horizontal position in physical pixels relative to line origin (`margin_x + line.x_offset_px`).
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
    pub color_kind: RunColorKind,
    pub glyphs: Vec<PositionedGlyph>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillKind {
    CodeBg,
    QuoteBar,
    Rule,
    Underline,
    LinkUnderline,
    Strikethrough,
    ImagePlaceholder,
}

#[derive(Debug, Clone, Copy)]
pub struct PageDecoration {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub kind: FillKind,
}

#[derive(Debug, Clone)]
pub struct PositionedImage {
    pub block_index: u32,
    pub byte_offset: u32,
    /// Physical X coordinate relative to page left edge.
    pub x: f32,
    /// Physical Y coordinate relative to page top edge.
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub resource_key: String,
    pub alt: String,
    /// Fallback text positioned relative to the image's top left, drawn only on decode failure.
    pub alt_runs: Vec<PositionedGlyphRun>,
    pub is_svg: bool,
    pub inline_svg: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PositionedLine {
    /// Physical Y coordinate of the top of this line box on the page.
    pub top_px: f32,
    /// Physical Y coordinate of the baseline on the page.
    pub baseline_px: f32,
    /// Physical line box height.
    pub line_height_px: f32,
    /// Horizontal offset relative to `chapter.margin_x_px` (for quotes, lists, code padding).
    pub x_offset_px: f32,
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
    pub images: Vec<PositionedImage>,
    pub decorations: Vec<PageDecoration>,
}

impl PageLayout {
    pub fn first_anchor(&self, spine_href: &str) -> ReadingAnchor {
        let line_pos = self.lines.first().map(|l| (l.block_index, l.byte_start));
        let img_pos = self.images.first().map(|i| (i.block_index, i.byte_offset));
        match (line_pos, img_pos) {
            (Some(lp), Some(ip)) => {
                let (b, o) = lp.min(ip);
                ReadingAnchor::at(spine_href, b, o)
            }
            (Some((b, o)), None) | (None, Some((b, o))) => ReadingAnchor::at(spine_href, b, o),
            (None, None) => ReadingAnchor::start_of(spine_href),
        }
    }

    pub fn first_anchor_in_doc(&self, doc: &ChapterDoc) -> ReadingAnchor {
        let base = self.first_anchor(&doc.spine_href);
        doc.anchor_at(base.block_index, base.byte_offset)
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

    /// Finds the page containing `anchor` (or the nearest preceding item if text reflowed).
    pub fn page_for_anchor(&self, anchor: &ReadingAnchor) -> usize {
        self.page_for_position(anchor.block_index, anchor.byte_offset)
    }

    /// Finds the page containing `(block_index, byte_offset)` across both lines and images.
    pub fn page_for_position(&self, block_index: u32, byte_offset: u32) -> usize {
        let target = (block_index, byte_offset);
        let mut best_page = 0usize;

        for page in &self.pages {
            for img in &page.images {
                let pos = (img.block_index, img.byte_offset);
                if pos == target {
                    return page.page_index;
                }
                if pos < target {
                    best_page = page.page_index;
                }
            }
            for line in &page.lines {
                let start = (line.block_index, line.byte_start);
                let end = (line.block_index, line.byte_end);
                if target >= start && (target < end || (start == end && target == start)) {
                    return page.page_index;
                }
                if start <= target {
                    best_page = page.page_index;
                } else if page
                    .images
                    .iter()
                    .all(|img| (img.block_index, img.byte_offset) > target)
                {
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
                + page.lines.capacity() * std::mem::size_of::<PositionedLine>()
                + page.images.capacity() * std::mem::size_of::<PositionedImage>()
                + page.decorations.capacity() * std::mem::size_of::<PageDecoration>();
            for runs in page
                .lines
                .iter()
                .map(|line| &line.runs)
                .chain(page.images.iter().map(|image| &image.alt_runs))
            {
                total += runs.capacity() * std::mem::size_of::<PositionedGlyphRun>();
                for run in runs {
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
    layout_cx: LayoutContext<RunColorKind>,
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

    /// Lays out and paginates `doc` into physical-pixel `PageLayout`s without external image probing.
    pub fn layout_chapter(&mut self, doc: &ChapterDoc, params: &LayoutParams) -> ChapterLayout {
        self.layout_chapter_with_images(doc, params, &mut |_| None)
    }

    /// Lays out and paginates `doc`, querying `image_sizer` for natural `(width, height)` pixel
    /// dimensions (header-only) of image/SVG blocks so aspect ratios fit cleanly without decoding.
    pub fn layout_chapter_with_images<F>(
        &mut self,
        doc: &ChapterDoc,
        params: &LayoutParams,
        image_sizer: &mut F,
    ) -> ChapterLayout
    where
        F: FnMut(&ImageBlockData) -> Option<(u32, u32)>,
    {
        self.layout_block_range_with_images(doc, 0..doc.blocks.len(), params, image_sizer)
    }

    /// Paginate one virtual chunk, using its neighbors in the original document
    /// to recognize continuations of split paragraphs and list items.
    pub fn layout_chunk_with_images<F>(
        &mut self,
        doc: &ChapterDoc,
        chunk_index: usize,
        params: &LayoutParams,
        image_sizer: &mut F,
    ) -> ChapterLayout
    where
        F: FnMut(&ImageBlockData) -> Option<(u32, u32)>,
    {
        let chunks = &doc.virtual_chunks;
        let range = match chunks.get(chunk_index).or_else(|| chunks.last()) {
            Some(chunk) => chunk.block_slice.clone(),
            None => 0..doc.blocks.len(),
        };
        self.layout_block_range_with_images(doc, range, params, image_sizer)
    }

    fn layout_block_range_with_images<F>(
        &mut self,
        doc: &ChapterDoc,
        block_range: std::ops::Range<usize>,
        params: &LayoutParams,
        image_sizer: &mut F,
    ) -> ChapterLayout
    where
        F: FnMut(&ImageBlockData) -> Option<(u32, u32)>,
    {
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

        let mut items: Vec<FlowItem> = Vec::new();

        for i in block_range {
            let block = &doc.blocks[i];
            let continues = doc
                .blocks
                .get(i + 1)
                .is_some_and(|next| next.block_index == block.block_index);
            let is_continuation = i > 0 && doc.blocks[i - 1].block_index == block.block_index;

            match &block.kind {
                BlockKind::ThematicBreak => {
                    items.push(FlowItem::Rule {
                        height_px: (20.0 * scale).round(),
                        thickness_px: (1.5 * scale).max(1.0),
                        width_px: (content_w * 0.36).clamp(60.0, content_w),
                        space_before: if i > 0 { para_gap } else { 0.0 },
                        space_after: para_gap,
                        page_break_before: block.style.page_break_before,
                    });
                    continue;
                }
                BlockKind::Image(img) => {
                    let caption_lines = img.caption.as_ref().map(|cap| {
                        self.shape_simple_lines(
                            cap,
                            params.typography.font_size * 0.86,
                            scale,
                            content_w,
                            Alignment::Center,
                            RunColorKind::Muted,
                            &cjk_stack,
                            &latin_stack,
                            block.block_index,
                            0,
                        )
                    });
                    let caption_h: f32 = caption_lines.as_ref().map_or(0.0, |ls| {
                        ls.iter().map(|l| l.line_height_px).sum::<f32>() + 8.0 * scale
                    });
                    let max_img_h = (content_h - caption_h - 4.0 * scale).max(80.0);
                    let (disp_w, disp_h) =
                        fit_image_box(image_sizer(img), content_w, max_img_h, scale);
                    let img_x = margin_x + ((content_w - disp_w) * 0.5).max(0.0);
                    let has_caption = caption_lines.as_ref().is_some_and(|ls| !ls.is_empty());

                    items.push(FlowItem::Image {
                        block_index: block.block_index,
                        x: img_x,
                        width: disp_w,
                        height: disp_h,
                        space_before: spacing_px(block.style.margin_top, para_gap, i > 0),
                        space_after: if has_caption {
                            (6.0 * scale).round()
                        } else {
                            spacing_px(block.style.margin_bottom, para_gap, true)
                        },
                        page_break_before: block.style.page_break_before,
                        keep_with_next_h: if has_caption { caption_h } else { 0.0 },
                        data: img.clone(),
                    });

                    if let Some(cap_lines) = caption_lines {
                        let cap_count = cap_lines.len();
                        for (ci, mut line) in cap_lines.into_iter().enumerate() {
                            if ci + 1 == cap_count {
                                line.space_after =
                                    spacing_px(block.style.margin_bottom, para_gap, true);
                            }
                            items.push(FlowItem::Line(line));
                        }
                    }
                    continue;
                }
                BlockKind::SimpleTable { rows } => {
                    let table_font = params.typography.font_size * 0.88;
                    let row_gap = (6.0 * scale).round();
                    let row_count = rows.len();
                    let mut normalized_rows = block.text.split_terminator('\n');
                    let mut row_offset = block.base_byte_offset;
                    for (ri, row) in rows.iter().enumerate() {
                        // Shape the exact source bytes. A hand-built table may only provide cells.
                        let row_text = normalized_rows
                            .next()
                            .map(Cow::Borrowed)
                            .unwrap_or_else(|| Cow::Owned(row.join(" | ")));
                        let row_start = row_offset;
                        row_offset += row_text.len() as u32 + 1; // newline between rows
                        if row_text.trim().is_empty() {
                            continue;
                        }
                        let mut shaped = self.shape_simple_lines(
                            &row_text,
                            table_font,
                            scale,
                            (content_w - 12.0 * scale).max(80.0),
                            Alignment::Start,
                            RunColorKind::Normal,
                            &cjk_stack,
                            &latin_stack,
                            block.block_index,
                            row_start,
                        );
                        let lc = shaped.len();
                        for (li, line) in shaped.iter_mut().enumerate() {
                            line.x_offset_px = (6.0 * scale).round();
                            line.is_heading = ri == 0;
                            if ri == 0 && li == 0 {
                                line.space_before =
                                    spacing_px(block.style.margin_top, para_gap, i > 0);
                                line.page_break_before = block.style.page_break_before;
                            }
                            if li + 1 == lc {
                                line.space_after = if ri + 1 == row_count {
                                    spacing_px(block.style.margin_bottom, para_gap, true)
                                } else {
                                    row_gap
                                };
                                line.table_divider_after = ri + 1 < row_count;
                            }
                        }
                        for line in shaped {
                            items.push(FlowItem::Line(line));
                        }
                    }
                    continue;
                }
                _ => {}
            }

            let is_heading = matches!(block.kind, BlockKind::Heading(_));
            let is_blockquote = matches!(block.kind, BlockKind::BlockQuote);
            let is_code = matches!(block.kind, BlockKind::CodeBlock);
            let block_cjk = has_cjk(&block.text);

            let base_font_size = match block.kind {
                BlockKind::Heading(1) => params.typography.font_size * 1.38,
                BlockKind::Heading(2) => params.typography.font_size * 1.24,
                BlockKind::Heading(3) => params.typography.font_size * 1.14,
                BlockKind::Heading(_) => params.typography.font_size * 1.06,
                BlockKind::CodeBlock => params.typography.font_size * 0.88,
                BlockKind::BlockQuote => params.typography.font_size * 0.96,
                _ => params.typography.font_size,
            };
            let font_size = (base_font_size * block.style.relative_scale).clamp(11.0, 48.0);

            let weight = if is_heading {
                FontWeight::BOLD
            } else {
                FontWeight::NORMAL
            };
            let line_height = if is_heading {
                LineHeight::FontSizeRelative(1.4)
            } else if is_code {
                LineHeight::FontSizeRelative(1.45)
            } else {
                LineHeight::FontSizeRelative(params.typography.line_height_ratio)
            };

            let (x_offset_px, avail_width) = match block.kind {
                BlockKind::BlockQuote => {
                    let inset = (params.typography.font_size * 1.35 * scale).round();
                    (
                        inset,
                        (content_w - inset - (8.0 * scale).round()).max(100.0),
                    )
                }
                BlockKind::ListItem { depth, .. } => {
                    let inset =
                        (params.typography.font_size * 1.45 * (depth as f32 + 1.0) * scale).round();
                    let clamped = inset.min(content_w * 0.45);
                    (clamped, (content_w - clamped).max(100.0))
                }
                BlockKind::CodeBlock => {
                    let pad = (10.0 * scale).round();
                    (pad, (content_w - pad * 2.0).max(100.0))
                }
                _ => (0.0, content_w),
            };

            let default_family = if is_code {
                mono_stack.as_str()
            } else if block_cjk {
                cjk_stack.as_str()
            } else {
                latin_stack.as_str()
            };

            let default_brush = if is_blockquote {
                RunColorKind::Muted
            } else {
                RunColorKind::Normal
            };

            let mut inline = InlineText::new(&block.text, &block.spans);
            let text = inline.text.as_ref();
            let mut builder = self
                .layout_cx
                .ranged_builder(&mut self.font_cx, text, scale, true);
            builder.push_default(StyleProperty::FontFamily(FontFamily::Source(
                Cow::Borrowed(default_family),
            )));
            builder.push_default(StyleProperty::FontSize(font_size));
            builder.push_default(StyleProperty::FontWeight(weight));
            builder.push_default(StyleProperty::LineHeight(line_height));
            builder.push_default(StyleProperty::OverflowWrap(OverflowWrap::BreakWord));
            builder.push_default(StyleProperty::Brush(default_brush));

            let indent_px = if block.style.first_line_indent {
                (params.typography.first_line_indent_em * font_size * scale).round()
            } else {
                0.0
            };
            for (id, image) in inline.images.iter().enumerate() {
                let em = font_size * scale;
                let max_w = if image.layout_offset == 0 {
                    (avail_width - indent_px).max(16.0)
                } else {
                    avail_width
                };
                let max_h = (content_h - em).max(16.0);
                let (width, height) = match image_sizer(&image.data) {
                    Some((w, h)) if w > 0 && h > 0 => {
                        fit_image_box(Some((w, h)), max_w, max_h, scale)
                    }
                    _ => {
                        let label_width = image.data.alt.chars().count().max(1) as f32 * em;
                        let rows = (label_width / max_w).ceil();
                        (label_width.min(max_w), (rows * 1.2 * em).min(max_h))
                    }
                };
                builder.push_inline_box(InlineBox {
                    id: id as u64,
                    index: image.layout_offset,
                    width,
                    height,
                    baseline: None,
                    vertical_align: VerticalAlign::BASELINE,
                });
            }

            // In CJK paragraphs, style contiguous ASCII/Latin runs with the Latin serif font
            // while keeping fullwidth Chinese punctuation in the CJK reading font.
            if block_cjk && !is_code {
                for range in ascii_latin_runs(text) {
                    builder.push(
                        StyleProperty::FontFamily(FontFamily::Source(Cow::Borrowed(
                            latin_stack.as_str(),
                        ))),
                        range,
                    );
                }
            }

            // Apply semantic inline spans (bold, italic, underline, strikethrough, code, sup/sub, links).
            for span in &block.spans {
                let (byte_range, style, is_link) = match span {
                    InlineSpan::Text { byte_range, style } => (byte_range, style, false),
                    InlineSpan::Link {
                        byte_range, style, ..
                    } => (byte_range, style, true),
                    InlineSpan::InlineImage { .. } | InlineSpan::LineBreak { .. } => continue,
                };
                let range = clamp_range(byte_range, &block.text);
                if !range.is_empty() {
                    push_inline_style(
                        &mut builder,
                        inline.layout_range(range),
                        *style,
                        font_size,
                        &mono_stack,
                        is_link,
                    );
                }
            }

            if !is_code {
                // Keep Chinese dash pairs attached to the preceding character without mutating text.
                for (dash, _) in text.match_indices('—') {
                    let Some((start, previous)) = text[..dash].char_indices().next_back() else {
                        continue;
                    };
                    if has_cjk(&text[start..dash]) || (block_cjk && matches!(previous, '”' | '’'))
                    {
                        let last_dash = if text[dash..].starts_with("——") {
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

            let mut layout: Layout<RunColorKind> = builder.build(text);
            if indent_px > 0.0 {
                layout.set_text_indent(indent_px, IndentOptions::default());
            }

            let alignment = match block.style.align {
                TextAlign::Center => Alignment::Center,
                TextAlign::End => Alignment::End,
                // CJK-aware justification lands in v0.2 (SEPIA-20); Start keeps lines crisp in v0.1.
                TextAlign::Start | TextAlign::Justify => Alignment::Start,
            };
            layout.set_alignment(alignment, AlignmentOptions::default());
            layout.break_all_lines(Some(avail_width));

            let marker_runs = if !is_continuation
                && let BlockKind::ListItem { ordered, index, .. } = block.kind
            {
                let marker = if ordered {
                    format!("{index}.")
                } else {
                    "•".to_string()
                };
                self.shape_list_marker(&marker, font_size, scale, &latin_stack, &cjk_stack)
            } else {
                Vec::new()
            };

            let line_count = layout.len();
            let space_before = if is_continuation {
                0.0
            } else if is_heading && i > 0 {
                (para_gap * 1.4).round()
            } else if i > 0 && block.style.margin_top == BlockSpacing::Large {
                (para_gap * 1.6).round()
            } else {
                0.0
            };
            let space_after = if continues {
                0.0
            } else if is_heading {
                (para_gap * 0.9).round()
            } else {
                match block.style.margin_bottom {
                    BlockSpacing::None => (para_gap * 0.35).round(),
                    BlockSpacing::Normal => para_gap,
                    BlockSpacing::Large => (para_gap * 1.6).round(),
                }
            };

            for (line_idx, line) in layout.lines().enumerate() {
                let metrics = line.metrics();
                let text_range = line.text_range();
                if continues && text_range.start == text.len() && text_range.is_empty() {
                    continue;
                }
                let baseline_in_line = metrics.baseline - metrics.block_min_coord;
                let mut runs = Vec::new();
                let mut images = Vec::new();
                let mut line_decorations = Vec::new();

                if line_idx == 0 && !marker_runs.is_empty() {
                    runs.extend(marker_runs.clone());
                }

                for item in line.items() {
                    if let PositionedLayoutItem::InlineBox(rect) = item {
                        let image = &mut inline.images[rect.id as usize];
                        let alt_runs = self.shape_image_label(
                            &image.data.alt,
                            &rect,
                            font_size,
                            scale,
                            &cjk_stack,
                            &latin_stack,
                        );
                        images.push(PositionedImage {
                            block_index: block.block_index,
                            byte_offset: block.base_byte_offset + image.source_offset as u32,
                            x: margin_x + x_offset_px + rect.x,
                            y: rect.y - metrics.block_min_coord,
                            width: rect.width,
                            height: rect.height,
                            resource_key: std::mem::take(&mut image.data.resource_key),
                            alt: std::mem::take(&mut image.data.alt),
                            is_svg: image.data.is_svg,
                            inline_svg: None,
                            alt_runs,
                        });
                    } else if let PositionedLayoutItem::GlyphRun(glyph_run) = item {
                        let run = glyph_run.run();
                        let style = glyph_run.style();
                        let font_data = run.font().clone();
                        let font_size_px = run.font_size();
                        let normalized_coords: Vec<i16> = run
                            .normalized_coords()
                            .iter()
                            .map(|c| c.to_bits())
                            .collect();
                        let baseline_shift = glyph_run.baseline() - metrics.baseline;

                        let glyphs: Vec<PositionedGlyph> = glyph_run
                            .positioned_glyphs()
                            .map(|g| PositionedGlyph {
                                id: g.id as u16,
                                x: g.x,
                                y_offset: g.y - metrics.baseline,
                            })
                            .collect();

                        if !glyphs.is_empty() {
                            let run_x0 = glyph_run.offset();
                            let run_w = glyph_run.advance();
                            if style.underline.is_some() && run_w > 0.5 {
                                line_decorations.push(LineDeco {
                                    x: run_x0,
                                    y_from_baseline: baseline_shift
                                        + (font_size_px * 0.14).max(1.5),
                                    width: run_w,
                                    height: (1.0 * scale).max(1.0),
                                    kind: if style.brush == RunColorKind::Accent {
                                        FillKind::LinkUnderline
                                    } else {
                                        FillKind::Underline
                                    },
                                });
                            }
                            if style.strikethrough.is_some() && run_w > 0.5 {
                                line_decorations.push(LineDeco {
                                    x: run_x0,
                                    y_from_baseline: baseline_shift - font_size_px * 0.28,
                                    width: run_w,
                                    height: (1.0 * scale).max(1.0),
                                    kind: FillKind::Strikethrough,
                                });
                            }

                            runs.push(PositionedGlyphRun {
                                font_data,
                                font_size_px,
                                normalized_coords,
                                embolden: run.synthesis().embolden(),
                                color_kind: style.brush,
                                glyphs,
                            });
                        }
                    }
                }

                items.push(FlowItem::Line(RawLine {
                    line_height_px: metrics.line_height,
                    baseline_in_line,
                    x_offset_px,
                    space_before: if line_idx == 0 { space_before } else { 0.0 },
                    space_after: if line_idx + 1 == line_count {
                        space_after
                    } else {
                        0.0
                    },
                    page_break_before: line_idx == 0
                        && !is_continuation
                        && block.style.page_break_before,
                    block_index: block.block_index,
                    byte_start: block.base_byte_offset + inline.source_offset(text_range.start),
                    byte_end: block.base_byte_offset + inline.source_offset(text_range.end),
                    is_heading,
                    is_blockquote,
                    is_code,
                    table_divider_after: false,
                    decorations: line_decorations,
                    images,
                    runs,
                }));
            }
        }

        let total_lines = items
            .iter()
            .filter(|it| matches!(it, FlowItem::Line(_)))
            .count();
        let pages = paginate_items(items, margin_x, margin_y, content_w, content_h, scale);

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

    #[allow(clippy::too_many_arguments)]
    fn shape_simple_lines(
        &mut self,
        text: &str,
        font_size: f32,
        scale: f32,
        avail_width: f32,
        alignment: Alignment,
        brush: RunColorKind,
        cjk_stack: &str,
        latin_stack: &str,
        block_index: u32,
        base_byte_offset: u32,
    ) -> Vec<RawLine> {
        let family = if has_cjk(text) {
            cjk_stack
        } else {
            latin_stack
        };
        let mut builder = self
            .layout_cx
            .ranged_builder(&mut self.font_cx, text, scale, true);
        builder.push_default(StyleProperty::FontFamily(FontFamily::Source(
            Cow::Borrowed(family),
        )));
        builder.push_default(StyleProperty::FontSize(font_size));
        builder.push_default(StyleProperty::LineHeight(LineHeight::FontSizeRelative(
            1.45,
        )));
        builder.push_default(StyleProperty::OverflowWrap(OverflowWrap::BreakWord));
        builder.push_default(StyleProperty::Brush(brush));

        let mut layout = builder.build(text);
        layout.set_alignment(alignment, AlignmentOptions::default());
        layout.break_all_lines(Some(avail_width));

        let mut out = Vec::new();
        for line in layout.lines() {
            let metrics = line.metrics();
            let text_range = line.text_range();
            let baseline_in_line = metrics.baseline - metrics.block_min_coord;
            let mut runs = Vec::new();
            for item in line.items() {
                if let PositionedLayoutItem::GlyphRun(glyph_run) = item {
                    let run = glyph_run.run();
                    let glyphs: Vec<PositionedGlyph> = glyph_run
                        .positioned_glyphs()
                        .map(|g| PositionedGlyph {
                            id: g.id as u16,
                            x: g.x,
                            y_offset: g.y - metrics.baseline,
                        })
                        .collect();
                    if !glyphs.is_empty() {
                        runs.push(PositionedGlyphRun {
                            font_data: run.font().clone(),
                            font_size_px: run.font_size(),
                            normalized_coords: run
                                .normalized_coords()
                                .iter()
                                .map(|c| c.to_bits())
                                .collect(),
                            embolden: run.synthesis().embolden(),
                            color_kind: glyph_run.style().brush,
                            glyphs,
                        });
                    }
                }
            }
            out.push(RawLine {
                line_height_px: metrics.line_height,
                baseline_in_line,
                x_offset_px: 0.0,
                space_before: 0.0,
                space_after: 0.0,
                page_break_before: false,
                block_index,
                byte_start: base_byte_offset + text_range.start as u32,
                byte_end: base_byte_offset + text_range.end as u32,
                is_heading: false,
                is_blockquote: false,
                is_code: false,
                table_divider_after: false,
                decorations: Vec::new(),
                images: Vec::new(),
                runs,
            });
        }
        out
    }

    fn shape_image_label(
        &mut self,
        alt: &str,
        rect: &parley::PositionedInlineBox,
        font_size: f32,
        scale: f32,
        cjk_stack: &str,
        latin_stack: &str,
    ) -> Vec<PositionedGlyphRun> {
        if alt.is_empty() {
            return Vec::new();
        }
        // Keep fallback shaping bounded even if the alt attribute is very large.
        let label = &alt[..alt.floor_char_boundary(512)];
        let label_size = (font_size * 0.8).min(rect.height / (1.45 * scale));
        let lines = self.shape_simple_lines(
            label,
            label_size,
            scale,
            rect.width,
            Alignment::Center,
            RunColorKind::Muted,
            cjk_stack,
            latin_stack,
            0,
            0,
        );
        let mut runs = Vec::new();
        let mut top = 0.0;
        for mut line in lines {
            if top > 0.0 && top + line.line_height_px > rect.height {
                break;
            }
            for run in &mut line.runs {
                for glyph in &mut run.glyphs {
                    glyph.y_offset += top + line.baseline_in_line;
                }
            }
            runs.extend(line.runs);
            top += line.line_height_px;
        }
        runs
    }

    fn shape_list_marker(
        &mut self,
        marker: &str,
        font_size: f32,
        scale: f32,
        latin_stack: &str,
        cjk_stack: &str,
    ) -> Vec<PositionedGlyphRun> {
        let family = if marker == "•" {
            cjk_stack
        } else {
            latin_stack
        };
        let mut builder = self
            .layout_cx
            .ranged_builder(&mut self.font_cx, marker, scale, true);
        builder.push_default(StyleProperty::FontFamily(FontFamily::Source(
            Cow::Borrowed(family),
        )));
        builder.push_default(StyleProperty::FontSize(font_size * 0.92));
        builder.push_default(StyleProperty::Brush(RunColorKind::Muted));
        let mut layout = builder.build(marker);
        layout.break_all_lines(None);

        let shift_left = -(font_size * 1.1 * scale).round();
        let mut runs = Vec::new();
        if let Some(line) = layout.lines().next() {
            for item in line.items() {
                if let PositionedLayoutItem::GlyphRun(glyph_run) = item {
                    let run = glyph_run.run();
                    let glyphs: Vec<PositionedGlyph> = glyph_run
                        .positioned_glyphs()
                        .map(|g| PositionedGlyph {
                            id: g.id as u16,
                            x: g.x + shift_left,
                            y_offset: g.y - line.metrics().baseline,
                        })
                        .collect();
                    if !glyphs.is_empty() {
                        runs.push(PositionedGlyphRun {
                            font_data: run.font().clone(),
                            font_size_px: run.font_size(),
                            normalized_coords: run
                                .normalized_coords()
                                .iter()
                                .map(|c| c.to_bits())
                                .collect(),
                            embolden: run.synthesis().embolden(),
                            color_kind: RunColorKind::Muted,
                            glyphs,
                        });
                    }
                }
            }
        }
        runs
    }
}

const OBJECT_MARKER: char = '\u{FFFC}';

struct InlineImage {
    source_offset: usize,
    layout_offset: usize,
    data: ImageBlockData,
}

/// Parley needs one object replacement character per inline box. Keep these markers
/// out of the normalized chapter text, since saved anchors index that text directly.
struct InlineText<'a> {
    text: Cow<'a, str>,
    images: Vec<InlineImage>,
}

impl<'a> InlineText<'a> {
    fn new(source: &'a str, spans: &[InlineSpan]) -> Self {
        let mut images = Vec::new();
        for span in spans {
            if let InlineSpan::InlineImage {
                resource_key,
                alt,
                byte_offset,
            } = span
            {
                let source_offset = source.floor_char_boundary(*byte_offset as usize);
                images.push(InlineImage {
                    source_offset,
                    layout_offset: 0,
                    data: ImageBlockData {
                        resource_key: resource_key.clone(),
                        alt: alt.clone(),
                        caption: None,
                        is_svg: resource_key.to_ascii_lowercase().ends_with(".svg"),
                        inline_svg: None,
                    },
                });
            }
        }
        if images.is_empty() {
            return Self {
                text: Cow::Borrowed(source),
                images,
            };
        }
        images.sort_by_key(|img| img.source_offset);
        let mut text =
            String::with_capacity(source.len() + images.len() * OBJECT_MARKER.len_utf8());
        let mut cursor = 0;
        for image in &mut images {
            text.push_str(&source[cursor..image.source_offset]);
            image.layout_offset = text.len();
            text.push(OBJECT_MARKER);
            cursor = image.source_offset;
        }
        text.push_str(&source[cursor..]);
        Self {
            text: Cow::Owned(text),
            images,
        }
    }

    fn layout_range(&self, range: std::ops::Range<usize>) -> std::ops::Range<usize> {
        let before_start = self
            .images
            .partition_point(|img| img.source_offset <= range.start);
        let before_end = self
            .images
            .partition_point(|img| img.source_offset < range.end);
        let marker_len = OBJECT_MARKER.len_utf8();
        (range.start + before_start * marker_len)..(range.end + before_end * marker_len)
    }

    fn source_offset(&self, offset: usize) -> u32 {
        let count = self
            .images
            .partition_point(|img| img.layout_offset < offset);
        (offset - count * OBJECT_MARKER.len_utf8()) as u32
    }
}

fn push_inline_style<'a>(
    builder: &mut parley::RangedBuilder<'a, RunColorKind>,
    range: std::ops::Range<usize>,
    style: sepia_core::InlineStyle,
    base_font_size: f32,
    mono_stack: &'a str,
    is_link: bool,
) {
    if style.bold {
        builder.push(StyleProperty::FontWeight(FontWeight::BOLD), range.clone());
    }
    if style.italic {
        builder.push(StyleProperty::FontStyle(FontStyle::Italic), range.clone());
    }
    if style.underline || is_link {
        builder.push(StyleProperty::Underline(true), range.clone());
    }
    if style.strikethrough {
        builder.push(StyleProperty::Strikethrough(true), range.clone());
    }
    if style.code {
        builder.push(
            StyleProperty::FontFamily(FontFamily::Source(Cow::Borrowed(mono_stack))),
            range.clone(),
        );
        builder.push(StyleProperty::FontSize(base_font_size * 0.9), range.clone());
    } else if style.superscript || style.subscript {
        builder.push(
            StyleProperty::FontSize((base_font_size * 0.72).max(10.0)),
            range.clone(),
        );
        let valign = if style.superscript {
            VerticalAlign::SUPER
        } else {
            VerticalAlign::SUB
        };
        builder.push(StyleProperty::VerticalAlign(valign), range.clone());
    } else if style.scale_pct != 100 {
        builder.push(
            StyleProperty::FontSize((base_font_size * style.relative_scale()).clamp(10.0, 48.0)),
            range.clone(),
        );
    }
    if is_link {
        builder.push(StyleProperty::Brush(RunColorKind::Accent), range);
    }
}

fn clamp_range(range: &std::ops::Range<u32>, text: &str) -> std::ops::Range<usize> {
    let mut s = (range.start as usize).min(text.len());
    let mut e = (range.end as usize).min(text.len());
    while s > 0 && !text.is_char_boundary(s) {
        s -= 1;
    }
    while e > s && !text.is_char_boundary(e) {
        e -= 1;
    }
    s..e
}

fn spacing_px(spacing: BlockSpacing, para_gap: f32, has_prev: bool) -> f32 {
    if !has_prev {
        return 0.0;
    }
    match spacing {
        BlockSpacing::None => 0.0,
        BlockSpacing::Normal => para_gap,
        BlockSpacing::Large => (para_gap * 1.6).round(),
    }
}

fn fit_image_box(natural: Option<(u32, u32)>, max_w: f32, max_h: f32, scale: f32) -> (f32, f32) {
    let Some((nw, nh)) = natural.filter(|&(w, h)| w > 0 && h > 0) else {
        return (
            (max_w * 0.65).clamp(120.0, max_w).round(),
            (160.0 * scale).min(max_h).round(),
        );
    };
    let nw = nw as f32;
    let nh = nh as f32;
    // Allow small crisp icons/covers to scale gently up to logical DPI, while capping strictly to column box.
    let target_w = (nw * scale).min(max_w);
    let target_h = (nh * scale).min(max_h);
    let ratio = (target_w / nw)
        .min(target_h / nh)
        .min(max_w / nw)
        .min(max_h / nh);
    let w = (nw * ratio).round().clamp(16.0, max_w);
    let h = (nh * ratio).round().clamp(16.0, max_h);
    (w, h)
}

struct LineDeco {
    x: f32,
    y_from_baseline: f32,
    width: f32,
    height: f32,
    kind: FillKind,
}

struct RawLine {
    line_height_px: f32,
    baseline_in_line: f32,
    x_offset_px: f32,
    space_before: f32,
    space_after: f32,
    page_break_before: bool,
    block_index: u32,
    byte_start: u32,
    byte_end: u32,
    is_heading: bool,
    is_blockquote: bool,
    is_code: bool,
    table_divider_after: bool,
    decorations: Vec<LineDeco>,
    images: Vec<PositionedImage>,
    runs: Vec<PositionedGlyphRun>,
}

enum FlowItem {
    Line(RawLine),
    Image {
        block_index: u32,
        x: f32,
        width: f32,
        height: f32,
        space_before: f32,
        space_after: f32,
        page_break_before: bool,
        keep_with_next_h: f32,
        data: ImageBlockData,
    },
    Rule {
        height_px: f32,
        thickness_px: f32,
        width_px: f32,
        space_before: f32,
        space_after: f32,
        page_break_before: bool,
    },
}

fn paginate_items(
    items: Vec<FlowItem>,
    margin_x: f32,
    margin_y: f32,
    content_w: f32,
    content_h: f32,
    scale: f32,
) -> Vec<PageLayout> {
    if items.is_empty() {
        return vec![PageLayout {
            page_index: 0,
            lines: Vec::new(),
            images: Vec::new(),
            decorations: Vec::new(),
        }];
    }

    let max_y = margin_y + content_h;
    let mut pages: Vec<PageLayout> = Vec::new();
    let mut cur_lines: Vec<PositionedLine> = Vec::new();
    let mut cur_images: Vec<PositionedImage> = Vec::new();
    let mut cur_decos: Vec<PageDecoration> = Vec::new();
    let mut cursor_y = margin_y;

    let flush_page = |pages: &mut Vec<PageLayout>,
                      cur_lines: &mut Vec<PositionedLine>,
                      cur_images: &mut Vec<PositionedImage>,
                      cur_decos: &mut Vec<PageDecoration>,
                      cursor_y: &mut f32| {
        let page_index = pages.len();
        pages.push(PageLayout {
            page_index,
            lines: std::mem::take(cur_lines),
            images: std::mem::take(cur_images),
            decorations: std::mem::take(cur_decos),
        });
        *cursor_y = margin_y;
    };

    let mut iter = items.into_iter().peekable();
    while let Some(item) = iter.next() {
        let page_non_empty =
            !cur_lines.is_empty() || !cur_images.is_empty() || !cur_decos.is_empty();
        match item {
            FlowItem::Rule {
                height_px,
                thickness_px,
                width_px,
                space_before,
                space_after,
                page_break_before,
            } => {
                let top_gap = if page_non_empty { space_before } else { 0.0 };
                if page_non_empty && (page_break_before || cursor_y + top_gap + height_px > max_y) {
                    flush_page(
                        &mut pages,
                        &mut cur_lines,
                        &mut cur_images,
                        &mut cur_decos,
                        &mut cursor_y,
                    );
                } else {
                    cursor_y += top_gap;
                }
                let rule_y = cursor_y + (height_px - thickness_px) * 0.5;
                let rule_x = margin_x + (content_w - width_px) * 0.5;
                cur_decos.push(PageDecoration {
                    x: rule_x,
                    y: rule_y,
                    width: width_px,
                    height: thickness_px,
                    kind: FillKind::Rule,
                });
                cursor_y += height_px + space_after;
            }
            FlowItem::Image {
                block_index,
                x,
                width,
                height,
                space_before,
                space_after,
                page_break_before,
                keep_with_next_h,
                data,
            } => {
                let top_gap = if page_non_empty { space_before } else { 0.0 };
                let needed = cursor_y + top_gap + height + keep_with_next_h;
                if page_non_empty && (page_break_before || needed > max_y) {
                    flush_page(
                        &mut pages,
                        &mut cur_lines,
                        &mut cur_images,
                        &mut cur_decos,
                        &mut cursor_y,
                    );
                } else {
                    cursor_y += top_gap;
                }
                cur_images.push(PositionedImage {
                    block_index,
                    byte_offset: 0,
                    x,
                    y: cursor_y,
                    width,
                    height,
                    resource_key: data.resource_key,
                    alt: data.alt,
                    alt_runs: Vec::new(),
                    is_svg: data.is_svg,
                    inline_svg: data.inline_svg,
                });
                cursor_y += height + space_after;
            }
            FlowItem::Line(line) => {
                let top_gap = if page_non_empty {
                    line.space_before
                } else {
                    0.0
                };
                let keep_with_next_h = if line.is_heading {
                    match iter.peek() {
                        Some(FlowItem::Line(next)) => line.space_after + next.line_height_px,
                        Some(FlowItem::Image { height, .. }) => line.space_after + *height,
                        _ => 0.0,
                    }
                } else {
                    0.0
                };
                let needed_bottom = cursor_y + top_gap + line.line_height_px + keep_with_next_h;
                if page_non_empty && (line.page_break_before || needed_bottom > max_y) {
                    flush_page(
                        &mut pages,
                        &mut cur_lines,
                        &mut cur_images,
                        &mut cur_decos,
                        &mut cursor_y,
                    );
                } else {
                    cursor_y += top_gap;
                }

                let top_px = cursor_y;
                let baseline_px = top_px + line.baseline_in_line;
                for mut image in line.images {
                    image.y += top_px;
                    cur_images.push(image);
                }

                if line.is_code {
                    cur_decos.push(PageDecoration {
                        x: margin_x,
                        y: top_px,
                        width: content_w,
                        height: line.line_height_px + 1.0,
                        kind: FillKind::CodeBg,
                    });
                }
                if line.is_blockquote {
                    cur_decos.push(PageDecoration {
                        x: margin_x + (6.0 * scale).round(),
                        y: top_px,
                        width: (3.0 * scale).max(2.0),
                        height: line.line_height_px + 1.0,
                        kind: FillKind::QuoteBar,
                    });
                }
                for deco in line.decorations {
                    cur_decos.push(PageDecoration {
                        x: margin_x + line.x_offset_px + deco.x,
                        y: baseline_px + deco.y_from_baseline,
                        width: deco.width,
                        height: deco.height,
                        kind: deco.kind,
                    });
                }
                if line.table_divider_after {
                    cur_decos.push(PageDecoration {
                        x: margin_x,
                        y: top_px + line.line_height_px + (line.space_after * 0.5),
                        width: content_w,
                        height: (1.0 * scale).max(1.0),
                        kind: FillKind::Rule,
                    });
                }

                cur_lines.push(PositionedLine {
                    top_px,
                    baseline_px,
                    line_height_px: line.line_height_px,
                    x_offset_px: line.x_offset_px,
                    block_index: line.block_index,
                    byte_start: line.byte_start,
                    byte_end: line.byte_end,
                    is_heading: line.is_heading,
                    runs: line.runs,
                });
                cursor_y += line.line_height_px + line.space_after;
            }
        }
    }

    if !cur_lines.is_empty() || !cur_images.is_empty() || !cur_decos.is_empty() || pages.is_empty()
    {
        flush_page(
            &mut pages,
            &mut cur_lines,
            &mut cur_images,
            &mut cur_decos,
            &mut cursor_y,
        );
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
    use sepia_core::{BlockStyle, InlineStyle, TextBlock};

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
        let mut block =
            TextBlock::plain(0, BlockKind::Paragraph, "x23".into(), BlockStyle::default());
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
}
