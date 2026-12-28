//! Convert semantic blocks to unpaginated items. A shaper lives for one block range.

mod cjk;
mod inline;
mod text;

use std::borrow::Cow;
use std::collections::HashMap;

use parley::{
    Alignment, AlignmentOptions, FontFamilyName, GenericFamily, GlyphRun, LineHeight, OverflowWrap,
    PositionedLayoutItem, StyleProperty,
};
use sepia_core::{
    BlockKind, BlockSpacing, ChapterDoc, ImageBlockData, InlineSpan, TextBlock, has_cjk,
};

use crate::fonts::FontNeeds;
use crate::model::LineGlyphs;
use crate::{
    FlowItem, LayoutEngine, LayoutParams, PositionedGlyph, PositionedGlyphRun, RawLine,
    RunColorKind,
};

struct Shaper<'a> {
    engine: &'a mut LayoutEngine,
    params: &'a LayoutParams,
    scale: f32,
    para_gap: f32,
    cjk_stack: Vec<FontFamilyName<'a>>,
    latin_stack: Vec<FontFamilyName<'a>>,
    mono_stack: Vec<FontFamilyName<'a>>,
    force_clusters: bool,
    bullet_cache: Option<(u32, Vec<PositionedGlyphRun>)>,
    emit: &'a mut dyn FnMut(FlowItem),
    simple_layout: parley::Layout<RunColorKind>,
}

// Parley accepts typed family lists directly. Resolve the same list for every
// paragraph and Latin span without formatting and reparsing a CSS declaration.
fn font_stack<'a>(
    first: &'a str,
    second: &'a str,
    fallbacks: &'a [String],
) -> Vec<FontFamilyName<'a>> {
    let second = if first == second { "" } else { second };
    [first, second]
        .into_iter()
        .chain(fallbacks.iter().map(String::as_str))
        .filter(|name| !name.is_empty())
        .map(FontFamilyName::named)
        .collect()
}

impl FontNeeds {
    fn include_text(&mut self, text: &str) {
        if (self.cjk && self.devanagari && self.symbols) || text.is_ascii() {
            return;
        }
        if !self.cjk {
            self.cjk = has_cjk(text) || text.chars().any(cjk::han);
        }
        // Reject unrelated text by UTF-8 leading byte before decoding every
        // scalar in a long CJK paragraph. The ranges only trigger loading.
        // Parley still chooses the face for each cluster.
        let bytes = text.as_bytes();
        if !self.devanagari
            && (bytes.contains(&0xe0) || bytes.contains(&0xe1) || bytes.contains(&0xea))
        {
            self.devanagari = text
                .chars()
                .any(|ch| matches!(ch as u32, 0x0900..=0x097f | 0x1cd0..=0x1cff | 0xa8e0..=0xa8ff));
        }
        if !self.symbols && (bytes.contains(&0xf0) || bytes.contains(&0xe2)) {
            self.symbols = text.chars().any(|ch| {
                matches!(ch as u32, 0x2300..=0x23ff | 0x25a0..=0x27bf | 0x2b00..=0x2bff | 0x1f000..=0x1faff)
            });
        }
    }
}

fn alt_label(alt: &str) -> &str {
    // Keep fallback shaping bounded even if the alt attribute is very large.
    &alt[..alt.floor_char_boundary(512)]
}

