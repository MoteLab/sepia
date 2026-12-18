use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Instant;

use sepia_core::ThemePalette;
use sepia_layout::{ChapterLayout, PageLayout, PositionedGlyphRun};
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::zeno::{Format, Vector};
use swash::{CacheKey, FontRef};

pub const DEFAULT_GLYPH_CACHE_BYTES: usize = 8 * 1024 * 1024;
pub const DEFAULT_PAGE_CACHE_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct GlyphCacheKey {
    font_blob_id: u64,
    font_index: u32,
    glyph_id: u16,
    /// Exact physical size used by Swash.
    size_bits: u32,
    embolden: bool,
    /// Horizontal subpixel phase bin (0..4).
    subpixel_x: u8,
    /// Hash of normalized variable font coordinates.
    coords_hash: u64,
}

#[derive(Default)]
struct CachedGlyph {
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    is_color: bool,
    data: Vec<u8>,
    last_used: u64,
}

impl CachedGlyph {
    fn rasterize(
        scale_cx: &mut ScaleContext,
        font: FontRef<'_>,
        run: &PositionedGlyphRun,
        key: GlyphCacheKey,
    ) -> Self {
        let mut scaler = scale_cx
            .builder(font)
            .size(run.font_size_px)
            .hint(true)
            .normalized_coords(&run.normalized_coords)
            .build();
        let mut render = Render::new(&[
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Outline,
        ]);
        render
            .format(Format::Alpha)
            .offset(Vector::new(key.subpixel_x as f32 * 0.25, 0.0));
        if run.embolden {
            // Swash widens both edges. Keep interior gaps open in dense CJK headings.
            render.embolden(run.font_size_px / 56.0);
        }
        let Some(img) = render.render(&mut scaler, key.glyph_id) else {
            return Self::default();
        };
        Self {
            left: img.placement.left,
            top: img.placement.top,
            width: img.placement.width,
            height: img.placement.height,
            is_color: img.content == swash::scale::image::Content::Color,
            data: img.data,
            last_used: 0,
        }
    }

    fn byte_len(&self) -> usize {
        std::mem::size_of::<Self>() + self.data.capacity()
    }
}

struct GlyphCache {
    max_bytes: usize,
    cur_bytes: usize,
    tick: u64,
    hits: u64,
    misses: u64,
    entries: HashMap<GlyphCacheKey, CachedGlyph>,
}

