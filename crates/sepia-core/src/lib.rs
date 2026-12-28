pub mod atomic_file;
mod book_file;
pub mod document;
pub mod progress;
pub mod source;
#[cfg(feature = "test-fixtures")]
pub mod test_fixtures;

use serde::{Deserialize, Serialize};

pub use book_file::BookFile;
pub use document::{
    BlockKind, BlockSpacing, BlockStyle, ChapterDoc, DOCUMENT_MODEL_VERSION, ImageBlockData,
    InlineSpan, InlineStyle, MAX_PARAGRAPH_CHUNK_BYTES, ReadingAnchor, SearchSegment,
    TEXT_NORMALIZATION_VERSION, TextAlign, TextBlock, VIRTUAL_CHAPTER_CHUNK_BYTES, VirtualChunk,
    build_virtual_chunks, find_safe_split_point, has_cjk, snap_to_grapheme_boundary,
};
pub use progress::{JsonProgressStore, ProgressFile, SavedBookProgress, book_key_for_path};
pub use source::{
    BookError, BookMetadata, BookSource, MAX_IMAGE_PIXELS, PlainTextBook, ResolvedHref,
    ResourceData, ResourceLimitKind, SpineItem, TocItem,
};

pub const STORAGE_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BookId(pub u64);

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
            ThemeKind::Sepia => "暖纸",
            ThemeKind::Sage => "青绿",
            ThemeKind::Night => "夜间",
        }
    }

    pub fn palette(self) -> ThemePalette {
        match self {
            ThemeKind::Day => ThemePalette {
                bg: rgb(0xfcfcfa),
                fg: rgb(0x1c1e21),
                muted: rgb(0x626871),
                accent: rgb(0x396598),
                bar: rgb(0xf2f2ef),
                panel: rgb(0xf6f6f3),
            },
            ThemeKind::Sepia => ThemePalette {
                bg: rgb(0xf6f4ee),
                fg: rgb(0x33312d),
                muted: rgb(0x69645c),
                accent: rgb(0x875332),
                bar: rgb(0xeae8e2),
                panel: rgb(0xefede7),
            },
            ThemeKind::Sage => ThemePalette {
                bg: rgb(0xe8f0e6),
                fg: rgb(0x243027),
                muted: rgb(0x556659),
                accent: rgb(0x306942),
                bar: rgb(0xdce7d9),
                panel: rgb(0xe0ebdd),
            },
            ThemeKind::Night => ThemePalette {
                bg: rgb(0x181a1e),
                fg: rgb(0xd0d4da),
                muted: rgb(0x969eab),
                accent: rgb(0x82aee0),
                bar: rgb(0x1f2228),
                panel: rgb(0x1c1e24),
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
    pub bar: [u8; 4],
    pub panel: [u8; 4],
}

const fn rgb(hex: u32) -> [u8; 4] {
    let [_, r, g, b] = hex.to_be_bytes();
    [r, g, b, 255]
}

/// Text anti-aliasing mode. Grayscale is the default across all displays;
/// LCD RGB/BGR subpixel modes are experimental and only intended for 1:1 physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubpixelMode {
    #[default]
    Grayscale,
    LcdRgb,
    LcdBgr,
}

impl SubpixelMode {
    pub const CHOICES: [(Self, &'static str); 3] = [
        (Self::Grayscale, "灰度（默认）"),
        (Self::LcdRgb, "LCD RGB（实验）"),
        (Self::LcdBgr, "LCD BGR（实验）"),
    ];
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    /// Extra families in the order in which missing glyphs should be resolved.
    #[serde(default)]
    pub fallback_fonts: Vec<String>,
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
            fallback_fonts: Vec::new(),
        }
    }
}

impl TypographyConfig {
    /// Empty family names use platform fonts. Layout fixtures use the
    /// explicit bundled families from Default for reproducible pagination.
    pub fn system() -> Self {
        Self {
            latin_font: String::new(),
            cjk_font: String::new(),
            mono_font: String::new(),
            ..Self::default()
        }
    }

