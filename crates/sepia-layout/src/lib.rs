//! Shape normalized chapter blocks into lines, then paginate in physical pixels.

mod fonts;
mod model;
mod pagination;
mod reflow;
mod shaping;
#[cfg(test)]
mod tests;

use std::time::Instant;

use parley::{FontContext, LayoutContext};
use sepia_core::{ChapterDoc, ImageBlockData};

pub use fonts::{LoadedFontInfo, discover_font_dir};
pub use model::{
    ChapterLayout, FillKind, LayoutParams, NormalizedCoords, PageDecoration, PageLayout,
    PositionedGlyph, PositionedGlyphRun, PositionedImage, PositionedLine, RunColorKind,
    TextCluster,
};
pub use reflow::{DEFAULT_LAYOUT_CACHE_BYTES, ReflowCache};

pub struct LayoutEngine {
    font_cx: FontContext,
    layout_cx: LayoutContext<RunColorKind>,
    loaded_fonts: Vec<LoadedFontInfo>,
    pending_fonts: Vec<fonts::PendingFont>,
    #[cfg(test)]
    text_passes: TextPasses,
}

#[cfg(test)]
#[derive(Default)]
struct TextPasses {
    shaped: usize,
    broken: usize,
}

impl LayoutEngine {
    /// Lays out and paginates `doc` into physical-pixel `PageLayout`s without external image probing.
    pub fn layout_chapter(&mut self, doc: &ChapterDoc, params: &LayoutParams) -> ChapterLayout {
        self.layout_chapter_with_images(doc, params, &mut |_| None)
    }

    /// Lays out and paginates `doc`, querying `image_sizer` for natural `(width, height)` pixel
    /// dimensions (header-only) of image/SVG blocks so aspect ratios fit cleanly without decoding.
    pub fn layout_chapter_with_images<F>(
        &mut self,
        doc: &ChapterDoc,
        params: &LayoutParams,
        image_sizer: &mut F,
    ) -> ChapterLayout
    where
        F: FnMut(&ImageBlockData) -> Option<(u32, u32)>,
    {
        self.layout_block_range_with_images(
            doc,
            0..doc.blocks.len(),
            params,
            image_sizer,
            &mut [],
            &|| false,
        )
        .expect("unconditional layout")
    }

    /// Paginate one virtual chunk, using its neighbors in the original document
    /// to recognize continuations of split paragraphs and list items.
    pub fn layout_chunk_with_images<F>(
        &mut self,
        doc: &ChapterDoc,
        chunk_index: usize,
        params: &LayoutParams,
        image_sizer: &mut F,
    ) -> ChapterLayout
    where
        F: FnMut(&ImageBlockData) -> Option<(u32, u32)>,
    {
        self.layout_block_range_with_images(
            doc,
            chunk_range(doc, chunk_index),
            params,
            image_sizer,
            &mut [],
            &|| false,
        )
        .expect("unconditional layout")
    }

    /// On-demand cluster computation for a single semantic block (e.g. search highlight)
    /// when normal layout skipped storing per-grapheme clusters for plain body text.
    pub fn populate_block_clusters<F>(
        &mut self,
        doc: &ChapterDoc,
        chapter: &mut ChapterLayout,
        column_params: &LayoutParams,
        block_index: u32,
        image_sizer: &mut F,
    ) where
        F: FnMut(&ImageBlockData) -> Option<(u32, u32)>,
    {
        let needs_clusters = chapter.pages.iter().any(|page| {
            page.lines
                .iter()
                .any(|line| line.block_index == block_index && line.clusters.is_empty())
        });
        if !needs_clusters {
            return;
        }
        let start = doc.blocks.partition_point(|b| b.block_index < block_index);
        let end = doc.blocks[start..].partition_point(|b| b.block_index == block_index) + start;
        if start >= end {
            return;
        }
        let Some(items) = self.shape_blocks(
            doc,
            start..end,
            column_params,
            image_sizer,
            &mut [],
            &|| false,
            true,
        ) else {
            return;
        };
        let computed: Vec<_> = items
            .into_iter()
            .filter_map(|item| match item {
                FlowItem::Line(line) => Some((line.byte_start, line.byte_end, line.clusters)),
                _ => None,
            })
            .collect();
        if computed.is_empty() {
            return;
        }
        for page in &mut chapter.pages {
            for line in &mut page.lines {
                if line.block_index == block_index
                    && line.clusters.is_empty()
                    && let Some((_, _, clusters)) = computed
                        .iter()
                        .find(|(s, e, _)| *s == line.byte_start && *e == line.byte_end)
                {
                    line.clusters = clusters.clone();
                }
            }
        }
    }

    fn layout_block_range_with_images<F>(
        &mut self,
        doc: &ChapterDoc,
        block_range: std::ops::Range<usize>,
        params: &LayoutParams,
        image_sizer: &mut F,
        cached: &mut [reflow::Slot],
        cancelled: &dyn Fn() -> bool,
    ) -> Option<ChapterLayout>
    where
        F: FnMut(&ImageBlockData) -> Option<(u32, u32)>,
    {
        let started = Instant::now();
        let scale = params.scale_factor.max(0.5);
        let content_w = params.content_width_px();
        let content_h = params.content_height_px();
        let margin_x = params.margin_x_px();
        let margin_y = params.margin_y_px();

        let items = self.shape_blocks(
            doc,
            block_range,
            params,
            image_sizer,
            cached,
            cancelled,
            false,
        )?;
        let total_lines = items
            .iter()
            .filter(|it| matches!(it, FlowItem::Line(_)))
            .count();
        let pages =
            pagination::paginate_items(items, margin_x, margin_y, content_w, content_h, scale);

        Some(ChapterLayout {
            spine_href: doc.spine_href.clone(),
            viewport_width_px: params.viewport_width_px,
            viewport_height_px: params.viewport_height_px,
            scale_factor: scale,
            margin_x_px: margin_x,
            margin_y_px: margin_y,
            pages,
            total_lines,
            layout_elapsed_us: started.elapsed().as_micros() as u64,
        })
    }
}

fn chunk_range(doc: &ChapterDoc, index: usize) -> std::ops::Range<usize> {
    let chunks = &doc.virtual_chunks;
    match chunks.get(index).or_else(|| chunks.last()) {
        Some(chunk) => chunk.block_slice.clone(),
        None => 0..doc.blocks.len(),
    }
}

// Intermediate items retain source coordinates until pagination assigns a page and baseline.
struct LineDeco {
    x: f32,
    y_from_baseline: f32,
    width: f32,
    height: f32,
    kind: FillKind,
}

struct RawLine {
    clusters: Vec<TextCluster>,
    line_height_px: f32,
    baseline_in_line: f32,
    x_offset_px: f32,
    space_before: f32,
    space_after: f32,
    page_break_before: bool,
    block_index: u32,
    byte_start: u32,
    inline_offset: u32,
    byte_end: u32,
    is_heading: bool,
    is_blockquote: bool,
    is_code: bool,
    table_divider_after: bool,
    decorations: Vec<LineDeco>,
    images: Vec<PositionedImage>,
    runs: Vec<PositionedGlyphRun>,
}

enum FlowItem {
    Line(RawLine),
    Image {
        block_index: u32,
        x: f32,
        width: f32,
        height: f32,
        space_before: f32,
        space_after: f32,
        page_break_before: bool,
        keep_with_next_h: f32,
        data: ImageBlockData,
    },
    Rule {
        height_px: f32,
        thickness_px: f32,
        width_px: f32,
        space_before: f32,
        space_after: f32,
        page_break_before: bool,
    },
}
