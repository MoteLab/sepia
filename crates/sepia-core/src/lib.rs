use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

pub const DOCUMENT_MODEL_VERSION: u32 = 1;
pub const TEXT_NORMALIZATION_VERSION: u32 = 1;
pub const STORAGE_SCHEMA_VERSION: u32 = 1;

/// Maximum byte length of a single layout chunk before splitting an ultra-long paragraph
/// at a safe sentence/grapheme boundary (preserving original block_index & base_byte_offset).
pub const MAX_PARAGRAPH_CHUNK_BYTES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BookId(pub u64);

/// Deterministic reading position anchored to normalized block UTF-8 byte offsets
/// (matching `parley::Cluster::from_byte_index`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadingAnchor {
    pub spine_href: String,
    pub block_index: u32,
    pub byte_offset: u32,
    pub element_id: Option<String>,
    pub context: Option<String>,
}

impl ReadingAnchor {
    pub fn start_of(spine_href: impl Into<String>) -> Self {
        Self {
            spine_href: spine_href.into(),
            block_index: 0,
            byte_offset: 0,
            element_id: None,
            context: None,
        }
    }

    pub fn at(spine_href: impl Into<String>, block_index: u32, byte_offset: u32) -> Self {
        Self {
            spine_href: spine_href.into(),
            block_index,
            byte_offset,
            element_id: None,
            context: None,
        }
    }
}

/// Maps normalized search text byte ranges back to source `plain_text` ranges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchSegment {
    pub normalized_range: Range<u32>,
    pub source_range: Range<u32>,
    pub block_index: u32,
}

/// Layered cache-invalidation generations.
/// Theme/color changes only bump `paint`; font/size/width changes bump both `layout` and `paint`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Generations {
    pub layout: u64,
    pub paint: u64,
}

impl Generations {
    pub fn bump_layout(&mut self) {
        self.layout += 1;
        self.paint += 1;
    }

