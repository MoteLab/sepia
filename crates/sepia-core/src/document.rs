use std::ops::Range;

use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;

pub const DOCUMENT_MODEL_VERSION: u32 = 1;
/// Version 2 accounts for changes to chapter text from self-closing XHTML elements.
pub const TEXT_NORMALIZATION_VERSION: u32 = 2;

/// Maximum byte length of a single layout chunk before splitting an ultra-long paragraph
/// at a safe sentence/grapheme boundary (preserving original `block_index` & `base_byte_offset`).
pub const MAX_PARAGRAPH_CHUNK_BYTES: usize = 4096;

/// Target byte threshold for grouping chapter blocks into internal virtual chunks
/// so ultra-long chapters (e.g. >= 200 KiB / 2 MiB) stay bounded without altering coordinates.
pub const VIRTUAL_CHAPTER_CHUNK_BYTES: usize = 200 * 1024;

/// Deterministic reading position anchored to normalized block UTF-8 byte offsets
/// (matching `parley::Cluster::from_byte_index`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadingAnchor {
    pub spine_href: String,
    pub block_index: u32,
    pub byte_offset: u32,
    /// Number of inline images already passed at this same UTF-8 offset.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub inline_offset: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub element_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

impl ReadingAnchor {
    pub fn start_of(spine_href: impl Into<String>) -> Self {
        Self {
            spine_href: spine_href.into(),
            block_index: 0,
            byte_offset: 0,
            inline_offset: 0,
            element_id: None,
            context: None,
        }
    }

    pub fn at(spine_href: impl Into<String>, block_index: u32, byte_offset: u32) -> Self {
        Self {
            spine_href: spine_href.into(),
            block_index,
            byte_offset,
            inline_offset: 0,
            element_id: None,
            context: None,
        }
    }

    pub fn for_fragment(spine_href: impl Into<String>, element_id: impl Into<String>) -> Self {
        Self {
            spine_href: spine_href.into(),
            block_index: 0,
            byte_offset: 0,
            inline_offset: 0,
            element_id: Some(element_id.into()),
            context: None,
        }
    }

