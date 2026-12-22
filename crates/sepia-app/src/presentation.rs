//! Reading modes operate on the worker's paginated lines, in physical pixels.
use std::sync::Arc;
use std::time::Instant;

use sepia_core::{ChapterDoc, ReadingAnchor, ThemePalette};
use sepia_layout::{ChapterLayout, LayoutParams, PageLayout};
use sepia_render::RenderedPage;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReadingMode {
    #[default]
    Single,
    Spread,
    Scroll,
}

impl ReadingMode {
    pub const CHOICES: [(Self, &'static str); 3] = [
        (Self::Single, "单页"),
        (Self::Spread, "双页"),
        (Self::Scroll, "连续滚动"),
    ];

    // A narrow window can temporarily leave too little room for two columns.
    pub fn effective(self, width: u32, scale: f32) -> Self {
        if self == Self::Spread && (width as f32) < 600.0 * scale {
            Self::Single
        } else {
            self
        }
    }

    pub fn column_width(self, width: u32) -> u32 {
        if self == Self::Spread {
            width / 2
        } else {
            width
        }
    }

    pub fn column_params(self, viewport: &LayoutParams) -> LayoutParams {
        let mut params = viewport.clone();
        params.viewport_width_px = self.column_width(viewport.viewport_width_px);
        params
    }
}

/// Composes a left single-column rendered page and an optional right single-column
/// rendered page (from the same chapter, next virtual chunk, or next chapter) into
/// a full-viewport two-page spread with a subtle center divider rule.
pub fn compose_spread(
    left: &RenderedPage,
    right: Option<&RenderedPage>,
    viewport_width: u32,
    margin_y_px: f32,
    palette: ThemePalette,
) -> RenderedPage {
    let start = Instant::now();
    let col_w = left.width as usize;
    let width = viewport_width.max(1) as usize;
    let height = left.height as usize;
    let col_stride = col_w * 4;
    let out_stride = width * 4;
    let dx = width.saturating_sub(col_w);
    let dx_bytes = dx * 4;

    let mut rgba: Arc<[u8]> = std::iter::repeat_n(0u8, out_stride * height).collect();
    let buf = Arc::get_mut(&mut rgba).expect("freshly allocated spread buffer");

    for y in 0..height {
        let dst = &mut buf[y * out_stride..(y + 1) * out_stride];
        let src_range = y * col_stride..(y + 1) * col_stride;
        dst[..col_stride].copy_from_slice(&left.rgba[src_range.clone()]);
        if dx_bytes > col_stride {
            fill_rgba(&mut dst[col_stride..dx_bytes], palette.bg);
        }
        if let Some(right) = right {
            dst[dx_bytes..dx_bytes + col_stride].copy_from_slice(&right.rgba[src_range]);
        } else {
            fill_rgba(&mut dst[dx_bytes..], palette.bg);
        }
    }

    // Draw the 1px vertical spine rule matching sepia-render's FillKind::Rule alpha blend.
    let rule_x = col_w.min(width.saturating_sub(1));
    let rule_h = (height as f32 - 2.0 * margin_y_px).max(1.0);
    let y0 = (margin_y_px.floor() as i32).clamp(0, height as i32) as usize;
    let y1 = ((margin_y_px + rule_h).ceil() as i32).clamp(0, height as i32) as usize;
    const RULE_ALPHA: u32 = 90;
    const INV_ALPHA: u32 = 255 - RULE_ALPHA;
    let sr = palette.muted[0] as u32 * RULE_ALPHA;
    let sg = palette.muted[1] as u32 * RULE_ALPHA;
    let sb = palette.muted[2] as u32 * RULE_ALPHA;
    for y in y0..y1 {
        let off = y * out_stride + rule_x * 4;
        buf[off] = div255_round(sr + buf[off] as u32 * INV_ALPHA);
        buf[off + 1] = div255_round(sg + buf[off + 1] as u32 * INV_ALPHA);
        buf[off + 2] = div255_round(sb + buf[off + 2] as u32 * INV_ALPHA);
        buf[off + 3] = 255;
    }

    let from_cache = left.from_cache && right.is_none_or(|r| r.from_cache);
    let render_elapsed_us = left
        .render_elapsed_us
        .saturating_add(right.map_or(0, |r| r.render_elapsed_us))
        .saturating_add(start.elapsed().as_micros() as u64);
    RenderedPage {
        width: viewport_width.max(1),
        height: left.height,
        rgba,
        render_elapsed_us,
        from_cache,
    }
}

#[inline(always)]
fn div255_round(v: u32) -> u8 {
    let t = v + 128;
    ((t + (t >> 8)) >> 8) as u8
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollPosition {
    pub offset: u32,
    pub limit: u32,
    pub step: u32,
    /// Signed distance from the anchored line, including gaps between paragraphs.
    pub anchor_delta: i64,
}

/// Offsets of the page bodies in a continuous strip, plus its end. Discard
/// unused page bottoms and repeated margins, keeping the outside margins fixed.
pub struct ScrollMap {
    starts: Vec<u32>,
    margin: u32,
    visible: u32,
    step: u32,
    previous: Option<ScrollFrame>,
}

struct ScrollFrame {
    offset: u32,
    paint_generation: u64,
    palette: ThemePalette,
    /// Shared via Arc with the UI's currently displayed `page_bitmap` (cleared on mode/layout/shelf switches).
    rgba: Arc<[u8]>,
}

impl ScrollMap {
    pub fn new(chapter: &ChapterLayout) -> Self {
        let margin = chapter.margin_y_px as u32;
        let visible = chapter.viewport_height_px.saturating_sub(2 * margin).max(1);
        let mut starts = Vec::with_capacity(chapter.pages.len() + 1);
        let mut y = 0u32;
        for page in &chapter.pages {
            starts.push(y);
            let bottom = page
                .lines
                .last()
                .map_or(0.0, |l| l.top_px + l.line_height_px);
            let bottom = page
                .images
                .iter()
                .map(|i| i.y + i.height)
                .chain(page.decorations.iter().map(|d| d.y + d.height))
                .fold(bottom, f32::max);
            let height = (bottom.ceil() as u32)
                .saturating_sub(margin)
                .clamp(1, visible);
            y = y.saturating_add(height);
        }
        starts.push(y);
        let overlap = chapter
            .pages
            .iter()
            .find_map(|p| p.lines.first())
            .map_or(0, |line| line.line_height_px.ceil() as u32);
        Self {
            starts,
            margin,
            visible,
            step: visible - overlap.min(visible / 3),
            previous: None,
        }
    }

    pub fn clear_frame(&mut self) {
        self.previous = None;
    }

    pub fn approx_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.starts.capacity() * std::mem::size_of::<u32>()
    }

    fn position(&self, y: u32) -> ScrollPosition {
        let limit = self.starts.last().unwrap().saturating_sub(self.visible);
        ScrollPosition {
            offset: y.min(limit),
            limit,
            step: self.step,
            anchor_delta: 0,
        }
    }

    fn page_at(&self, y: u32) -> usize {
        self.starts
            .partition_point(|&top| top <= y)
            .saturating_sub(1)
            .min(self.starts.len() - 2)
    }

    /// Same viewport transform used when copying rows from cached page images.
    pub fn visible_pages(
        &self,
        pos: ScrollPosition,
        mut visit: impl FnMut(usize, f32, std::ops::Range<f32>),
    ) {
        let end = pos.offset.saturating_add(self.visible);
        for index in self.page_at(pos.offset)..self.starts.len() - 1 {
            let top = self.starts[index];
            if top >= end {
                break;
            }
            let from = top.max(pos.offset) - pos.offset + self.margin;
            let to = self.starts[index + 1].min(end) - pos.offset + self.margin;
            visit(
                index,
                (i64::from(top) - i64::from(pos.offset)) as f32,
                from as f32..to as f32,
            );
        }
    }

    pub fn at_anchor(&self, page: &PageLayout, anchor: &ReadingAnchor) -> ScrollPosition {
        let key = (anchor.block_index, anchor.byte_offset, anchor.inline_offset);
        let line = page
            .lines
            .iter()
            .rev()
            .find(|l| (l.block_index, l.byte_start, l.inline_offset) <= key);
        let image = page
            .images
            .iter()
            .find(|i| i.block_index == anchor.block_index && i.byte_offset == anchor.byte_offset);
        let top = match (line, image) {
            // A figure and its first caption line share a source position.
            // Use the earlier top, but keep distinct inline-image anchors.
            (Some(l), Some(img))
                if l.block_index == anchor.block_index && anchor.inline_offset == 0 =>
            {
                img.y.min(l.top_px)
            }
            (Some(l), _) if l.block_index == anchor.block_index => l.top_px,
            (_, Some(img)) => img.y,
            (Some(l), _) => l.top_px,
            _ => self.margin as f32,
        };
        self.position(self.starts[page.page_index] + (top as u32).saturating_sub(self.margin))
    }

    pub fn scroll_to(
        &self,
        chapter: &ChapterLayout,
        doc: &ChapterDoc,
        offset: u32,
    ) -> (usize, ReadingAnchor, ScrollPosition) {
        let mut pos = self.position(offset);
        let index = self.page_at(pos.offset);
        let page = &chapter.pages[index];
        let y = (pos.offset - self.starts[index] + self.margin) as f32;
        let line = page.lines.iter().find(|l| l.top_px + l.line_height_px > y);
        let image = page.images.iter().find(|i| i.y + i.height > y);
        let anchor = match (line, image) {
            (Some(l), img) if img.is_none_or(|img| img.block_index >= l.block_index) => {
                let mut a = doc.anchor_at(l.block_index, l.byte_start);
                a.inline_offset = l.inline_offset;
                a
            }
            (_, Some(img)) => doc.anchor_at(img.block_index, img.byte_offset),
            _ => page.first_anchor_in_doc(doc),
        };
        let aligned = self.at_anchor(page, &anchor);
        pos.anchor_delta = i64::from(pos.offset) - i64::from(aligned.offset);
        (index, anchor, pos)
    }

    /// The renderer caches full pages. A wheel event copies only visible rows,
    /// never allocating an image as tall as the entire book or chapter.
    pub fn render(
        &mut self,
        chapter: &ChapterLayout,
        pos: ScrollPosition,
        palette: ThemePalette,
        paint_generation: u64,
        mut page: impl FnMut(usize) -> Option<RenderedPage>,
    ) -> Option<RenderedPage> {
        let start = Instant::now();
        let width = chapter.viewport_width_px;
        let height = chapter.viewport_height_px;
        let stride = width as usize * 4;
        let total_bytes = stride * height as usize;
        let mut rgba: Arc<[u8]> = std::iter::repeat_n(0u8, total_bytes).collect();
        let buf = Arc::get_mut(&mut rgba).expect("freshly allocated scroll buffer");
        let top_bytes = (self.margin as usize * stride).min(total_bytes);
        fill_rgba(&mut buf[..top_bytes], palette.bg);
        let mut cursor = top_bytes;
        let mut from_cache = true;
        let end = pos.offset.saturating_add(self.visible);
        let previous = self
            .previous
            .as_ref()
            .filter(|p| p.paint_generation == paint_generation && p.palette == palette);
        for index in self.page_at(pos.offset)..self.starts.len() - 1 {
            let top = self.starts[index];
            if top >= end {
                break;
            }
            let first = top.max(pos.offset);
            let last = self.starts[index + 1].min(end);
            let len = (last - first) as usize * stride;
            // A high-DPI page may evict its neighbor. Reuse the displayed
            // rows so only pages with newly exposed content need a lookup.
            if let Some(prev) = previous
                && first >= prev.offset
                && last <= prev.offset.saturating_add(self.visible)
            {
                let src = (first - prev.offset + self.margin) as usize * stride;
                buf[cursor..cursor + len].copy_from_slice(&prev.rgba[src..src + len]);
                cursor += len;
                continue;
            }
            let tile = page(index)?;
            from_cache &= tile.from_cache;
            let src = (first - top + self.margin) as usize * stride;
            buf[cursor..cursor + len].copy_from_slice(&tile.rgba[src..src + len]);
            cursor += len;
        }
        fill_rgba(&mut buf[cursor..], palette.bg);
        self.previous = Some(ScrollFrame {
            offset: pos.offset,
            paint_generation,
            palette,
            rgba: rgba.clone(),
        });
        Some(RenderedPage {
            width,
            height,
            rgba,
            render_elapsed_us: start.elapsed().as_micros() as u64,
            from_cache,
        })
    }
}

fn fill_rgba(dst: &mut [u8], bg: [u8; 4]) {
    for px in dst.as_chunks_mut::<4>().0 {
        *px = bg;
    }
}
