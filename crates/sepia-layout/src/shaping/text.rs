use std::sync::Arc;

use parley::{
    Alignment, AlignmentOptions, FontWeight, IndentOptions, InlineBox, Layout, LineHeight,
    OverflowWrap, PositionedLayoutItem, StyleProperty, VerticalAlign,
};
use sepia_core::{
    BlockKind, BlockSpacing, ChapterDoc, ImageBlockData, InlineSpan, TextAlign, has_cjk,
};

use super::{Shaper, cjk, fit_image_box, inline::InlineText, positioned_run};
use crate::model::LineGlyphs;
use crate::reflow::{DeferredLine, Shaped};
use crate::{FillKind, FlowItem, LineDeco, PositionedImage, RawLine, RunColorKind};

impl Shaper<'_> {
    pub(super) fn shape_text<F>(
        &mut self,
        doc: &ChapterDoc,
        i: usize,
        image_sizer: &mut F,
        cached: Option<&mut crate::reflow::Slot>,
        scratch: &mut Layout<RunColorKind>,
    ) where
        F: FnMut(&ImageBlockData) -> Option<(u32, u32)>,
    {
        let params = self.params;
        let scale = self.scale;
        let para_gap = self.para_gap;
        let content_w = params.content_width_px();
        let content_h = params.content_height_px();
        let margin_x = params.margin_x_px();
        let block = &doc.blocks[i];
        let continues = doc
            .blocks
            .get(i + 1)
            .is_some_and(|next| next.block_index == block.block_index);
        let is_continuation = i > 0 && doc.blocks[i - 1].block_index == block.block_index;

        let is_heading = matches!(block.kind, BlockKind::Heading(_));
        let is_blockquote = matches!(block.kind, BlockKind::BlockQuote);
        let is_code = matches!(block.kind, BlockKind::CodeBlock);
        // The short script probe can miss Han text after a long URL.
        let block_cjk =
            has_cjk(&block.text) || (!block.text.is_ascii() && block.text.chars().any(cjk::han));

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
        // A constant baseline adjustment only works for uniform font sizes.
        // Let Parley resolve the actual line metrics for mixed-size runs.
        let mut inline = InlineText::new(&block.text, &block.spans);
        let variable_size = block.spans.iter().any(|span| match span {
            InlineSpan::Text { style, .. } | InlineSpan::Link { style, .. } => {
                style.scale_pct != 100 || style.code || style.superscript || style.subscript
            }
            _ => false,
        });
        let ratio = params.typography.line_height_ratio;
        const REFERENCE: f32 = 1.65;
        let (leading, extra) = if is_heading {
            (1.4, 0.0)
        } else if is_code {
            (1.45, 0.0)
        } else if variable_size || !inline.images.is_empty() {
            (ratio, 0.0)
        } else {
            (REFERENCE, (ratio - REFERENCE) * font_size * scale)
        };
        let line_height = LineHeight::FontSizeRelative(leading);

        let (x_offset_px, avail_width) = match block.kind {
            BlockKind::BlockQuote => {
                let inset = (params.typography.font_size * 1.35 * scale).round();
                (
                    inset,
                    (content_w - inset - (8.0 * scale).round()).max(100.0),
                )
            }
            BlockKind::ListItem {
                ordered,
                index,
                depth,
            } => {
                let base_em = if ordered {
                    match index {
                        0..=99 => 1.85,
                        100..=999 => 2.45,
                        _ => 3.05,
                    }
                } else {
                    1.45
                };
                let inset =
                    (params.typography.font_size * (base_em + 1.45 * depth as f32) * scale).round();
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
            self.mono_stack.as_slice()
        } else if block_cjk {
            self.cjk_stack.as_slice()
        } else {
            self.latin_stack.as_slice()
        };

        let default_brush = if is_blockquote {
            RunColorKind::Muted
        } else {
            RunColorKind::Normal
        };

        let text = inline.text.as_ref();
        // Inline image dimensions depend on both viewport axes. Refit these
        // paragraphs even when the surrounding text can reuse its lines.
        let justify_cjk = block.style.align == TextAlign::Justify && block_cjk && !is_code;
        let mut shape = |layout: &mut Layout<RunColorKind>| {
            #[cfg(test)]
            {
                self.engine.text_passes.shaped += 1;
            }
            let mut builder =
                self.engine
                    .layout_cx
                    .ranged_builder(&mut self.engine.font_cx, text, scale, true);
            builder.push_default(default_family);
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

            inline.apply_styles(
                &mut builder,
                block,
                font_size,
                block_cjk,
                &self.latin_stack,
                &self.mono_stack,
            );
            if block_cjk && !is_code {
                let paragraph_end = !continues && matches!(block.kind, BlockKind::Paragraph);
                cjk::apply_boundaries(&mut builder, text, font_size, paragraph_end);
            }

            builder.build_into(layout, text);
            if indent_px > 0.0 {
                layout.set_text_indent(indent_px, IndentOptions::default());
            }

            let alignment = match block.style.align {
                TextAlign::Center => Alignment::Center,
                TextAlign::Left => Alignment::Left,
                TextAlign::Right => Alignment::Right,
                TextAlign::End => Alignment::End,
                TextAlign::Justify if !justify_cjk && !is_code => Alignment::Justify,
                TextAlign::Start | TextAlign::Justify => Alignment::Start,
            };
            layout.set_alignment(alignment, AlignmentOptions::default());
        };
        let mut deferred = None;
        let layout = if let Some(slot) = cached.filter(|_| inline.images.is_empty()) {
            if slot.as_ref().is_some_and(|old| old.leading != leading) {
                *slot = None;
            }
            let paragraph = slot.get_or_insert_with(|| {
                let mut layout = Layout::default();
                shape(&mut layout);
                Arc::new(Shaped {
                    leading,
                    layout,
                    justification: justify_cjk.then(|| (Box::from(text), font_size * scale)),
                })
            });
            if paragraph.layout.layout_max_advance() != avail_width {
                #[cfg(test)]
                {
                    self.engine.text_passes.broken += 1;
                }
                Arc::make_mut(paragraph)
                    .layout
                    .break_all_lines(Some(avail_width));
            }
            // Lists, links and decorated runs need their exact visual positions
            // during pagination. Plain text needs just the source range and line box.
            if !matches!(block.kind, BlockKind::ListItem { .. })
                && paragraph
                    .layout
                    .styles()
                    .iter()
                    .all(|s| s.underline.is_none() && s.strikethrough.is_none())
            {
                deferred = Some(&*paragraph);
            }
            &paragraph.layout
        } else {
            shape(scratch);
            #[cfg(test)]
            {
                self.engine.text_passes.broken += 1;
            }
            scratch.break_all_lines(Some(avail_width));
            &*scratch
        };

        let mut marker_runs = if !self.force_clusters
            && !is_continuation
            && let BlockKind::ListItem { ordered, index, .. } = block.kind
        {
            let marker = if ordered {
                format!("{index}.")
            } else {
                "•".to_string()
            };

            self.shape_list_marker(&marker, font_size)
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

        let collect_clusters = self.force_clusters
            || block.spans.iter().any(|span| {
                matches!(
                    span,
                    InlineSpan::Link {
                        is_footnote_ref: true,
                        ..
                    }
                )
            });

        for (line_idx, line) in layout.lines().enumerate() {
            let metrics = line.metrics();
            let text_range = line.text_range();
            if continues && text_range.start == text.len() && text_range.is_empty() {
                continue;
            }
            let baseline_in_line = metrics.baseline - metrics.block_min_coord + extra * 0.5;
            let mut runs = std::mem::take(&mut marker_runs);
            let mut images = Vec::new();
            let mut line_decorations = Vec::new();

            let shifts = if justify_cjk && (deferred.is_none() || collect_clusters) {
                cjk::justify(&line, text, font_size * scale)
            } else {
                Vec::new()
            };
            let clusters = if collect_clusters {
                super::text_clusters(&line, &shifts, |byte| {
                    block.base_byte_offset + inline.source_position(byte).0
                })
            } else {
                Vec::new()
            };
            if !self.force_clusters && deferred.is_none() {
                runs.reserve_exact(line.len());
                let mut shifts = shifts.into_iter().peekable();
                let mut last_shift = 0.0;
                for item in line.items() {
                    if let PositionedLayoutItem::InlineBox(rect) = item {
                        let image = &mut inline.images[rect.id as usize];
                        let alt_runs = self.shape_image_label(&image.data.alt, &rect, font_size);
                        images.push(PositionedImage {
                            block_index: block.block_index,
                            byte_offset: block.base_byte_offset + image.source_offset as u32,
                            x: margin_x + x_offset_px + rect.x + last_shift,
                            y: rect.y - metrics.block_min_coord,
                            width: rect.width,
                            height: rect.height,
                            resource_key: std::mem::take(&mut image.data.resource_key),
                            alt: std::mem::take(&mut image.data.alt),
                            is_svg: image.data.is_svg,
                            inline_svg: None,
                            alt_runs,
                        });
                    } else if let PositionedLayoutItem::GlyphRun(glyph_run) = item
                        && let Some(mut run) = positioned_run(&glyph_run, metrics.baseline, 0.0)
                    {
                        let style = glyph_run.style();
                        let font_size_px = run.font_size_px;
                        let baseline_shift = glyph_run.baseline() - metrics.baseline;
                        let first_shift = shifts.peek().copied().unwrap_or_default();
                        for (glyph, shift) in run.glyphs.iter_mut().zip(&mut shifts) {
                            glyph.x += shift;
                            last_shift = shift;
                        }
                        let run_x0 = glyph_run.offset() + first_shift;
                        let run_w = glyph_run.advance() + last_shift - first_shift;
                        if style.underline.is_some() && run_w > 0.5 {
                            line_decorations.push(LineDeco {
                                x: run_x0,
                                y_from_baseline: baseline_shift + (font_size_px * 0.14).max(1.5),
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

                        runs.push(run);
                    }
                }
            }

            let (byte_start, inline_offset) = inline.source_position(text_range.start);
            let (byte_end, _) = inline.source_position(text_range.end);
            (self.emit)(FlowItem::Line(RawLine {
                clusters,
                line_height_px: metrics.line_height + extra,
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
                byte_start: block.base_byte_offset + byte_start,
                inline_offset,
                byte_end: block.base_byte_offset + byte_end,
                is_heading,
                is_blockquote,
                is_code,
                table_divider_after: false,
                decorations: line_decorations,
                images,
                glyphs: match deferred {
                    Some(paragraph) => LineGlyphs::Deferred(DeferredLine {
                        paragraph: paragraph.clone(),
                        index: line_idx,
                    }),
                    None => LineGlyphs::Positioned(runs),
                },
            }));
        }
    }
}

impl DeferredLine {
    fn line_and_shifts(&self) -> (parley::Line<'_, RunColorKind>, Vec<f32>) {
        let p = &self.paragraph;
        let line = p
            .layout
            .get(self.index)
            .expect("line belongs to the retained paragraph");
        let shifts = match &p.justification {
            Some((text, em)) => cjk::justify(&line, text, *em),
            None => Vec::new(),
        };
        (line, shifts)
    }

    pub fn clusters(&self, byte_start: u32) -> Vec<crate::TextCluster> {
        let (line, shifts) = self.line_and_shifts();
        // Deferred paragraphs have no inline object markers. Their layout byte
        // offsets differ from source offsets only by the split fragment's base.
        let base = byte_start - line.text_range().start as u32;
        super::text_clusters(&line, &shifts, |byte| base + byte as u32)
    }

    pub fn positioned_runs(&self) -> Vec<crate::PositionedGlyphRun> {
        let (line, shifts) = self.line_and_shifts();
        let mut shifts = shifts.into_iter();
        let mut runs = Vec::with_capacity(line.len());
        for item in line.items() {
            if let PositionedLayoutItem::GlyphRun(glyph_run) = item
                && let Some(mut run) = positioned_run(&glyph_run, line.metrics().baseline, 0.0)
            {
                for (glyph, shift) in run.glyphs.iter_mut().zip(&mut shifts) {
                    glyph.x += shift;
                }
                runs.push(run);
            }
        }
        runs
    }
}