    pub fn bump_paint(&mut self) {
        self.paint += 1;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKind {
    Heading(u8),
    Paragraph,
    CodeBlock,
}

/// A normalized semantic block (or safe sub-chunk of an ultra-long paragraph).
/// `block_index` and `base_byte_offset` always reference the original semantic block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextBlock {
    pub block_index: u32,
    pub base_byte_offset: u32,
    pub kind: BlockKind,
    pub text: String,
    pub first_line_indent: bool,
}

#[derive(Debug, Clone)]
pub struct ChapterDoc {
    pub spine_href: String,
    pub title: String,
    pub blocks: Vec<TextBlock>,
}

impl ChapterDoc {
    /// Parses a UTF-8 plain text fixture into semantic blocks.
    /// Blank-line-separated paragraphs become blocks; ultra-long paragraphs are split
    /// at safe sentence/grapheme boundaries without altering original `(block_index, byte_offset)`.
    pub fn from_plain_text(
        spine_href: impl Into<String>,
        title: impl Into<String>,
        raw: &str,
    ) -> Self {
        let spine_href = spine_href.into();
        let title = title.into();
        let normalized = raw.replace("\r\n", "\n");
        let mut blocks = Vec::new();
        let mut block_index: u32 = 0;

        for chunk in normalized.split("\n\n") {
            let trimmed = chunk.trim();
            if trimmed.is_empty() {
                continue;
            }
            let is_heading = is_heading_line(trimmed);
            let kind = if is_heading {
                BlockKind::Heading(1)
            } else {
                BlockKind::Paragraph
            };

            if trimmed.len() <= MAX_PARAGRAPH_CHUNK_BYTES {
                blocks.push(TextBlock {
                    block_index,
                    base_byte_offset: 0,
                    kind,
                    text: trimmed.to_string(),
                    first_line_indent: matches!(kind, BlockKind::Paragraph) && has_cjk(trimmed),
                });
            } else {
                let mut offset = 0usize;
                let mut first_slice = true;
                while offset < trimmed.len() {
                    let end = find_safe_split_point(trimmed, offset, MAX_PARAGRAPH_CHUNK_BYTES);
                    let slice = &trimmed[offset..end];
                    blocks.push(TextBlock {
                        block_index,
                        base_byte_offset: offset as u32,
                        kind,
                        text: slice.to_string(),
                        first_line_indent: first_slice
                            && matches!(kind, BlockKind::Paragraph)
                            && has_cjk(slice),
                    });
                    offset = end;
                    first_slice = false;
                }
            }
            block_index += 1;
        }

        Self {
            spine_href,
            title,
            blocks,
        }
    }
}

fn is_heading_line(text: &str) -> bool {
    if text.contains('\n') || text.chars().count() > 42 {
        return false;
    }
    text.starts_with('第') && text.contains('章')
        || text.starts_with("Chapter ")
        || text.starts_with("Sepia ")
}

pub fn has_cjk(text: &str) -> bool {
    text.chars().take(64).any(|c| {
        matches!(
            c as u32,
            0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3000..=0x303F | 0xFF00..=0xFFEF
        )
    })
}

/// Finds a safe UTF-8 grapheme-cluster split point near `start + max_bytes`,
/// preferring sentence-ending punctuation or whitespace.
pub fn find_safe_split_point(text: &str, start: usize, max_bytes: usize) -> usize {
    let remaining = &text[start..];
    if remaining.len() <= max_bytes {
        return text.len();
    }

    let mut last_grapheme = 0usize;
    let mut last_sentence = 0usize;
    let mut last_space = 0usize;

    for (idx, grapheme) in remaining.grapheme_indices(true) {
        let end = idx + grapheme.len();
        if end > max_bytes {
            break;
        }
        last_grapheme = end;
        if matches!(
            grapheme,
            "。" | "！" | "？" | "." | "!" | "?" | "；" | ";" | "\n"
        ) {
            last_sentence = end;
        } else if grapheme.chars().all(char::is_whitespace) {
            last_space = end;
        }
    }

    let preferred_min = (max_bytes / 2).max(1);
    let rel = if last_sentence >= preferred_min {
        last_sentence
    } else if last_space >= preferred_min {
        last_space
    } else if last_grapheme > 0 {
        last_grapheme
    } else {
        remaining
            .graphemes(true)
            .next()
            .map_or(remaining.len(), str::len)
    };

    // Chunks are shaped independently, so a soft-wrap rule cannot bind text
    // across this boundary. Move a split before or inside a Chinese dash pair
    // back to the preceding grapheme, without crossing a hard line break.
    if remaining[rel..].starts_with('—') {
        let mut split = rel;
        for (index, grapheme) in remaining[..rel].grapheme_indices(true).rev() {
            match grapheme {
                "—" => split = index,
                "”" | "’" | "」" | "』" | "》" | "）" | "】" | "。" | "；" | "！" | "？" | "，" =>
                {
                    continue;
                }
                _ => {
                    if has_cjk(grapheme) && !grapheme.trim().is_empty() {
                        split = index;
                    }
                    break;
                }
            }
        }
        if split > 0 {
            return start + split;
        }
    }
    start + rel
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThemeKind {
    Day,
    Sepia,
    Sage,
    Night,
}

impl ThemeKind {
    pub const ALL: [ThemeKind; 4] = [
        ThemeKind::Sepia,
        ThemeKind::Day,
        ThemeKind::Sage,
        ThemeKind::Night,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ThemeKind::Day => "纸白",
            ThemeKind::Sepia => "暖黄",
            ThemeKind::Sage => "护眼",
            ThemeKind::Night => "夜间",
        }
    }

    pub fn palette(self) -> ThemePalette {
        match self {
            ThemeKind::Day => ThemePalette {
                bg: [252, 252, 250, 255],
                fg: [28, 30, 33, 255],
                muted: [115, 120, 128, 255],
                accent: [66, 110, 165, 255],
            },
            ThemeKind::Sepia => ThemePalette {
                bg: [246, 239, 226, 255],
                fg: [53, 42, 31, 255],
                muted: [132, 114, 92, 255],
                accent: [152, 92, 46, 255],
            },
            ThemeKind::Sage => ThemePalette {
                bg: [232, 240, 230, 255],
                fg: [36, 48, 39, 255],
                muted: [102, 120, 106, 255],
                accent: [56, 118, 78, 255],
            },
            ThemeKind::Night => ThemePalette {
                bg: [24, 26, 30, 255],
                fg: [208, 212, 218, 255],
                muted: [122, 128, 138, 255],
                accent: [130, 174, 224, 255],
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ThemePalette {
    pub bg: [u8; 4],
    pub fg: [u8; 4],
    pub muted: [u8; 4],
    pub accent: [u8; 4],
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypographyConfig {
    pub font_size: f32,
    pub line_height_ratio: f32,
    pub paragraph_spacing: f32,
    pub margin_x: f32,
    pub margin_y: f32,
    pub first_line_indent_em: f32,
    pub latin_font: String,
    pub cjk_font: String,
    pub mono_font: String,
}

impl Default for TypographyConfig {
    fn default() -> Self {
        Self {
            font_size: 20.0,
            line_height_ratio: 1.65,
            paragraph_spacing: 12.0,
            margin_x: 56.0,
            margin_y: 44.0,
            first_line_indent_em: 2.0,
            latin_font: "Literata".to_string(),
            cjk_font: "LXGW WenKai GB Screen".to_string(),
            mono_font: "JetBrains Mono".to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_long_paragraph_preserving_original_offsets() {
        let long = "这是一句测试文本。".repeat(300);
        let doc = ChapterDoc::from_plain_text("ch1.xhtml", "Test", &long);
        assert!(doc.blocks.len() > 1);
        let mut reconstructed = String::new();
        for block in &doc.blocks {
            assert_eq!(block.block_index, 0);
            assert_eq!(block.base_byte_offset as usize, reconstructed.len());
            assert!(long.is_char_boundary(block.base_byte_offset as usize));
            reconstructed.push_str(&block.text);
        }
        assert_eq!(reconstructed, long);
    }

    #[test]
    fn chunks_keep_chinese_dash_pairs_with_the_preceding_grapheme() {
        for count in [1364, 1365] {
            let raw = format!("{}——测试", "字".repeat(count));
            let doc = ChapterDoc::from_plain_text("ch", "ch", &raw);
            assert_eq!(doc.blocks.len(), 2);
            assert_eq!(doc.blocks[1].text, "字——测试");
            assert_eq!(
                doc.blocks[1].base_byte_offset as usize,
                doc.blocks[0].text.len()
            );
            assert_eq!(doc.blocks[0].text.clone() + &doc.blocks[1].text, raw);
        }
        assert_eq!(find_safe_split_point("甲乙”——测试", 0, 12), "甲".len());
        assert_eq!(find_safe_split_point("甲\n——测试", 0, 7), "甲\n".len());
        for budget in 0..=6 {
            assert!(find_safe_split_point("——测试", 0, budget) > 0);
        }
    }

    #[test]
    fn split_point_never_breaks_emoji_grapheme() {
        let s = "你好👨‍👩‍👧‍👦世界。".repeat(10);
        let split = find_safe_split_point(&s, 0, 14);
        assert!(s.is_char_boundary(split));
        assert!(!s[..split].ends_with('\u{200d}'));
    }
}
