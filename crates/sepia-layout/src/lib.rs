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

pub use fonts::{LoadedFontInfo, available_font_families, discover_font_dir};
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
    pending_fonts: Vec<std::path::PathBuf>,
    system_han: Option<String>,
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
        self.try_populate_block_clusters(
            doc,
            chapter,
            column_params,
            block_index,
            image_sizer,
            &|| false,
        )
        .expect("unconditional cluster computation");
    }

    /// Stop between fragments on superseding navigation, leaving the cached layout intact.
    pub fn try_populate_block_clusters<F>(
        &mut self,
        doc: &ChapterDoc,
        chapter: &mut ChapterLayout,
        column_params: &LayoutParams,
        block_index: u32,
        image_sizer: &mut F,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<()>
    where
        F: FnMut(&ImageBlockData) -> Option<(u32, u32)>,
    {
        let mut lines = chapter
            .pages
            .iter()
            .flat_map(|page| &page.lines)
            .filter(|line| line.block_index == block_index);
        let Some(first) = lines.next() else {
            return Some(());
        };
        if !first.clusters.is_empty() && !lines.clone().any(|line| line.clusters.is_empty()) {
            return Some(());
        }
        // Keep the old hit boxes untouched if another navigation supersedes
        // the search. Existing Parley lines already describe the exact wraps.
        let mut computed = Vec::new();
        let mut retained = true;
        for line in std::iter::once(first).chain(lines.clone()) {
            let model::LineGlyphs::Deferred(source) = &line.glyphs else {
                retained = false;
                break;
            };
            if cancelled() {
                return None;
            }
            computed.push((
                line.byte_start,
                line.byte_end,
                line.inline_offset,
                source.clusters(line.byte_start),
            ));
        }
        if !retained {
            computed.clear();
            // Bound the semantic block by the source bytes represented in this layout.
            // The last line's exclusive end may be the start of the next virtual chunk.
            let last = lines.next_back().unwrap_or(first);
            let after_fragment = |offset| {
                doc.blocks.partition_point(|b| {
                    (b.block_index, b.base_byte_offset) <= (block_index, offset)
                })
            };
            let start = after_fragment(first.byte_start).saturating_sub(1);
            let end = after_fragment(last.byte_end.saturating_sub(1).max(first.byte_start));
            if start >= end || doc.blocks[start].block_index != block_index {
                return Some(());
            }
            self.shape_blocks(
                doc,
                start..end,
                column_params,
                image_sizer,
                &mut [],
                cancelled,
                true,
                &mut |item| {
                    if let FlowItem::Line(line) = item {
                        computed.push((
                            line.byte_start,
                            line.byte_end,
                            line.inline_offset,
                            line.clusters,
                        ));
                    }
                },
            )?;
        }
        if cancelled() {
            return None;
        }
        // Pagination and spread pairing preserve line order. Move the clusters
        // in one pass instead of searching all reshaped lines for every line.
        let lines = chapter
            .pages
            .iter_mut()
            .flat_map(|page| &mut page.lines)
            .filter(|line| line.block_index == block_index);
        for (line, (start, end, inline, clusters)) in lines.zip(computed) {
            if line.clusters.is_empty()
                && (line.byte_start, line.byte_end, line.inline_offset) == (start, end, inline)
            {
                line.clusters = clusters;
            }
        }
        Some(())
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
        let mut paginator = pagination::Paginator::new(params);
        self.shape_blocks(
            doc,
            block_range,
            params,
            image_sizer,
            cached,
            cancelled,
            false,
            &mut |item| paginator.push(item),
        )?;
        let pages = paginator.finish();
        let total_lines = pages.iter().map(|page| page.lines.len()).sum();

        Some(ChapterLayout {
            spine_href: doc.spine_href.clone(),
            viewport_width_px: params.viewport_width_px,
            viewport_height_px: params.viewport_height_px,
            scale_factor: params.scale_factor.max(0.5),
            margin_x_px: params.margin_x_px(),
            margin_y_px: params.margin_y_px(),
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
    glyphs: model::LineGlyphs,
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
