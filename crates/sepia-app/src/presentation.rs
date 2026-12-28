//! Reading modes operate on the worker's paginated lines, in physical pixels.
use std::sync::{Arc, Weak};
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

/// A view borrows complete columns or clipped rows from the raster cache.
/// The paper underneath already has the current palette's background color.
#[derive(Clone)]
pub struct PageView {
    width: u32,
    height: u32,
    bands: Vec<Band>,
    pub render_elapsed_us: u64,
    pub from_cache: bool,
    background: [u8; 4],
}

#[derive(Clone)]
struct Band {
    x: u32,
    y: u32,
    width: u32,
    rows: u32,
    start: usize,
    pixels: Arc<[u8]>,
    missing_glyphs: bool,
}

impl Band {
    fn data(&self) -> &[u8] {
        &self.pixels[self.start..self.start + self.rows as usize * self.width as usize * 4]
    }
}

/// Keep a single span per row. Interior spaces are cheaper to paint than
/// to split into individual draws. The last partial group can include ink.
#[inline]
fn ink_span<'a>(row: &'a [u8], paper: &[[u8; 4]; 16]) -> Option<(usize, &'a [u8])> {
    let paper = paper.as_flattened();
    let mut pixels = row;
    while let Some(rest) = pixels.strip_prefix(paper) {
        pixels = rest;
    }
    let offset = (row.len() - pixels.len()) / 4;
    while let Some(rest) = pixels.strip_suffix(paper) {
        pixels = rest;
    }
    if pixels.len() < paper.len() && pixels == &paper[..pixels.len()] {
        None
    } else {
        Some((offset, pixels))
    }
}

impl PageView {
    fn new(width: u32, height: u32, palette: ThemePalette) -> Self {
        Self {
            width,
            height,
            bands: Vec::new(),
            render_elapsed_us: 0,
            from_cache: true,
            background: palette.bg,
        }
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn missing_glyphs(&self) -> bool {
        self.bands.iter().any(|band| band.missing_glyphs)
    }

    fn push(&mut self, page: RenderedPage, x: u32, y: u32, first: u32, rows: u32) {
        let stride = page.width as usize * 4;
        let start = first as usize * stride;
        // Hundreds of very short pages may fit on screen. Only the first
        // two may pin a full cache entry; retain just the rows after that.
        let (pixels, start) = if self.bands.len() >= 2 && rows < page.height {
            (
                Arc::from(&page.rgba[start..start + rows as usize * stride]),
                0,
            )
        } else {
            (page.rgba, start)
        };
        self.from_cache &= page.from_cache;
        self.render_elapsed_us += page.render_elapsed_us;
        self.bands.push(Band {
            x,
            y,
            width: page.width,
            rows,
            start,
            pixels,
            missing_glyphs: page.missing_glyphs,
        });
    }

    pub fn single(page: RenderedPage, palette: ThemePalette) -> Self {
        let mut view = Self::new(page.width, page.height, palette);
        view.push(page, 0, 0, 0, view.height);
        view
    }

    pub fn spread(
        left: RenderedPage,
        right: Option<RenderedPage>,
        width: u32,
        margin: f32,
        palette: ThemePalette,
    ) -> Self {
        let start = Instant::now();
        let height = left.height;
        let column = left.width;
        let mut view = Self::new(width, height, palette);
        view.push(left, 0, 0, 0, height);
        if let Some(page) = right {
            view.push(page, width - column, 0, 0, height);
        }
        // Blend the hairline over the first pixel of the right page for an
        // even width. An odd width leaves a single paper pixel between pages.
        let top = (margin.floor() as u32).min(height);
        let bottom = ((margin + (height as f32 - 2.0 * margin).max(1.)).ceil() as u32).min(height);
        if top < bottom {
            let right = view.bands.get(1).filter(|band| band.x == column);
            let mut rule = Vec::with_capacity((bottom - top) as usize * 4);
            for y in top..bottom {
                let mut color = palette.bg;
                if let Some(band) = right {
                    let pixel = y as usize * column as usize * 4;
                    color.copy_from_slice(&band.pixels[pixel..pixel + 4]);
                }
                for (channel, ink) in color[..3].iter_mut().zip(palette.muted) {
                    *channel =
                        ((u32::from(ink) * 90 + u32::from(*channel) * 165 + 127) / 255) as u8;
                }
                rule.extend_from_slice(&color);
            }
            view.bands.push(Band {
                x: column,
                y: top,
                width: 1,
                rows: bottom - top,
                start: 0,
                pixels: rule.into(),
                missing_glyphs: false,
            });
        }
        view.render_elapsed_us += start.elapsed().as_micros() as u64;
        view
    }

    pub fn paint(&self, frame: &mut cpui::Frame<'_>, rect: cpui::Rect, clip: cpui::Rect) {
        let scale = frame.scale();
        // Round the origin only once. Both the hit boxes and the raster
        // offsets are expressed in whole device pixels relative to it.
        let left = (rect.x * scale).round();
        let top = (rect.y * scale).round();
        // The panel has already painted the paper. Skip whole groups of 16
        // paper pixels on both edges, including the blank rows between lines.
        let paper = [self.background; 16];
        for band in &self.bands {
            let stride = band.width as usize * 4;
            let x = left + band.x as f32;
            let y = top + band.y as f32;
            for (i, row) in band.data().chunks_exact(stride).enumerate() {
                let Some((offset, pixels)) = ink_span(row, &paper) else {
                    continue;
                };
                let at = ((x + offset as f32) / scale, (y + i as f32) / scale);
                frame.pixels(at, (pixels.len() / 4) as u32, 1, pixels, clip);
            }
        }
    }

    /// Reference pixels for the layout and navigation regression suite.
    #[cfg(test)]
    pub fn rgba(&self) -> Arc<[u8]> {
        let stride = self.width as usize * 4;
        let mut image = self
            .background
            .repeat(self.width as usize * self.height as usize);
        for band in &self.bands {
            for (i, row) in band
                .data()
                .chunks_exact(band.width as usize * 4)
                .enumerate()
            {
                let start = (band.y as usize + i) * stride + band.x as usize * 4;
                image[start..start + row.len()].copy_from_slice(row);
            }
        }
        image.into()
    }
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
    previous: Option<PreviousView>,
}

// Only the display owns the last view. Reuse either visible page even if
// it has already fallen out of the raster cache on a high-DPI display.
struct PreviousView {
    first_page: usize,
    generation: u64,
    palette: ThemePalette,
    view: Weak<PageView>,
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

