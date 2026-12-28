//! Project original UTF-8 ranges onto the visible page(s); keep the page
//! cache independent of transient highlights and popup state.
use cpui::Rect;
use sepia_core::{ChapterDoc, InlineSpan};
use sepia_layout::{ChapterLayout, PositionedLine};

use crate::presentation::{ScrollMap, ScrollPosition};
use crate::search::Selection;

#[derive(Default)]
pub struct Regions {
    pub highlights: Vec<Rect>,
    pub notes: Vec<(Rect, String)>,
}

impl Regions {
    pub fn visible(
        doc: &ChapterDoc,
        layout: &ChapterLayout,
        page: usize,
        scrolling: Option<(&ScrollMap, ScrollPosition)>,
        selection: Option<&Selection>,
    ) -> Self {
        let mut regions = Self::default();
        if let Some((map, pos)) = scrolling {
            for (index, dy, clip) in map.visible_pages(pos) {
                regions.append_page(
                    doc,
                    layout,
                    index,
                    0.0,
                    dy as f32,
                    clip.start as f32..clip.end as f32,
                    selection,
                );
            }
        } else {
            regions.append_page(
                doc,
                layout,
                page,
                0.0,
                0.0,
                0.0..layout.viewport_height_px as f32,
                selection,
            );
        }
        regions
    }

    #[allow(clippy::too_many_arguments)]
    pub fn append_page(
        &mut self,
        doc: &ChapterDoc,
        layout: &ChapterLayout,
        index: usize,
        dx: f32,
        dy: f32,
        clip: std::ops::Range<f32>,
        selection: Option<&Selection>,
    ) {
        let margin = layout.margin_x_px + dx;
        for line in &layout.pages[index].lines {
            let top = (line.top_px + dy).max(clip.start);
            let bottom = (line.top_px + dy + line.line_height_px).min(clip.end);
            if top >= bottom {
                continue;
            }
            let rect = |start, end| bounds(line, start, end, margin, top, bottom);
            if let Some(hit) = selection
                && hit.block == line.block_index
                && let Some(r) = rect(hit.bytes.start, hit.bytes.end)
            {
                self.highlights.push(r);
            }
            let first = doc
                .blocks
                .partition_point(|b| b.block_index < line.block_index);
            for b in doc.blocks[first..]
                .iter()
                .take_while(|b| b.block_index == line.block_index)
            {
                if b.base_byte_offset >= line.byte_end {
                    break;
                }
                if b.base_byte_offset + b.text.len() as u32 <= line.byte_start {
                    continue;
                }
                for span in &b.spans {
                    if let InlineSpan::Link {
                        target,
                        is_footnote_ref: true,
                        byte_range,
                        ..
                    } = span
                        && let Some(r) = rect(
                            b.base_byte_offset + byte_range.start,
                            b.base_byte_offset + byte_range.end,
                        )
                    {
                        self.notes.push((r, target.clone()));
                    }
                }
            }
        }
    }
}

fn bounds(
    line: &PositionedLine,
    start: u32,
    end: u32,
    margin: f32,
    top: f32,
    bottom: f32,
) -> Option<Rect> {
    if end <= line.byte_start || start >= line.byte_end {
        return None;
    }
    let mut left = f32::INFINITY;
    let mut right = f32::NEG_INFINITY;
    for c in &line.clusters {
        if c.end > start && c.start < end {
            left = left.min(c.x);
            right = right.max(c.x + c.width);
        }
    }
    (right > left).then(|| {
        Rect::new(
            margin + line.x_offset_px + left,
            top,
            right - left,
            bottom - top,
        )
    })
}
