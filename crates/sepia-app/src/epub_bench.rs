//! First-chapter pipeline shared by `sepia --bench` and the Release sample runner.
use std::time::Instant;

use sepia_core::{BookError, BookId, BookSource, ThemeKind, TypographyConfig};
use sepia_epub::EpubBook;
use sepia_layout::{LayoutEngine, LayoutParams};
use sepia_render::PageRenderer;

pub const WIDTH: u32 = 1200;
pub const HEIGHT: u32 = 900;
pub const SCALE: f32 = 1.5;

pub struct FirstPage {
    pub parse_us: u64,
    pub layout_us: u64,
    pub render_us: u64,
    pub chunks: usize,
    pub pages: usize,
}

pub fn first_page(
    book: &EpubBook,
    layout_engine: &mut LayoutEngine,
    renderer: &mut PageRenderer,
) -> Result<FirstPage, BookError> {
    let t_ch = Instant::now();
    let doc = book.load_chapter(0)?;
    let parse_us = t_ch.elapsed().as_micros() as u64;
    let params = LayoutParams {
        viewport_width_px: WIDTH,
        viewport_height_px: HEIGHT,
        scale_factor: SCALE,
        typography: TypographyConfig::default(),
    };
    let decoder = renderer.set_book(BookId(1), book);
    let mut sizer = |img: &sepia_core::ImageBlockData| {
        if img.is_svg
            && let Some(inline) = img.inline_svg.as_deref()
        {
            return decoder.probe_dimensions(inline.as_bytes(), true).ok();
        }
        book.load_resource(&img.resource_key)
            .ok()
            .and_then(|r| decoder.probe_dimensions(&r.bytes, img.is_svg).ok())
    };
    let ch = layout_engine.layout_chunk_with_images(&doc, 0, &params, &mut sizer);
    let mut loader = |key: &str| book.load_resource(key).ok().map(|r| r.bytes);
    let page = renderer.render_page_with_resources(
        &ch,
        0,
        ThemeKind::Sepia.palette(),
        1,
        1,
        Some(&mut loader),
    );
    Ok(FirstPage {
        parse_us,
        layout_us: ch.layout_elapsed_us,
        render_us: page.render_elapsed_us,
        chunks: doc.virtual_chunks.len(),
        pages: ch.page_count(),
    })
}