    /// Device pixel shift and the exact half-open range for each page body.
    pub fn visible_pages(
        &self,
        pos: ScrollPosition,
    ) -> impl Iterator<Item = (usize, i64, std::ops::Range<u32>)> + '_ {
        let end = pos.offset.saturating_add(self.visible);
        (self.page_at(pos.offset)..self.starts.len() - 1)
            .take_while(move |&i| self.starts[i] < end)
            .map(move |i| {
                let top = self.starts[i];
                let from = top.max(pos.offset) - pos.offset + self.margin;
                let to = self.starts[i + 1].min(end) - pos.offset + self.margin;
                (i, i64::from(top) - i64::from(pos.offset), from..to)
            })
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

    /// Share the same row boundaries with footnote hit testing and highlights.
    pub fn render(
        &mut self,
        chapter: &ChapterLayout,
        pos: ScrollPosition,
        palette: ThemePalette,
        generation: u64,
        mut page: impl FnMut(usize) -> Option<RenderedPage>,
    ) -> Option<Arc<PageView>> {
        let start = Instant::now();
        let mut view = PageView::new(
            chapter.viewport_width_px,
            chapter.viewport_height_px,
            palette,
        );
        let previous = self
            .previous
            .as_ref()
            .filter(|p| p.generation == generation && p.palette == palette)
            .and_then(|p| Some((p.first_page, p.view.upgrade()?)));
        let page_bytes = view.width as usize * view.height as usize * 4;
        for (index, dy, clip) in self.visible_pages(pos) {
            let first = (i64::from(clip.start) - dy) as u32;
            let retained = previous.as_ref().and_then(|(start, old)| {
                old.bands
                    .get(index.checked_sub(*start)?)
                    .filter(|band| band.pixels.len() == page_bytes)
            });
            let tile = match retained {
                Some(band) => RenderedPage {
                    width: view.width,
                    height: view.height,
                    rgba: band.pixels.clone(),
                    from_cache: true,
                    render_elapsed_us: 0,
                    missing_glyphs: band.missing_glyphs,
                },
                None => page(index)?,
            };
            view.push(tile, 0, clip.start, first, clip.end - clip.start);
        }
        view.render_elapsed_us = start.elapsed().as_micros() as u64;
        let view = Arc::new(view);
        self.previous = Some(PreviousView {
            first_page: self.page_at(pos.offset),
            generation,
            palette,
            view: Arc::downgrade(&view),
        });
        Some(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cropped_row_keeps_every_non_paper_pixel() {
        let bg = [246u8, 244, 238, 255];
        let paper = [bg; 16];
        for width in 1..80 {
            let mut row = bg.repeat(width);
            assert!(ink_span(&row, &paper).is_none());
            for pixel in 0..width {
                for channel in 0..4 {
                    let index = pixel * 4 + channel;
                    row[index] ^= 1;
                    let (left, data) = ink_span(&row, &paper).unwrap();
                    assert!(left <= pixel && left + data.len() / 4 > pixel);
                    assert_eq!(data, &row[left * 4..left * 4 + data.len()]);
                    row[index] ^= 1;
                }
            }
        }
    }
}
