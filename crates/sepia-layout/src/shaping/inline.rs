use std::borrow::Cow;

use parley::{FontFamily, FontStyle, FontWeight, StyleProperty, TextWrapMode, VerticalAlign};
use sepia_core::{BlockKind, ImageBlockData, InlineSpan, TextBlock, has_cjk};

use crate::RunColorKind;

const OBJECT_MARKER: char = '\u{FFFC}';

pub(super) struct InlineImage {
    pub(super) source_offset: usize,
    pub(super) layout_offset: usize,
    pub(super) data: ImageBlockData,
}

/// Parley needs one object replacement character per inline box. Keep these markers
/// out of the normalized chapter text, since saved anchors index that text directly.
pub(super) struct InlineText<'a> {
    pub(super) text: Cow<'a, str>,
    pub(super) images: Vec<InlineImage>,
}

impl<'a> InlineText<'a> {
    pub(super) fn new(source: &'a str, spans: &[InlineSpan]) -> Self {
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

    // Several line starts can share a byte offset when only inline boxes wrap.
    pub(super) fn source_position(&self, offset: usize) -> (u32, u32) {
        let count = self
            .images
            .partition_point(|img| img.layout_offset < offset);
        let byte = offset - count * OBJECT_MARKER.len_utf8();
        let before = self.images[..count].partition_point(|img| img.source_offset < byte);
        (byte as u32, (count - before) as u32)
    }

    pub(super) fn apply_styles<'b>(
        &self,
        builder: &mut parley::RangedBuilder<'b, RunColorKind>,
        block: &TextBlock,
        font_size: f32,
        block_cjk: bool,
        latin_stack: &'b str,
        mono_stack: &'b str,
    ) {
        let is_code = matches!(block.kind, BlockKind::CodeBlock);
        let text = self.text.as_ref();
        // In CJK paragraphs, style contiguous ASCII/Latin runs with the Latin serif font
        // while keeping fullwidth Chinese punctuation in the CJK reading font.
        if block_cjk && !is_code {
            for range in ascii_latin_runs(text) {
                builder.push(
                    StyleProperty::FontFamily(FontFamily::Source(Cow::Borrowed(latin_stack))),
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
                    builder,
                    self.layout_range(range),
                    *style,
                    font_size,
                    mono_stack,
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
                if has_cjk(&text[start..dash]) || (block_cjk && matches!(previous, '”' | '’')) {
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