impl LayoutEngine {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn shape_blocks<F>(
        &mut self,
        doc: &ChapterDoc,
        block_range: std::ops::Range<usize>,
        params: &LayoutParams,
        image_sizer: &mut F,
        cached: &mut [crate::reflow::Slot],
        cancelled: &dyn Fn() -> bool,
        force_clusters: bool,
        emit: &mut dyn FnMut(FlowItem),
    ) -> Option<()>
    where
        F: FnMut(&ImageBlockData) -> Option<(u32, u32)>,
    {
        let fonts = &params.typography;
        if !self.pending_fonts.is_empty()
            || (self.system_han.is_none() && fonts.cjk_font != crate::fonts::BUNDLED_HAN)
        {
            let mut needs = FontNeeds::default();
            for block in &doc.blocks[block_range.clone()] {
                match &block.kind {
                    BlockKind::ThematicBreak => continue,
                    BlockKind::CodeBlock => {
                        needs.mono = true;
                        needs.include_text(&block.text);
                    }
                    BlockKind::Image(img) => {
                        if let Some(cap) = &img.caption {
                            needs.latin = true;
                            needs.include_text(cap);
                        }
                    }
                    _ => {
                        needs.latin = true;
                        needs.include_text(&block.text);
                        if let BlockKind::SimpleTable { rows } = &block.kind
                            && block.text.is_empty()
                        {
                            for cell in rows.iter().flatten() {
                                needs.include_text(cell);
                            }
                        }
                        for span in &block.spans {
                            match span {
                                InlineSpan::Text { style, .. } | InlineSpan::Link { style, .. } => {
                                    needs.italic |= style.italic;
                                    needs.mono |= style.code;
                                }
                                InlineSpan::InlineImage { alt, .. } => {
                                    needs.include_text(alt_label(alt))
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            self.ensure_fonts(fonts, needs);
        }

        let scale = params.scale_factor.max(0.5);
        let content_w = params.content_width_px();
        let para_gap = (params.typography.paragraph_spacing * scale).round();

        let system = [
            FontFamilyName::Generic(GenericFamily::SystemUi),
            FontFamilyName::Generic(GenericFamily::SansSerif),
        ];
        let mut cjk_stack = font_stack(&fonts.cjk_font, &fonts.latin_font, &fonts.fallback_fonts);
        let han = self.system_han.clone();
        if let Some(family) = han.as_deref() {
            cjk_stack.push(FontFamilyName::named(family));
        }
        cjk_stack.extend_from_slice(&system);
        let mut latin_stack = font_stack(&fonts.latin_font, &fonts.cjk_font, &fonts.fallback_fonts);
        latin_stack.extend_from_slice(&system);
        let mut mono_stack = font_stack(&fonts.mono_font, "", &[]);
        mono_stack.push(FontFamilyName::Generic(GenericFamily::Monospace));
        mono_stack.extend_from_slice(&cjk_stack);

        let mut shaper = Shaper {
            engine: self,
            params,
            scale,
            para_gap,
            cjk_stack,
            latin_stack,
            mono_stack,
            force_clusters,
            bullet_cache: None,
            simple_layout: parley::Layout::default(),
            emit,
        };

        let mut scratch = parley::Layout::default();
        let mut paragraphs = HashMap::new();
        let start = block_range.start;
        for (local, i) in block_range.enumerate() {
            if cancelled() {
                return None;
            }
            let block = &doc.blocks[i];
            match &block.kind {
                BlockKind::ThematicBreak => {
                    (shaper.emit)(FlowItem::Rule {
                        height_px: (20.0 * scale).round(),
                        thickness_px: (1.5 * scale).max(1.0),
                        width_px: (content_w * 0.36).clamp(60.0, content_w),
                        space_before: if i > 0 { para_gap } else { 0.0 },
                        space_after: para_gap,
                        page_break_before: block.style.page_break_before,
                    });
                }

                BlockKind::Image(img) => shaper.shape_image(block, img, i > 0, image_sizer),
                BlockKind::SimpleTable { rows } => shaper.shape_table(block, rows, i > 0),
                _ => {
                    // Identical paragraphs may share shaping, never source coordinates.
                    // Exclude fragments: the final ideograph pair uses a different rule
                    // when the semantic paragraph continues in the next block.
                    let slot = if local < cached.len()
                        && matches!(block.kind, BlockKind::Paragraph)
                        && block.base_byte_offset == 0
                        && !doc
                            .blocks
                            .get(i + 1)
                            .is_some_and(|b| b.block_index == block.block_index)
                    {
                        let owner = *paragraphs.entry(block.text.as_str()).or_insert(local);
                        let first = &doc.blocks[start + owner];
                        if first.style == block.style && first.spans == block.spans {
                            owner
                        } else {
                            local
                        }
                    } else {
                        local
                    };
                    shaper.shape_text(doc, i, image_sizer, cached.get_mut(slot), &mut scratch);
                }
            }
        }
        Some(())
    }
}

impl Shaper<'_> {
    fn shape_image<F>(
        &mut self,
        block: &TextBlock,
        img: &ImageBlockData,
        has_prev: bool,
        image_sizer: &mut F,
    ) where
        F: FnMut(&ImageBlockData) -> Option<(u32, u32)>,
    {
        let params = self.params;
        let scale = self.scale;
        let para_gap = self.para_gap;
        let content_w = params.content_width_px();
        let content_h = params.content_height_px();
        let margin_x = params.margin_x_px();
        let caption_lines = img.caption.as_ref().map(|cap| {
            self.shape_simple_lines(
                cap,
                params.typography.font_size * 0.86,
                content_w,
                Alignment::Center,
                RunColorKind::Muted,
                block.block_index,
                0,
            )
        });
        let caption_h: f32 = caption_lines.as_ref().map_or(0.0, |ls| {
            ls.iter().map(|l| l.line_height_px).sum::<f32>() + 8.0 * scale
        });
        // On short pages reserve space for a wrapped caption before sizing the figure.
        let max_img_h = (content_h - caption_h - 4.0 * scale).max(16.0);
        let (disp_w, disp_h) = fit_image_box(image_sizer(img), content_w, max_img_h, scale);
        let img_x = margin_x + ((content_w - disp_w) * 0.5).max(0.0);
        let has_caption = caption_lines.as_ref().is_some_and(|ls| !ls.is_empty());

        (self.emit)(FlowItem::Image {
            block_index: block.block_index,
            x: img_x,
            width: disp_w,
            height: disp_h,
            space_before: spacing_px(block.style.margin_top, para_gap, has_prev),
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
                    line.space_after = spacing_px(block.style.margin_bottom, para_gap, true);
                }
                (self.emit)(FlowItem::Line(line));
            }
        }
    }

    fn shape_table(&mut self, block: &TextBlock, rows: &[Vec<String>], has_prev: bool) {
        let params = self.params;
        let scale = self.scale;
        let para_gap = self.para_gap;
        let content_w = params.content_width_px();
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
                (content_w - 12.0 * scale).max(80.0),
                Alignment::Start,
                RunColorKind::Normal,
                block.block_index,
                row_start,
            );
            let lc = shaped.len();
            for (li, line) in shaped.iter_mut().enumerate() {
                line.x_offset_px = (6.0 * scale).round();
                line.is_heading = ri == 0;
                if ri == 0 && li == 0 {
                    line.space_before = spacing_px(block.style.margin_top, para_gap, has_prev);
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
                (self.emit)(FlowItem::Line(line));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn shape_simple_lines(
        &mut self,
        text: &str,
        font_size: f32,
        avail_width: f32,
        alignment: Alignment,
        brush: RunColorKind,
        block_index: u32,
        base_byte_offset: u32,
    ) -> Vec<RawLine> {
        let scale = self.scale;
        let cjk_stack = self.cjk_stack.as_slice();
        let latin_stack = self.latin_stack.as_slice();
        let family = if has_cjk(text) {
            cjk_stack
        } else {
            latin_stack
        };
        let mut builder =
            self.engine
                .layout_cx
                .ranged_builder(&mut self.engine.font_cx, text, scale, true);
        builder.push_default(family);
        builder.push_default(StyleProperty::FontSize(font_size));
        builder.push_default(StyleProperty::LineHeight(LineHeight::FontSizeRelative(
            1.45,
        )));
        builder.push_default(StyleProperty::OverflowWrap(OverflowWrap::BreakWord));
        builder.push_default(StyleProperty::Brush(brush));

        let layout = &mut self.simple_layout;
        builder.build_into(layout, text);
        layout.set_alignment(alignment, AlignmentOptions::default());
        layout.break_all_lines(Some(avail_width));

        let mut out = Vec::new();
        for line in layout.lines() {
            let metrics = line.metrics();
            let text_range = line.text_range();
            let baseline_in_line = metrics.baseline - metrics.block_min_coord;
            let mut runs = Vec::new();
            if !self.force_clusters {
                runs.reserve_exact(line.len());
                for item in line.items() {
                    if let PositionedLayoutItem::GlyphRun(glyph_run) = item
                        && let Some(run) = positioned_run(&glyph_run, metrics.baseline, 0.0)
                    {
                        runs.push(run);
                    }
                }
            }
            out.push(RawLine {
                clusters: if self.force_clusters {
                    text_clusters(&line, &[], |byte| base_byte_offset + byte as u32)
                } else {
                    Vec::new()
                },
                line_height_px: metrics.line_height,
                baseline_in_line,
                x_offset_px: 0.0,
                space_before: 0.0,
                space_after: 0.0,
                page_break_before: false,
                block_index,
                byte_start: base_byte_offset + text_range.start as u32,
                inline_offset: 0,
                byte_end: base_byte_offset + text_range.end as u32,
                is_heading: false,
                is_blockquote: false,
                is_code: false,
                table_divider_after: false,
                decorations: Vec::new(),
                images: Vec::new(),
                glyphs: LineGlyphs::Positioned(runs),
            });
        }
        out
    }

    fn shape_image_label(
        &mut self,
        alt: &str,
        rect: &parley::PositionedInlineBox,
        font_size: f32,
    ) -> Vec<PositionedGlyphRun> {
        let scale = self.scale;
        if alt.is_empty() {
            return Vec::new();
        }
        let label = alt_label(alt);
        let label_size = (font_size * 0.8).min(rect.height / (1.45 * scale));
        let lines = self.shape_simple_lines(
            label,
            label_size,
            rect.width,
            Alignment::Center,
            RunColorKind::Muted,
            0,
            0,
        );
        let mut runs = Vec::new();
        let mut top = 0.0;
        for line in lines {
            if top > 0.0 && top + line.line_height_px > rect.height {
                break;
            }
            let mut label_runs = match line.glyphs {
                LineGlyphs::Positioned(runs) => runs,
                LineGlyphs::Deferred(source) => source.positioned_runs(),
            };
            for run in &mut label_runs {
                for glyph in &mut run.glyphs {
                    glyph.y_offset += top + line.baseline_in_line;
                }
            }
            runs.extend(label_runs);
            top += line.line_height_px;
        }
        runs
    }

    fn shape_list_marker(&mut self, marker: &str, font_size: f32) -> Vec<PositionedGlyphRun> {
        if marker == "•" {
            let key = font_size.to_bits();
            if let Some((cached_key, runs)) = &self.bullet_cache
                && *cached_key == key
            {
                return runs.clone();
            }
        }
        let scale = self.scale;
        let cjk_stack = self.cjk_stack.as_slice();
        let latin_stack = self.latin_stack.as_slice();
        let family = if marker == "•" {
            cjk_stack
        } else {
            latin_stack
        };
        let mut builder =
            self.engine
                .layout_cx
                .ranged_builder(&mut self.engine.font_cx, marker, scale, true);
        builder.push_default(family);
        builder.push_default(StyleProperty::FontSize(font_size * 0.92));
        builder.push_default(StyleProperty::Brush(RunColorKind::Muted));
        let layout = &mut self.simple_layout;
        builder.build_into(layout, marker);
        layout.break_all_lines(None);

        let mut runs = Vec::new();
        if let Some(line) = layout.lines().next() {
            let shift_left = if marker == "•" {
                -(font_size * 1.1 * scale).round()
            } else {
                let gap = font_size * 0.4 * scale;
                -(line.metrics().advance + gap).round()
            };
            for item in line.items() {
                if let PositionedLayoutItem::GlyphRun(glyph_run) = item
                    && let Some(run) =
                        positioned_run(&glyph_run, line.metrics().baseline, shift_left)
                {
                    runs.push(run);
                }
            }
        }
        if marker == "•" {
            self.bullet_cache = Some((font_size.to_bits(), runs.clone()));
        }
        runs
    }
}

fn positioned_run(
    glyph_run: &GlyphRun<'_, RunColorKind>,
    baseline: f32,
    x_shift: f32,
) -> Option<PositionedGlyphRun> {
    let run = glyph_run.run();
    let glyphs: Vec<_> = glyph_run
        .positioned_glyphs()
        .map(|g| PositionedGlyph {
            id: g.id as u16,
            x: g.x + x_shift,
            y_offset: g.y - baseline,
        })
        .collect();
    if glyphs.is_empty() {
        return None;
    }
    Some(PositionedGlyphRun {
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
    })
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

fn text_clusters(
    line: &parley::Line<'_, RunColorKind>,
    shifts: &[f32],
    source: impl Fn(usize) -> u32,
) -> Vec<crate::TextCluster> {
    let mut x = line.metrics().inline_min_coord + line.metrics().offset;
    let mut glyph = 0;
    let mut result = Vec::new();
    for run in line.runs() {
        for cluster in run.visual_clusters() {
            let range = cluster.text_range();
            let start = source(range.start);
            let end = source(range.end);
            let width = cluster.advance();
            let shift = shifts.get(glyph).copied().unwrap_or_default();
            if start < end && width > 0. {
                result.push(crate::TextCluster {
                    start,
                    end,
                    x: x + shift,
                    width,
                });
            }
            x += width;
            if !shifts.is_empty() {
                glyph += cluster.glyphs().count();
            }
        }
    }
    result
}