    pub fn with_metadata(
        spine_href: impl Into<String>,
        block_index: u32,
        byte_offset: u32,
        element_id: Option<String>,
        context: Option<String>,
    ) -> Self {
        Self {
            spine_href: spine_href.into(),
            block_index,
            byte_offset,
            inline_offset: 0,
            element_id,
            context,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAlign {
    #[default]
    Start,
    Left,
    Center,
    Right,
    End,
    Justify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BlockSpacing {
    None,
    #[default]
    Normal,
    Large,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlockStyle {
    pub align: TextAlign,
    pub first_line_indent: bool,
    pub margin_top: BlockSpacing,
    pub margin_bottom: BlockSpacing,
    pub page_break_before: bool,
    /// Relative scale for significant CSS font-size intent (default 1.0).
    pub relative_scale: f32,
}

impl Default for BlockStyle {
    fn default() -> Self {
        Self {
            align: TextAlign::Start,
            first_line_indent: false,
            margin_top: BlockSpacing::Normal,
            margin_bottom: BlockSpacing::Normal,
            page_break_before: false,
            relative_scale: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InlineStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub code: bool,
    pub superscript: bool,
    pub subscript: bool,
    /// Relative scale percentage (100 = 1.0x). Kept integer for `Eq + Hash`.
    pub scale_pct: u16,
}

impl Default for InlineStyle {
    fn default() -> Self {
        Self {
            bold: false,
            italic: false,
            underline: false,
            strikethrough: false,
            code: false,
            superscript: false,
            subscript: false,
            scale_pct: 100,
        }
    }
}

impl InlineStyle {
    pub fn is_plain(self) -> bool {
        !self.bold
            && !self.italic
            && !self.underline
            && !self.strikethrough
            && !self.code
            && !self.superscript
            && !self.subscript
            && self.scale_pct == 100
    }

    pub fn relative_scale(self) -> f32 {
        (self.scale_pct as f32 / 100.0).clamp(0.65, 1.8)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineSpan {
    Text {
        byte_range: Range<u32>,
        style: InlineStyle,
    },
    Link {
        target: String,
        is_footnote_ref: bool,
        byte_range: Range<u32>,
        style: InlineStyle,
    },
    InlineImage {
        resource_key: String,
        alt: String,
        byte_offset: u32,
    },
    LineBreak {
        byte_offset: u32,
    },
}

impl InlineSpan {
    fn slice_to_chunk(&self, chunk_start: u32, chunk_end: u32, is_last: bool) -> Option<Self> {
        let local_offset = |pos: u32| {
            if pos < chunk_end || (is_last && pos == chunk_end) {
                pos.checked_sub(chunk_start)
            } else {
                None
            }
        };
        match self {
            InlineSpan::Text { byte_range, style } => {
                let start = byte_range.start.max(chunk_start);
                let end = byte_range.end.min(chunk_end);
                (start < end).then(|| InlineSpan::Text {
                    byte_range: (start - chunk_start)..(end - chunk_start),
                    style: *style,
                })
            }
            InlineSpan::Link {
                target,
                is_footnote_ref,
                byte_range,
                style,
            } => {
                let start = byte_range.start.max(chunk_start);
                let end = byte_range.end.min(chunk_end);
                (start < end).then(|| InlineSpan::Link {
                    target: target.clone(),
                    is_footnote_ref: *is_footnote_ref,
                    byte_range: (start - chunk_start)..(end - chunk_start),
                    style: *style,
                })
            }
            InlineSpan::InlineImage {
                resource_key,
                alt,
                byte_offset,
            } => Some(InlineSpan::InlineImage {
                byte_offset: local_offset(*byte_offset)?,
                resource_key: resource_key.clone(),
                alt: alt.clone(),
            }),
            InlineSpan::LineBreak { byte_offset } => Some(InlineSpan::LineBreak {
                byte_offset: local_offset(*byte_offset)?,
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageBlockData {
    /// Archive-normalized resource path (empty when `inline_svg` holds an inline `<svg>`).
    pub resource_key: String,
    pub alt: String,
    pub caption: Option<String>,
    pub is_svg: bool,
    pub inline_svg: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockKind {
    Heading(u8),
    Paragraph,
    BlockQuote,
    ListItem {
        ordered: bool,
        index: u32,
        depth: u8,
    },
    CodeBlock,
    Image(ImageBlockData),
    ThematicBreak,
    SimpleTable {
        rows: Vec<Vec<String>>,
    },
}

/// A normalized semantic block (or safe sub-chunk of an ultra-long paragraph).
/// `block_index` and `base_byte_offset` always reference the original semantic block.
#[derive(Debug, Clone, PartialEq)]
pub struct TextBlock {
    pub block_index: u32,
    pub base_byte_offset: u32,
    pub kind: BlockKind,
    pub text: String,
    pub spans: Vec<InlineSpan>,
    pub style: BlockStyle,
    pub element_id: Option<String>,
    /// Inline or nested HTML `id` anchors within this block/chunk (`(id, local_byte_offset)`).
    pub anchor_ids: Vec<(String, u32)>,
}

impl TextBlock {
    pub fn plain(block_index: u32, kind: BlockKind, text: String, style: BlockStyle) -> Self {
        Self {
            block_index,
            base_byte_offset: 0,
            kind,
            text,
            spans: Vec::new(),
            style,
            element_id: None,
            anchor_ids: Vec::new(),
        }
    }

    pub fn first_line_indent(&self) -> bool {
        self.style.first_line_indent
    }

    /// Splits an ultra-long textual block along safe sentence/whitespace/grapheme boundaries,
    /// preserving original `block_index`, accurate `base_byte_offset`, `spans`, and `anchor_ids`.
    pub fn split_if_needed(self, max_bytes: usize) -> Vec<TextBlock> {
        let splittable = matches!(
            self.kind,
            BlockKind::Paragraph
                | BlockKind::BlockQuote
                | BlockKind::ListItem { .. }
                | BlockKind::Heading(_)
                | BlockKind::CodeBlock
        );
        if !splittable || self.text.len() <= max_bytes {
            return vec![self];
        }

        let mut chunks = Vec::new();
        let mut offset = 0usize;
        let mut first_slice = true;
        while offset < self.text.len() {
            let end = find_safe_split_point(&self.text, offset, max_bytes);
            debug_assert!(end > offset && self.text.is_char_boundary(end));
            let slice = &self.text[offset..end];
            let chunk_start = offset as u32;
            let chunk_end = end as u32;

            let spans: Vec<InlineSpan> = self
                .spans
                .iter()
                .filter_map(|s| s.slice_to_chunk(chunk_start, chunk_end, end == self.text.len()))
                .collect();

            let anchor_ids: Vec<(String, u32)> = self
                .anchor_ids
                .iter()
                .filter(|(_, pos)| {
                    *pos >= chunk_start
                        && (*pos < chunk_end || (end == self.text.len() && *pos == chunk_end))
                })
                .map(|(id, pos)| (id.clone(), pos - chunk_start))
                .collect();

            let mut style = self.style;
            if !first_slice {
                style.first_line_indent = false;
                style.page_break_before = false;
            }

            chunks.push(TextBlock {
                block_index: self.block_index,
                base_byte_offset: self.base_byte_offset + chunk_start,
                kind: self.kind.clone(),
                text: slice.to_string(),
                spans,
                style,
                element_id: if first_slice {
                    self.element_id.clone()
                } else {
                    None
                },
                anchor_ids,
            });
            offset = end;
            first_slice = false;
        }
        chunks
    }
}

/// Virtual partition of a chapter's `blocks` slice for ultra-long chapters (> 200 KiB).
/// Never alters `block_index` or `base_byte_offset`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualChunk {
    pub chunk_index: usize,
    pub block_slice: Range<usize>,
    pub first_block_index: u32,
    pub last_block_index: u32,
    pub byte_len: usize,
}

#[derive(Debug, Clone)]
pub struct ChapterDoc {
    pub spine_href: String,
    pub title: String,
    pub document_model_version: u32,
    pub text_normalization_version: u32,
    pub blocks: Vec<TextBlock>,
    pub virtual_chunks: Vec<VirtualChunk>,
}

impl ChapterDoc {
    pub fn new(
        spine_href: impl Into<String>,
        title: impl Into<String>,
        raw_blocks: Vec<TextBlock>,
    ) -> Self {
        let mut blocks = Vec::with_capacity(raw_blocks.len());
        for block in raw_blocks {
            blocks.extend(block.split_if_needed(MAX_PARAGRAPH_CHUNK_BYTES));
        }
        let virtual_chunks = build_virtual_chunks(&blocks, VIRTUAL_CHAPTER_CHUNK_BYTES);
        Self {
            spine_href: spine_href.into(),
            title: title.into(),
            document_model_version: DOCUMENT_MODEL_VERSION,
            text_normalization_version: TEXT_NORMALIZATION_VERSION,
            blocks,
            virtual_chunks,
        }
    }

    /// Parses a UTF-8 plain text fixture into semantic blocks.
    /// Blank-line-separated paragraphs become blocks; ultra-long paragraphs are split
    /// at safe sentence/grapheme boundaries without altering original `(block_index, byte_offset)`.
    pub fn from_plain_text(
        spine_href: impl Into<String>,
        title: impl Into<String>,
        raw: &str,
    ) -> Self {
        let normalized = raw.replace("\r\n", "\n");
        let mut raw_blocks = Vec::new();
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
            let style = BlockStyle {
                first_line_indent: matches!(kind, BlockKind::Paragraph) && has_cjk(trimmed),
                ..Default::default()
            };
            raw_blocks.push(TextBlock::plain(
                block_index,
                kind,
                trimmed.to_string(),
                style,
            ));
            block_index += 1;
        }

        Self::new(spine_href, title, raw_blocks)
    }

    pub fn total_text_bytes(&self) -> usize {
        self.blocks.iter().map(|b| b.text.len()).sum()
    }

    /// Approximate resident heap footprint of this parsed chapter in bytes.
    pub fn approx_bytes(&self) -> usize {
        let mut total = std::mem::size_of::<Self>()
            + self.spine_href.capacity()
            + self.title.capacity()
            + self.blocks.capacity() * std::mem::size_of::<TextBlock>()
            + self.virtual_chunks.capacity() * std::mem::size_of::<VirtualChunk>();
        for block in &self.blocks {
            total += block.text.capacity()
                + block.spans.capacity() * std::mem::size_of::<InlineSpan>()
                + block.anchor_ids.capacity() * std::mem::size_of::<(String, u32)>();
            if let Some(id) = &block.element_id {
                total += id.capacity();
            }
            for (id, _) in &block.anchor_ids {
                total += id.capacity();
            }
            for span in &block.spans {
                match span {
                    InlineSpan::Link { target, .. } => total += target.capacity(),
                    InlineSpan::InlineImage {
                        resource_key, alt, ..
                    } => total += resource_key.capacity() + alt.capacity(),
                    InlineSpan::Text { .. } | InlineSpan::LineBreak { .. } => {}
                }
            }
            match &block.kind {
                BlockKind::Image(img) => {
                    total += img.resource_key.capacity() + img.alt.capacity();
                    if let Some(cap) = &img.caption {
                        total += cap.capacity();
                    }
                    if let Some(svg) = &img.inline_svg {
                        total += svg.capacity();
                    }
                }
                BlockKind::SimpleTable { rows } => {
                    total += rows.capacity() * std::mem::size_of::<Vec<String>>();
                    for row in rows {
                        total += row.capacity() * std::mem::size_of::<String>();
                        for cell in row {
                            total += cell.capacity();
                        }
                    }
                }
                _ => {}
            }
        }
        total
    }

    /// Return the last chunk starting at or before this original document position.
    /// A single semantic block can span several chunks.
    pub fn chunk_for_position(&self, block_index: u32, byte_offset: u32) -> usize {
        self.virtual_chunks
            .partition_point(|chunk| {
                let first = &self.blocks[chunk.block_slice.start];
                (first.block_index, first.base_byte_offset) <= (block_index, byte_offset)
            })
            .saturating_sub(1)
    }

    /// Finds the original semantic `(block_index, byte_offset)` for an HTML element `id`.
    pub fn find_element_id(&self, target_id: &str) -> Option<(u32, u32)> {
        for block in &self.blocks {
            if block.element_id.as_deref() == Some(target_id) {
                return Some((block.block_index, block.base_byte_offset));
            }
            for (id, local_offset) in &block.anchor_ids {
                if id == target_id {
                    return Some((block.block_index, block.base_byte_offset + *local_offset));
                }
            }
        }
        None
    }

    /// Builds an enriched `ReadingAnchor` with `element_id` and normalized UTF-8 grapheme `context`
    /// starting at `(block_index, byte_offset)` (seamlessly crossing sub-chunk boundaries).
    pub fn anchor_at(&self, block_index: u32, byte_offset: u32) -> ReadingAnchor {
        let start = self.blocks.partition_point(|b| b.block_index < block_index);
        let end = start + self.blocks[start..].partition_point(|b| b.block_index == block_index);
        let chunks = &self.blocks[start..end];
        if chunks.is_empty() {
            return ReadingAnchor::at(&self.spine_href, block_index, byte_offset);
        }

        let mut element_id = chunks.first().and_then(|b| b.element_id.clone());
        // If an inline anchor_id is right at or before byte_offset inside this block, keep block id unless exact match.
        for chunk in chunks {
            for (id, local_off) in &chunk.anchor_ids {
                if chunk.base_byte_offset + *local_off == byte_offset {
                    element_id = Some(id.clone());
                    break;
                }
            }
        }

        // Gather context starting at byte_offset across sub-chunks of the same semantic block.
        let mut combined_tail = String::new();
        let mut snapped_offset = byte_offset;
        let mut found_start = false;

        for chunk in chunks {
            let chunk_start = chunk.base_byte_offset;
            let chunk_end = chunk_start + chunk.text.len() as u32;
            if !found_start {
                if byte_offset >= chunk_start && byte_offset <= chunk_end {
                    let local = (byte_offset - chunk_start) as usize;
                    let snapped_local = snap_to_grapheme_boundary(&chunk.text, local);
                    snapped_offset = chunk_start + snapped_local as u32;
                    combined_tail.push_str(&chunk.text[snapped_local..]);
                    found_start = true;
                }
            } else {
                combined_tail.push_str(&chunk.text);
            }
            if combined_tail.graphemes(true).count() >= 48 {
                break;
            }
        }

        let context = if !combined_tail.is_empty() {
            extract_prefix_graphemes(&combined_tail, 36)
        } else {
            // Fallback for image/empty blocks or offset at very end of block.
            chunks
                .last()
                .and_then(|last| extract_suffix_graphemes(&last.text, 24))
        };

        ReadingAnchor::with_metadata(
            &self.spine_href,
            block_index,
            snapped_offset,
            element_id,
            context,
        )
    }

    /// Resolves a `ReadingAnchor` (from saved JSON progress or TOC `#fragment`) into a guaranteed
    /// valid `(block_index, byte_offset)` on a UTF-8 grapheme boundary within this chapter.
    pub fn resolve_anchor(&self, anchor: &ReadingAnchor) -> (u32, u32) {
        if self.blocks.is_empty() {
            return (0, 0);
        }

        // 1. Explicit fragment navigation (e.g., TOC `#sec2`: block 0, offset 0, no context).
        if anchor.block_index == 0
            && anchor.byte_offset == 0
            && anchor.context.is_none()
            && let Some(id) = anchor.element_id.as_deref()
            && let Some(pos) = self.find_element_id(id)
        {
            return pos;
        }

        // 2. Direct coordinate lookup when semantic block exists and matches context (if provided).
        if let Some((snapped_block, snapped_offset, text_at)) =
            self.inspect_position(anchor.block_index, anchor.byte_offset)
        {
            let context_ok = match anchor.context.as_deref() {
                Some(ctx) if !ctx.is_empty() => context_matches(text_at.as_str(), ctx),
                _ => true,
            };
            if context_ok {
                return (snapped_block, snapped_offset);
            }
        }

        // 3. Recovery via HTML `element_id` if block indices shifted after a parser/book revision.
        if let Some(id) = anchor.element_id.as_deref()
            && let Some((eb, eo)) = self.find_element_id(id)
        {
            if let Some(ctx) = anchor.context.as_deref()
                && !ctx.is_empty()
                && let Some(off) = self.find_context_in_block(eb, ctx)
            {
                return (eb, off);
            }
            return (eb, eo);
        }

        // 4. Recovery via normalized text context across the chapter.
        if let Some(ctx) = anchor.context.as_deref()
            && !ctx.is_empty()
            && let Some(pos) = self.find_context_in_chapter(ctx)
        {
            return pos;
        }

        // 5. Fallback clamp to nearest valid block & grapheme boundary.
        let mut best = (self.blocks[0].block_index, self.blocks[0].base_byte_offset);
        for block in &self.blocks {
            if block.block_index == anchor.block_index {
                let start = block.base_byte_offset;
                let end = start + block.text.len() as u32;
                if anchor.byte_offset <= end {
                    let local = anchor.byte_offset.saturating_sub(start) as usize;
                    let snapped = snap_to_grapheme_boundary(&block.text, local) as u32;
                    return (block.block_index, start + snapped);
                }
                best = (block.block_index, end);
            } else if block.block_index < anchor.block_index {
                best = (block.block_index, block.base_byte_offset);
            } else {
                break;
            }
        }
        best
    }

    fn inspect_position(&self, block_index: u32, byte_offset: u32) -> Option<(u32, u32, String)> {
        let start = self.blocks.partition_point(|b| b.block_index < block_index);
        let end = start + self.blocks[start..].partition_point(|b| b.block_index == block_index);
        let chunks = &self.blocks[start..end];
        if chunks.is_empty() {
            return None;
        }
        let mut tail = String::new();
        let mut snapped = None;
        for chunk in chunks {
            let start = chunk.base_byte_offset;
            let end = start + chunk.text.len() as u32;
            if snapped.is_none() {
                if byte_offset >= start && byte_offset <= end {
                    let local = (byte_offset - start) as usize;
                    let snapped_local = snap_to_grapheme_boundary(&chunk.text, local);
                    snapped = Some(start + snapped_local as u32);
                    tail.push_str(&chunk.text[snapped_local..]);
                }
            } else {
                tail.push_str(&chunk.text);
            }
            if tail.len() >= 192 {
                break;
            }
        }
        snapped.map(|off| (block_index, off, tail))
    }

    fn find_context_in_block(&self, block_index: u32, ctx: &str) -> Option<u32> {
        let start = self.blocks.partition_point(|b| b.block_index < block_index);
        let end = start + self.blocks[start..].partition_point(|b| b.block_index == block_index);
        let chunks = &self.blocks[start..end];
        let base = chunks.first()?.base_byte_offset;
        if chunks.len() == 1 {
            let found = chunks[0].text.find(ctx)?;
            return Some(base + snap_to_grapheme_boundary(&chunks[0].text, found) as u32);
        }
        let mut full = String::new();
        for chunk in chunks {
            full.push_str(&chunk.text);
        }
        let found = full.find(ctx)?;
        Some(base + snap_to_grapheme_boundary(&full, found) as u32)
    }

    fn find_context_in_chapter(&self, ctx: &str) -> Option<(u32, u32)> {
        let mut i = 0;
        while i < self.blocks.len() {
            let bidx = self.blocks[i].block_index;
            let mut j = i + 1;
            while j < self.blocks.len() && self.blocks[j].block_index == bidx {
                j += 1;
            }
            if j == i + 1 {
                if let Some(pos) = self.blocks[i].text.find(ctx) {
                    let snapped = snap_to_grapheme_boundary(&self.blocks[i].text, pos) as u32;
                    return Some((bidx, self.blocks[i].base_byte_offset + snapped));
                }
            } else {
                let mut joined = String::new();
                for chunk in &self.blocks[i..j] {
                    joined.push_str(&chunk.text);
                }
                if let Some(pos) = joined.find(ctx) {
                    let snapped = snap_to_grapheme_boundary(&joined, pos) as u32;
                    return Some((bidx, self.blocks[i].base_byte_offset + snapped));
                }
            }
            i = j;
        }
        None
    }
}

fn context_matches(text_at_anchor: &str, ctx: &str) -> bool {
    if text_at_anchor.starts_with(ctx) {
        return true;
    }
    // Accept prefix match of at least 8 graphemes (or full ctx if shorter) in case trailing text changed.
    let probe: String = ctx.graphemes(true).take(8).collect();
    !probe.is_empty() && text_at_anchor.starts_with(&probe)
}

fn extract_prefix_graphemes(text: &str, count: usize) -> Option<String> {
    let snippet: String = text.graphemes(true).take(count).collect();
    let trimmed = snippet.trim_end();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn extract_suffix_graphemes(text: &str, count: usize) -> Option<String> {
    let gs: Vec<&str> = text.graphemes(true).collect();
    let start = gs.len().saturating_sub(count);
    let snippet: String = gs[start..].concat();
    let trimmed = snippet.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Snaps `offset` down to the nearest valid UTF-8 grapheme cluster start boundary in `text`.
pub fn snap_to_grapheme_boundary(text: &str, offset: usize) -> usize {
    if offset == 0 || text.is_empty() {
        return 0;
    }
    if offset >= text.len() {
        return text.len();
    }
    let mut last = 0usize;
    for (idx, _) in text.grapheme_indices(true) {
        if idx > offset {
            break;
        }
        last = idx;
    }
    last
}

/// Groups `blocks` into virtual chunks of at most ~`target_bytes` while keeping original
/// `block_index` and `base_byte_offset` untouched.
pub fn build_virtual_chunks(blocks: &[TextBlock], target_bytes: usize) -> Vec<VirtualChunk> {
    if blocks.is_empty() {
        return Vec::new();
    }
    let target = target_bytes.max(1);
    let mut chunks = Vec::new();
    let mut slice_start = 0usize;
    let mut acc_bytes = 0usize;

    for (idx, block) in blocks.iter().enumerate() {
        let block_bytes = block.text.len().max(1);
        if idx > slice_start && acc_bytes + block_bytes > target {
            chunks.push(VirtualChunk {
                chunk_index: chunks.len(),
                block_slice: slice_start..idx,
                first_block_index: blocks[slice_start].block_index,
                last_block_index: blocks[idx - 1].block_index,
                byte_len: acc_bytes,
            });
            slice_start = idx;
            acc_bytes = 0;
        }
        acc_bytes += block_bytes;
    }

    chunks.push(VirtualChunk {
        chunk_index: chunks.len(),
        block_slice: slice_start..blocks.len(),
        first_block_index: blocks[slice_start].block_index,
        last_block_index: blocks[blocks.len() - 1].block_index,
        byte_len: acc_bytes,
    });
    chunks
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
/// preferring sentence-ending punctuation or whitespace, and falling back to
/// any safe grapheme boundary when text has no punctuation or spaces.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_keeps_only_intersecting_spans_and_assigns_boundary_images_once() {
        let size = MAX_PARAGRAPH_CHUNK_BYTES;
        let mut block = TextBlock::plain(
            0,
            BlockKind::Paragraph,
            "a".repeat(size + 4),
            BlockStyle::default(),
        );
        let boundary = size as u32;
        let image = |byte_offset| InlineSpan::InlineImage {
            resource_key: "img".into(),
            alt: String::new(),
            byte_offset,
        };
        let link = |byte_range| InlineSpan::Link {
            target: "dest".into(),
            is_footnote_ref: false,
            byte_range,
            style: InlineStyle::default(),
        };
        block.spans = vec![
            InlineSpan::Text {
                byte_range: 0..8,
                style: InlineStyle {
                    bold: true,
                    ..Default::default()
                },
            },
            link(8..12),
            image(12),
            InlineSpan::LineBreak { byte_offset: 14 },
            link(boundary - 2..boundary + 2),
            image(boundary),
            image(boundary + 4),
        ];
        let parts = block.split_if_needed(size);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].spans.len(), 5);
        assert_eq!(parts[0].spans[4], link(boundary - 2..boundary));
        assert_eq!(parts[1].spans, [link(0..2), image(0), image(4)]);
    }
}
