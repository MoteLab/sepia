use std::sync::{Arc, Weak};

use parley::Layout;
use sepia_core::{ChapterDoc, ImageBlockData};

use crate::{ChapterLayout, LayoutEngine, LayoutParams, RunColorKind, chunk_range};

/// Resident byte budget for chapter layouts, reflow state, and parsed chapter docs (16 MiB).
pub const DEFAULT_LAYOUT_CACHE_BYTES: usize = 16 * 1024 * 1024;

pub(super) struct Shaped {
    pub leading: f32,
    pub approx_bytes: usize,
    pub layout: Layout<RunColorKind>,
}

pub(super) type Slot = Option<Box<Shaped>>;

/// The reader retains shaped paragraphs for just the active virtual chunk.
/// A Weak distinguishes two books with identical hrefs without pinning the document.
#[derive(Default)]
pub struct ReflowCache {
    doc: Weak<ChapterDoc>,
    chunk: usize,
    previous: Option<LayoutParams>,
    blocks: Vec<Slot>,
}

impl ReflowCache {
    pub fn approx_bytes(&self) -> usize {
        let mut total =
            std::mem::size_of::<Self>() + self.blocks.capacity() * std::mem::size_of::<Slot>();
        for slot in self.blocks.iter().flatten() {
            total += slot.approx_bytes;
        }
        total
    }

    pub fn clear(&mut self) {
        self.doc = Weak::new();
        self.previous = None;
        self.blocks.clear();
        self.blocks.shrink_to_fit();
    }

    pub fn layout_chunk<F>(
        &mut self,
        engine: &mut LayoutEngine,
        doc: &Arc<ChapterDoc>,
        chunk: usize,
        params: &LayoutParams,
        image_sizer: &mut F,
    ) -> ChapterLayout
    where
        F: FnMut(&ImageBlockData) -> Option<(u32, u32)>,
    {
        self.try_layout_chunk(engine, doc, chunk, params, image_sizer, &|| false)
            .expect("unconditional layout")
    }

    /// A superseding navigation can stop work between source blocks.
    pub fn try_layout_chunk<F>(
        &mut self,
        engine: &mut LayoutEngine,
        doc: &Arc<ChapterDoc>,
        chunk: usize,
        params: &LayoutParams,
        image_sizer: &mut F,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<ChapterLayout>
    where
        F: FnMut(&ImageBlockData) -> Option<(u32, u32)>,
    {
        let range = chunk_range(doc, chunk);
        let identity = Arc::downgrade(doc);
        if !self.doc.ptr_eq(&identity)
            || self.chunk != chunk
            || self
                .previous
                .as_ref()
                .is_none_or(|old| !same_shaping(old, params))
        {
            self.doc = identity;
            self.chunk = chunk;
            self.previous = Some(params.clone());
            self.blocks.clear();
            // A chunk can contain thousands of one-character paragraphs.
            self.blocks.resize_with(range.len().min(1024), || None);
        }
        engine.layout_block_range_with_images(
            doc,
            range,
            params,
            image_sizer,
            &mut self.blocks,
            cancelled,
        )
    }
}

fn same_shaping(old: &LayoutParams, new: &LayoutParams) -> bool {
    let (a, b) = (&old.typography, &new.typography);
    old.scale_factor == new.scale_factor
        && a.font_size == b.font_size
        && a.cjk_font == b.cjk_font
        && a.latin_font == b.latin_font
        && a.mono_font == b.mono_font
        && a.first_line_indent_em == b.first_line_indent_em
}
