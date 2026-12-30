use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;

use parley::FontData;
use sepia_core::{ChapterDoc, ReadingAnchor, TypographyConfig};

use crate::reflow::DeferredLine;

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

/// Inline storage for up to 2 variable-font axes (covering Literata's `[opsz, wght]` and
/// all static fonts with zero heap allocations), spilling to a boxed slice only for 3+ axes.
#[derive(Debug, Clone)]
pub enum NormalizedCoords {
    Inline { coords: [i16; 2], len: u8 },
    Heap(Box<[i16]>),
}

impl NormalizedCoords {
    pub fn heap_bytes(&self) -> usize {
        match self {
            Self::Inline { .. } => 0,
            Self::Heap(slice) => slice.len() * std::mem::size_of::<i16>(),
        }
    }
}

impl FromIterator<i16> for NormalizedCoords {
    fn from_iter<T: IntoIterator<Item = i16>>(iter: T) -> Self {
        let mut iter = iter.into_iter();
        let mut coords = [0i16; 2];
        let mut len = 0u8;
        for val in iter.by_ref() {
            if usize::from(len) < coords.len() {
                coords[usize::from(len)] = val;
                len += 1;
            } else {
                let mut vec = Vec::with_capacity(3 + iter.size_hint().0);
                vec.extend_from_slice(&coords);
                vec.push(val);
                vec.extend(iter);
                return Self::Heap(vec.into_boxed_slice());
            }
        }
        Self::Inline { coords, len }
    }
}

impl std::ops::Deref for NormalizedCoords {
    type Target = [i16];

    fn deref(&self) -> &[i16] {
        match self {
            Self::Inline { coords, len } => &coords[..usize::from(*len)],
            Self::Heap(slice) => slice,
        }
    }
}

impl<'a> IntoIterator for &'a NormalizedCoords {
    type Item = &'a i16;
    type IntoIter = std::slice::Iter<'a, i16>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

#[derive(Debug, Clone)]
pub struct PositionedGlyphRun {
    pub font_data: FontData,
    pub font_size_px: f32,
    pub normalized_coords: NormalizedCoords,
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

/// One visual grapheme in source coordinates. X is relative to the line
/// origin, including text indent, mixed-script spacing and justification.
#[derive(Debug, Clone, Copy)]
pub struct TextCluster {
    pub start: u32,
    pub end: u32,
    pub x: f32,
    pub width: f32,
}

#[derive(Debug, Clone)]
pub struct PositionedLine {
    pub clusters: Vec<TextCluster>,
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
    /// Number of images at `byte_start` on earlier lines.
    pub inline_offset: u32,
    pub is_heading: bool,
    pub(super) glyphs: LineGlyphs,
}

#[derive(Debug, Clone)]
pub(super) enum LineGlyphs {
    Positioned(Vec<PositionedGlyphRun>),
    Deferred(DeferredLine),
}

impl PositionedLine {
    /// Reuse paginated lines and position glyphs only while painting a visible page.
    pub fn positioned_runs(&self) -> Cow<'_, [PositionedGlyphRun]> {
        match &self.glyphs {
            LineGlyphs::Positioned(runs) => Cow::Borrowed(runs),
            LineGlyphs::Deferred(source) => Cow::Owned(source.positioned_runs()),
        }
    }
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
        let line = self.lines.first();
        let img_pos = self.images.first().map(|i| (i.block_index, i.byte_offset));
        if let Some(line) = line
            && img_pos.is_none_or(|pos| (line.block_index, line.byte_start) <= pos)
        {
            let mut anchor = ReadingAnchor::at(spine_href, line.block_index, line.byte_start);
            anchor.inline_offset = line.inline_offset;
            return anchor;
        }
        match img_pos {
            Some((b, o)) => ReadingAnchor::at(spine_href, b, o),
            None => ReadingAnchor::start_of(spine_href),
        }
    }

    pub fn first_anchor_in_doc(&self, doc: &ChapterDoc) -> ReadingAnchor {
        let base = self.first_anchor(&doc.spine_href);
        let mut anchor = doc.anchor_at(base.block_index, base.byte_offset);
        anchor.inline_offset = base.inline_offset;
        anchor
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
        // After reflow the target object may now be in the middle of a line.
        if anchor.inline_offset > 0
            && let Some(page) = self.pages.iter().rfind(|page| {
                page.lines.iter().any(|line| {
                    line.block_index == anchor.block_index
                        && (line.byte_start, line.inline_offset)
                            <= (anchor.byte_offset, anchor.inline_offset)
                })
            })
        {
            return page.page_index;
        }
        self.page_for_position(anchor.block_index, anchor.byte_offset)
    }

    /// Finds the page containing `(block_index, byte_offset)` across both lines and images.
    pub fn page_for_position(&self, block_index: u32, byte_offset: u32) -> usize {
        let target = (block_index, byte_offset);
        let mut best_page = 0usize;

        for page in &self.pages {
            // Fast path: skip text-only pages that end completely before `target`.
            if page.images.is_empty()
                && let (Some(first), Some(last)) = (page.lines.first(), page.lines.last())
            {
                let first_start = (first.block_index, first.byte_start);
                if first_start > target {
                    return best_page;
                }
                let last_end = (last.block_index, last.byte_end);
                if last_end <= target && (last.block_index, last.byte_start) < last_end {
                    best_page = page.page_index;
                    continue;
                }
            }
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
        let mut total = std::mem::size_of::<Self>()
            + self.spine_href.capacity()
            + self.pages.capacity() * std::mem::size_of::<PageLayout>();
        let mut paragraphs = HashSet::new();
        for page in &self.pages {
            total += page.lines.capacity() * std::mem::size_of::<PositionedLine>()
                + page.images.capacity() * std::mem::size_of::<PositionedImage>()
                + page.decorations.capacity() * std::mem::size_of::<PageDecoration>();
            for image in &page.images {
                total += image.resource_key.capacity()
                    + image.alt.capacity()
                    + image.inline_svg.as_ref().map_or(0, String::capacity);
            }
            for line in &page.lines {
                // Repeated paragraphs and every wrapped line share the same allocation.
                if let LineGlyphs::Deferred(source) = &line.glyphs
                    && paragraphs.insert(Arc::as_ptr(&source.paragraph))
                {
                    total += source.paragraph.approx_bytes();
                }
                total += line.clusters.capacity() * std::mem::size_of::<TextCluster>();
            }
            for runs in page
                .lines
                .iter()
                .filter_map(|line| match &line.glyphs {
                    LineGlyphs::Positioned(runs) => Some(runs),
                    LineGlyphs::Deferred(_) => None,
                })
                .chain(page.images.iter().map(|image| &image.alt_runs))
            {
                total += runs.capacity() * std::mem::size_of::<PositionedGlyphRun>();
                for run in runs {
                    total += run.normalized_coords.heap_bytes()
                        + run.glyphs.capacity() * std::mem::size_of::<PositionedGlyph>();
                }
            }
        }
        total
    }
}