impl GlyphCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            cur_bytes: 0,
            tick: 0,
            hits: 0,
            misses: 0,
            entries: HashMap::new(),
        }
    }

    fn get(&mut self, key: &GlyphCacheKey) -> Option<&CachedGlyph> {
        self.tick += 1;
        if let Some(entry) = self.entries.get_mut(key) {
            entry.last_used = self.tick;
            self.hits += 1;
            Some(entry)
        } else {
            self.misses += 1;
            None
        }
    }

    fn insert(&mut self, key: GlyphCacheKey, mut glyph: CachedGlyph) {
        let entry_bytes = glyph.byte_len();
        if entry_bytes > self.max_bytes {
            return;
        }
        self.tick += 1;
        glyph.last_used = self.tick;

        if let Some(old) = self.entries.insert(key, glyph) {
            self.cur_bytes = self.cur_bytes.saturating_sub(old.byte_len());
        }
        self.cur_bytes += entry_bytes;
        self.evict_if_needed();
    }

    fn evict_if_needed(&mut self) {
        while self.cur_bytes > self.max_bytes && !self.entries.is_empty() {
            let oldest_key = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| *k);
            if let Some(k) = oldest_key
                && let Some(removed) = self.entries.remove(&k)
            {
                self.cur_bytes = self.cur_bytes.saturating_sub(removed.byte_len());
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PageCacheKey {
    pub layout_generation: u64,
    pub paint_generation: u64,
    pub page_index: usize,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct RenderedPage {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
    pub render_elapsed_us: u64,
    pub from_cache: bool,
}

struct CachedPageEntry {
    page: RenderedPage,
    bytes: usize,
    last_used: u64,
}

struct PageCache {
    max_bytes: usize,
    cur_bytes: usize,
    tick: u64,
    hits: u64,
    misses: u64,
    entries: HashMap<PageCacheKey, CachedPageEntry>,
}

impl PageCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            cur_bytes: 0,
            tick: 0,
            hits: 0,
            misses: 0,
            entries: HashMap::new(),
        }
    }

    fn get(&mut self, key: &PageCacheKey) -> Option<RenderedPage> {
        self.tick += 1;
        if let Some(entry) = self.entries.get_mut(key) {
            entry.last_used = self.tick;
            self.hits += 1;
            let mut page = entry.page.clone();
            page.from_cache = true;
            page.render_elapsed_us = 0;
            Some(page)
        } else {
            self.misses += 1;
            None
        }
    }

    fn insert(&mut self, key: PageCacheKey, page: RenderedPage) {
        let bytes = page.rgba.len();
        if bytes > self.max_bytes {
            // Even on ultra-high-res viewports exceeding budget, never exceed the byte budget.
            return;
        }
        self.tick += 1;
        if let Some(old) = self.entries.insert(
            key,
            CachedPageEntry {
                page,
                bytes,
                last_used: self.tick,
            },
        ) {
            self.cur_bytes = self.cur_bytes.saturating_sub(old.bytes);
        }
        self.cur_bytes += bytes;
        self.evict_if_needed();
    }

    fn evict_if_needed(&mut self) {
        while self.cur_bytes > self.max_bytes && !self.entries.is_empty() {
            let oldest_key = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| *k);
            if let Some(k) = oldest_key
                && let Some(removed) = self.entries.remove(&k)
            {
                self.cur_bytes = self.cur_bytes.saturating_sub(removed.bytes);
            }
        }
    }

    fn clear_stale(&mut self, layout_generation: u64, paint_generation: u64) {
        self.entries.retain(|k, v| {
            let keep =
                k.layout_generation == layout_generation && k.paint_generation == paint_generation;
            if !keep {
                self.cur_bytes = self.cur_bytes.saturating_sub(v.bytes);
            }
            keep
        });
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RenderCacheStats {
    pub glyph_bytes: usize,
    pub glyph_entries: usize,
    pub glyph_hits: u64,
    pub glyph_misses: u64,
    pub page_bytes: usize,
    pub page_entries: usize,
    pub page_hits: u64,
    pub page_misses: u64,
}

pub struct PageRenderer {
    scale_cx: ScaleContext,
    font_keys: HashMap<(u64, u32), CacheKey>,
    glyph_cache: GlyphCache,
    page_cache: PageCache,
    /// Reusable scratch RGBA buffer to reduce transient allocation peaks.
    scratch_rgba: Vec<u8>,
}

impl Default for PageRenderer {
    fn default() -> Self {
        Self::new(DEFAULT_GLYPH_CACHE_BYTES, DEFAULT_PAGE_CACHE_BYTES)
    }
}

impl PageRenderer {
    pub fn new(glyph_budget_bytes: usize, page_budget_bytes: usize) -> Self {
        Self {
            scale_cx: ScaleContext::new(),
            font_keys: HashMap::new(),
            glyph_cache: GlyphCache::new(glyph_budget_bytes),
            page_cache: PageCache::new(page_budget_bytes),
            scratch_rgba: Vec::new(),
        }
    }

    pub fn stats(&self) -> RenderCacheStats {
        RenderCacheStats {
            glyph_bytes: self.glyph_cache.cur_bytes,
            glyph_entries: self.glyph_cache.entries.len(),
            glyph_hits: self.glyph_cache.hits,
            glyph_misses: self.glyph_cache.misses,
            page_bytes: self.page_cache.cur_bytes,
            page_entries: self.page_cache.entries.len(),
            page_hits: self.page_cache.hits,
            page_misses: self.page_cache.misses,
        }
    }

    /// Drops cached pages from superseded generations while preserving the glyph cache.
    pub fn retain_generation(&mut self, layout_generation: u64, paint_generation: u64) {
        self.page_cache
            .clear_stale(layout_generation, paint_generation);
    }

    pub fn render_page(
        &mut self,
        chapter: &ChapterLayout,
        page_index: usize,
        palette: ThemePalette,
        layout_generation: u64,
        paint_generation: u64,
    ) -> RenderedPage {
        let width = chapter.viewport_width_px.max(1);
        let height = chapter.viewport_height_px.max(1);
        let key = PageCacheKey {
            layout_generation,
            paint_generation,
            page_index,
            width,
            height,
        };

        if let Some(hit) = self.page_cache.get(&key) {
            return hit;
        }

        let started = Instant::now();
        let byte_len = (width as usize) * (height as usize) * 4;
        self.scratch_rgba.resize(byte_len, 0);
        for px in self.scratch_rgba.as_chunks_mut::<4>().0 {
            *px = palette.bg;
        }

        if let Some(page) = chapter.pages.get(page_index) {
            self.rasterize_page_into_scratch(page, chapter.margin_x_px, width, height, palette);
        }

        let rgba: Arc<[u8]> = Arc::from(self.scratch_rgba.as_slice());
        let rendered = RenderedPage {
            width,
            height,
            rgba,
            render_elapsed_us: started.elapsed().as_micros() as u64,
            from_cache: false,
        };
        self.page_cache.insert(key, rendered.clone());
        rendered
    }

    fn rasterize_page_into_scratch(
        &mut self,
        page: &PageLayout,
        margin_x_px: f32,
        width: u32,
        height: u32,
        palette: ThemePalette,
    ) {
        let fg = palette.fg;

        for line in &page.lines {
            let baseline_y = line.baseline_px.round() as i32;

            for run in &line.runs {
                let font_bytes: &[u8] = run.font_data.data.as_ref();
                let Some(mut font_ref) =
                    FontRef::from_index(font_bytes, run.font_data.index as usize)
                else {
                    continue;
                };
                let font_blob_id = run.font_data.data.id();
                // Stable CacheKey per (font_blob_id, font_index) so swash::ScaleContext reuses font tables.
                font_ref.key = *self
                    .font_keys
                    .entry((font_blob_id, run.font_data.index))
                    .or_default();
                let coords_hash = hash_coords(&run.normalized_coords);

                for glyph in &run.glyphs {
                    let abs_x = margin_x_px + glyph.x;
                    let origin_x = abs_x.floor() as i32;
                    let frac_x = (abs_x - origin_x as f32).clamp(0.0, 0.999);
                    let subpixel_bin = (frac_x * 4.0) as u8;
                    let origin_y = baseline_y + glyph.y_offset.round() as i32;

                    let gkey = GlyphCacheKey {
                        font_blob_id,
                        font_index: run.font_data.index,
                        glyph_id: glyph.id,
                        size_bits: run.font_size_px.to_bits(),
                        embolden: run.embolden,
                        subpixel_x: subpixel_bin,
                        coords_hash,
                    };

                    // Draw misses directly so even glyphs larger than the cache remain visible.
                    let mut rasterized = None;
                    let cg = match self.glyph_cache.get(&gkey) {
                        Some(cached) => cached,
                        None => rasterized.insert(CachedGlyph::rasterize(
                            &mut self.scale_cx,
                            font_ref,
                            run,
                            gkey,
                        )),
                    };
                    if cg.width > 0 && cg.height > 0 {
                        let dst_x0 = origin_x + cg.left;
                        let dst_y0 = origin_y - cg.top;
                        if cg.is_color {
                            blit_color_glyph(
                                &mut self.scratch_rgba,
                                width,
                                height,
                                dst_x0,
                                dst_y0,
                                cg.width,
                                cg.height,
                                &cg.data,
                            );
                        } else {
                            blit_alpha_glyph(
                                &mut self.scratch_rgba,
                                width,
                                height,
                                dst_x0,
                                dst_y0,
                                cg.width,
                                cg.height,
                                &cg.data,
                                fg,
                            );
                        }
                    }
                    if let Some(glyph) = rasterized {
                        self.glyph_cache.insert(gkey, glyph);
                    }
                }
            }
        }
    }
}

fn hash_coords(coords: &[i16]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    coords.hash(&mut hasher);
    hasher.finish()
}

#[allow(clippy::too_many_arguments)]
fn blit_alpha_glyph(
    buf: &mut [u8],
    buf_w: u32,
    buf_h: u32,
    dst_x0: i32,
    dst_y0: i32,
    gw: u32,
    gh: u32,
    alpha_mask: &[u8],
    fg: [u8; 4],
) {
    let bw = buf_w as i32;
    let bh = buf_h as i32;
    let x_start = (-dst_x0).max(0) as u32;
    let y_start = (-dst_y0).max(0) as u32;
    let x_end = (bw - dst_x0).min(gw as i32).max(0) as u32;
    let y_end = (bh - dst_y0).min(gh as i32).max(0) as u32;

    for gy in y_start..y_end {
        let dy = (dst_y0 + gy as i32) as usize;
        let row_src = (gy * gw) as usize;
        let row_dst = dy * buf_w as usize;
        for gx in x_start..x_end {
            let cov = alpha_mask[row_src + gx as usize];
            if cov == 0 {
                continue;
            }
            let idx = (row_dst + (dst_x0 + gx as i32) as usize) * 4;
            if cov == 255 {
                buf[idx] = fg[0];
                buf[idx + 1] = fg[1];
                buf[idx + 2] = fg[2];
                buf[idx + 3] = 255;
            } else {
                let a = cov as u16;
                let inv = 255 - a;
                buf[idx] = ((fg[0] as u16 * a + buf[idx] as u16 * inv + 127) / 255) as u8;
                buf[idx + 1] = ((fg[1] as u16 * a + buf[idx + 1] as u16 * inv + 127) / 255) as u8;
                buf[idx + 2] = ((fg[2] as u16 * a + buf[idx + 2] as u16 * inv + 127) / 255) as u8;
                buf[idx + 3] = 255;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blit_color_glyph(
    buf: &mut [u8],
    buf_w: u32,
    buf_h: u32,
    dst_x0: i32,
    dst_y0: i32,
    gw: u32,
    gh: u32,
    rgba_src: &[u8],
) {
    let bw = buf_w as i32;
    let bh = buf_h as i32;
    let x_start = (-dst_x0).max(0) as u32;
    let y_start = (-dst_y0).max(0) as u32;
    let x_end = (bw - dst_x0).min(gw as i32).max(0) as u32;
    let y_end = (bh - dst_y0).min(gh as i32).max(0) as u32;

    for gy in y_start..y_end {
        let dy = (dst_y0 + gy as i32) as usize;
        let row_src = (gy * gw) as usize;
        let row_dst = dy * buf_w as usize;
        for gx in x_start..x_end {
            let s = (row_src + gx as usize) * 4;
            let a = rgba_src[s + 3] as u16;
            if a == 0 {
                continue;
            }
            let d = (row_dst + (dst_x0 + gx as i32) as usize) * 4;
            let inv = 255 - a;
            buf[d] = ((rgba_src[s] as u16 * a + buf[d] as u16 * inv + 127) / 255) as u8;
            buf[d + 1] = ((rgba_src[s + 1] as u16 * a + buf[d + 1] as u16 * inv + 127) / 255) as u8;
            buf[d + 2] = ((rgba_src[s + 2] as u16 * a + buf[d + 2] as u16 * inv + 127) / 255) as u8;
            buf[d + 3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use sepia_core::{ChapterDoc, ThemeKind, TypographyConfig};
    use sepia_layout::{LayoutEngine, LayoutParams};

    fn sample_layout(text: &str, typography: TypographyConfig) -> ChapterLayout {
        let font_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
        let mut engine = LayoutEngine::new(Some(&font_dir));
        let doc = ChapterDoc::from_plain_text("sample", "Sample", text);
        let params = LayoutParams {
            viewport_width_px: 480,
            viewport_height_px: 240,
            scale_factor: 1.0,
            typography,
        };
        engine.layout_chapter(&doc, &params)
    }

    fn inked_pixels(page: &RenderedPage, palette: ThemePalette) -> usize {
        page.rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| **px != palette.bg)
            .count()
    }

    #[test]
    fn small_glyph_budgets_preserve_every_pixel() {
        let chapter = sample_layout("第一章\n\n秋夜读书 Sepia 秋夜", TypographyConfig::default());
        let palette = ThemeKind::Sepia.palette();
        let expected = PageRenderer::default().render_page(&chapter, 0, palette, 1, 1);
        assert!(inked_pixels(&expected, palette) > 0);
        for budget in [0, 256, 1024] {
            let mut renderer = PageRenderer::new(budget, 0);
            let actual = renderer.render_page(&chapter, 0, palette, 1, 1);
            assert!(actual.rgba == expected.rgba, "glyph budget {budget}");
            assert!(renderer.stats().glyph_bytes <= budget);
        }
    }

    #[test]
    fn close_physical_sizes_do_not_share_a_raster() {
        let mut chapter = sample_layout("字", TypographyConfig::default());
        let mut renderer = PageRenderer::default();
        let palette = ThemeKind::Sepia.palette();
        // Keep the same glyph and position while varying only the physical size.
        chapter.pages[0].lines[0].runs[0].font_size_px = 22.08;
        renderer.render_page(&chapter, 0, palette, 1, 1);
        chapter.pages[0].lines[0].runs[0].font_size_px = 22.0;
        let warm = renderer.render_page(&chapter, 0, palette, 2, 2);
        let cold = PageRenderer::default().render_page(&chapter, 0, palette, 2, 2);
        assert_eq!(renderer.stats().glyph_misses, 2);
        assert!(warm.rgba == cold.rgba);
    }

    #[test]
    fn synthetic_bold_thickens_strokes_without_reusing_regular_glyphs() {
        let heading = sample_layout("第一章", TypographyConfig::default());
        let mut regular = heading.clone();
        for run in &mut regular.pages[0].lines[0].runs {
            run.embolden = false;
        }
        let mut renderer = PageRenderer::default();
        let palette = ThemeKind::Sepia.palette();
        let plain = renderer.render_page(&regular, 0, palette, 1, 1);
        let bold = renderer.render_page(&heading, 0, palette, 2, 2);
        let ink = |page: &RenderedPage| -> u64 {
            page.rgba
                .as_chunks::<4>()
                .0
                .iter()
                .map(|px| u64::from(palette.bg[0] - px[0]))
                .sum()
        };
        assert!(ink(&bold) > ink(&plain));
        let cold = PageRenderer::default().render_page(&heading, 0, palette, 2, 2);
        assert!(bold.rgba == cold.rgba);
    }

    #[test]
    fn rare_cjk_glyphs_render_via_a_bundled_fallback() {
        // Literata lacks both characters. Put WenKai second to exercise fallback on any host.
        let mut fonts = TypographyConfig::default();
        std::mem::swap(&mut fonts.cjk_font, &mut fonts.latin_font);
        let mut fallback = sample_layout("龘𠂔", fonts);
        let glyphs = fallback.pages[0].lines[0]
            .runs
            .iter()
            .flat_map(|run| &run.glyphs);
        assert_eq!(glyphs.filter(|g| g.id != 0).count(), 2);
        let primary = sample_layout("龘𠂔", TypographyConfig::default());
        // The first family's metrics affect the line baseline even when all glyphs fall back.
        fallback.pages[0].lines[0].baseline_px = primary.pages[0].lines[0].baseline_px;
        let mut renderer = PageRenderer::default();
        let palette = ThemeKind::Sepia.palette();
        let expected = renderer.render_page(&primary, 0, palette, 1, 1);
        let actual = renderer.render_page(&fallback, 0, palette, 2, 2);
        assert!(inked_pixels(&actual, palette) > 0);
        assert!(actual.rgba == expected.rgba);
    }

    fn save_png(path: &std::path::Path, page: &RenderedPage) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = std::fs::File::create(path).expect("create png");
        let w = std::io::BufWriter::new(file);
        let mut encoder = png::Encoder::new(w, page.width, page.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("png header");
        writer.write_image_data(&page.rgba).expect("png data");
    }

    #[test]
    fn renders_all_dpi_scales_and_enforces_4k_byte_budget() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut layout_engine = LayoutEngine::new(Some(&root.join("assets/fonts")));
        let raw = std::fs::read_to_string(root.join("fixtures/mixed.txt")).unwrap();
        let doc = ChapterDoc::from_plain_text("mixed.txt", "Mixed", &raw);
        let mut renderer = PageRenderer::default();
        let palette = ThemeKind::Sepia.palette();

        for (idx, scale) in [1.0_f32, 1.25, 1.5, 2.0].into_iter().enumerate() {
            let w = (820.0 * scale).round() as u32;
            let h = (640.0 * scale).round() as u32;
            let params = LayoutParams {
                viewport_width_px: w,
                viewport_height_px: h,
                scale_factor: scale,
                typography: TypographyConfig::default(),
            };
            let chapter = layout_engine.layout_chapter(&doc, &params);
            let page = renderer.render_page(&chapter, 0, palette, idx as u64 + 1, idx as u64 + 1);
            assert_eq!((page.width, page.height), (w, h));
            assert_eq!(page.rgba.len(), (w * h * 4) as usize);

            let inked = inked_pixels(&page, palette);
            assert!(
                inked > 500,
                "scale {scale} rendered too few inked pixels: {inked}"
            );

            // Save snapshot PNG for visual inspection
            save_png(
                &root.join(format!(
                    "target/v0_snapshots/mixed_{}pct.png",
                    (scale * 100.0) as u32
                )),
                &page,
            );
            eprintln!(
                "[v0.0 render] scale={scale:.2} ({w}x{h}): layout={}us, render={}us, inked_px={inked}",
                chapter.layout_elapsed_us, page.render_elapsed_us
            );
        }

        // Verify 4K byte budget enforcement (3840x2160 RGBA = 31.64 MiB -> at most 1 page in 32 MiB budget)
        let params_4k = LayoutParams {
            viewport_width_px: 3840,
            viewport_height_px: 2160,
            scale_factor: 2.0,
            typography: TypographyConfig::default(),
        };
        let long_raw = std::fs::read_to_string(root.join("fixtures/long-paragraph.txt")).unwrap();
        let long_doc = ChapterDoc::from_plain_text("long.txt", "Long", &long_raw);
        let ch_4k = layout_engine.layout_chapter(&long_doc, &params_4k);
        let mut renderer_4k = PageRenderer::default();
        for p in 0..ch_4k.pages.len().min(3) {
            let _ = renderer_4k.render_page(&ch_4k, p, palette, 100, 100);
            let stats = renderer_4k.stats();
            assert!(
                stats.page_bytes <= DEFAULT_PAGE_CACHE_BYTES,
                "4K page cache exceeded 32 MiB budget: {}",
                stats.page_bytes
            );
        }
        let stats = renderer_4k.stats();
        eprintln!(
            "[v0.0 4K budget] page_entries={}, page_bytes={:.1} MiB, glyph_entries={}, glyph_bytes={:.1} KiB",
            stats.page_entries,
            stats.page_bytes as f64 / (1024.0 * 1024.0),
            stats.glyph_entries,
            stats.glyph_bytes as f64 / 1024.0,
        );
    }

    #[test]
    fn theme_change_uses_paint_generation_without_relayout() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut layout_engine = LayoutEngine::new(Some(&root.join("assets/fonts")));
        let raw = std::fs::read_to_string(root.join("fixtures/chinese.txt")).unwrap();
        let doc = ChapterDoc::from_plain_text("chinese.txt", "Chinese", &raw);
        let params = LayoutParams {
            viewport_width_px: 840,
            viewport_height_px: 660,
            scale_factor: 1.0,
            typography: TypographyConfig::default(),
        };
        let chapter = layout_engine.layout_chapter(&doc, &params);
        let mut renderer = PageRenderer::default();

        let p_sepia = renderer.render_page(&chapter, 0, ThemeKind::Sepia.palette(), 1, 1);
        let p_sepia_cached = renderer.render_page(&chapter, 0, ThemeKind::Sepia.palette(), 1, 1);
        assert!(p_sepia_cached.from_cache);

        let p_night = renderer.render_page(&chapter, 0, ThemeKind::Night.palette(), 1, 2);
        assert!(!p_night.from_cache);
        assert_ne!(p_sepia.rgba[0..4], p_night.rgba[0..4]);

        save_png(
            &root.join("target/v0_snapshots/chinese_sepia.png"),
            &p_sepia,
        );
        save_png(
            &root.join("target/v0_snapshots/chinese_night.png"),
            &p_night,
        );
    }
}