    pub fn same_fonts(&self, other: &Self) -> bool {
        self.latin_font == other.latin_font
            && self.cjk_font == other.cjk_font
            && self.mono_font == other.mono_font
            && self.fallback_fonts == other.fallback_fonts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // WCAG 2.2 relative luminance for opaque sRGB colors, before anti-aliasing.
    fn contrast(a: [u8; 4], b: [u8; 4]) -> f64 {
        fn luminance([r, g, b, alpha]: [u8; 4]) -> f64 {
            assert_eq!(alpha, 255);
            let [r, g, b] = [r, g, b].map(|channel| {
                let c = f64::from(channel) / 255.0;
                if c <= 0.04045 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b
        }
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn reading_text_and_controls_meet_contrast_targets() {
        for theme in ThemeKind::ALL {
            let p = theme.palette();
            for bg in [p.bg, p.bar, p.panel] {
                for (color, min) in [(p.fg, 7.0), (p.muted, 4.5), (p.accent, 4.5)] {
                    let ratio = contrast(color, bg);
                    assert!(ratio >= min, "{theme:?} {color:?} on {bg:?}: {ratio}");
                }
            }
        }
    }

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
    fn splits_punctuationless_huge_paragraph_and_builds_virtual_chunks() {
        // > 250 KiB single paragraph with zero punctuation or spaces.
        let unit = "无标点长段落A👨‍👩‍👧‍👦e\u{0301}";
        let raw = unit.repeat(9000);
        assert!(raw.len() > VIRTUAL_CHAPTER_CHUNK_BYTES);
        let doc = ChapterDoc::from_plain_text("huge.xhtml", "Huge", &raw);
        assert!(doc.blocks.len() > 50);
        assert!(doc.virtual_chunks.len() >= 2);
        let mut rebuilt = String::new();
        for block in &doc.blocks {
            assert_eq!(block.block_index, 0);
            assert_eq!(block.base_byte_offset as usize, rebuilt.len());
            assert!(!block.text.starts_with('\u{0301}'));
            assert!(!block.text.starts_with('\u{200d}'));
            rebuilt.push_str(&block.text);
        }
        assert_eq!(rebuilt, raw);

        // Anchor right across a virtual chunk boundary resolves back accurately.
        let second_chunk_first_block = &doc.blocks[doc.virtual_chunks[1].block_slice.start];
        let anchor = doc.anchor_at(0, second_chunk_first_block.base_byte_offset);
        assert_eq!(anchor.block_index, 0);
        assert_eq!(
            anchor.byte_offset,
            second_chunk_first_block.base_byte_offset
        );
        assert!(anchor.context.is_some());
        assert_eq!(doc.resolve_anchor(&anchor), (0, anchor.byte_offset));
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

    #[test]
    fn anchor_snaps_combining_marks_and_emoji_and_persists_json() {
        let text = "前缀 café\u{0301} 与 👨‍👩‍👧‍👦 家庭正文结尾。";
        let mut block = TextBlock::plain(
            3,
            BlockKind::Paragraph,
            text.to_string(),
            BlockStyle::default(),
        );
        block.element_id = Some("p-emoji".to_string());
        let doc = ChapterDoc::new("OEBPS/ch1.xhtml", "Ch1", vec![block]);

        // Offset landing inside a combining character or inside Emoji ZWJ snaps to grapheme start.
        let emoji_start = text.find("👨‍👩‍👧‍👦").unwrap();
        let mid_emoji = emoji_start + 7; // inside ZWJ sequence
        let anchor = doc.anchor_at(3, mid_emoji as u32);
        assert_eq!(anchor.byte_offset as usize, emoji_start);
        assert_eq!(anchor.element_id.as_deref(), Some("p-emoji"));
        assert!(anchor.context.as_deref().unwrap().starts_with("👨‍👩‍👧‍👦"));

        let tmp =
            std::env::temp_dir().join(format!("sepia_progress_test_{}.json", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let store = JsonProgressStore::new(&tmp);
        store
            .save_anchor("/books/demo.epub", "Demo", anchor.clone())
            .expect("save json");
        let loaded = store.get("/books/demo.epub").expect("load json").unwrap();
        assert_eq!(loaded.anchor, anchor);
        assert_eq!(loaded.document_model_version, DOCUMENT_MODEL_VERSION);
        assert_eq!(
            loaded.text_normalization_version,
            TEXT_NORMALIZATION_VERSION
        );
        assert_eq!(doc.resolve_anchor(&loaded.anchor), (3, emoji_start as u32));
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn anchor_recovers_via_element_id_and_context_when_block_index_shifts() {
        let b0 = TextBlock::plain(
            0,
            BlockKind::Heading(1),
            "第一章".into(),
            BlockStyle::default(),
        );
        let mut b1 = TextBlock::plain(
            1,
            BlockKind::Paragraph,
            "这是新增的前导段落。".into(),
            BlockStyle::default(),
        );
        b1.element_id = Some("intro".into());
        let mut b2 = TextBlock::plain(
            2,
            BlockKind::Paragraph,
            "目标是恢复到这句独特正文的位置。".into(),
            BlockStyle::default(),
        );
        b2.element_id = Some("target-p".into());
        let doc = ChapterDoc::new("ch1.xhtml", "Ch1", vec![b0, b1, b2]);

        // Pretend previous version had this block at index 1 instead of 2.
        let offset = "目标是恢复到".len() as u32;
        let stale_anchor = ReadingAnchor::with_metadata(
            "ch1.xhtml",
            1,
            offset,
            Some("target-p".into()),
            Some("这句独特正文的位置。".into()),
        );
        assert_eq!(doc.resolve_anchor(&stale_anchor), (2, offset));

        // Even without element_id, context recovers exact position.
        let context_only = ReadingAnchor::with_metadata(
            "ch1.xhtml",
            99,
            0,
            None,
            Some("这句独特正文的位置。".into()),
        );
        assert_eq!(doc.resolve_anchor(&context_only), (2, offset));

        // Fragment jump resolves element_id directly.
        let frag = ReadingAnchor::for_fragment("ch1.xhtml", "target-p");
        assert_eq!(doc.resolve_anchor(&frag), (2, 0));
    }
}
