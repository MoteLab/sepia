pub mod images;
mod lru;

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use sepia_core::{BookId, BookSource, SubpixelMode, ThemePalette};
use sepia_layout::{
    ChapterLayout, FillKind, PageDecoration, PageLayout, PositionedGlyphRun, PositionedImage,
    RunColorKind,
};
use swash::scale::{Render, ScaleContext, Scaler, Source, StrikeWith};
use swash::zeno::{Format, Vector};
use swash::{CacheKey, FontRef};

pub use images::{
    DEFAULT_IMAGE_CACHE_BYTES, DecodedImage, ImageDecoder, ImageError, ResourceLoader,
    decode_raster_downscaled, decode_svg_clamped, peak_concurrent_large_decodes,
    probe_image_dimensions,
};
use images::{ImageCache, ImageCacheKey};
use lru::ByteLru;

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
    subpixel_mode: SubpixelMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum GlyphContent {
    #[default]
    Alpha,
    Subpixel,
    Color,
}

#[derive(Default)]
struct CachedGlyph {
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    content: GlyphContent,
    data: Vec<u8>,
}

impl CachedGlyph {
    fn rasterize(scaler: &mut Scaler<'_>, run: &PositionedGlyphRun, key: GlyphCacheKey) -> Self {
        let mut render = Render::new(&[
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
            Source::Outline,
        ]);
        // Zeno adds shift to path coordinates (`to + shift`):
        // - RGB panel: R is left (-1/3 -> path shift +1/3), G is center (0), B is right (+1/3 -> path shift -1/3).
        // - BGR panel: B is left (-1/3 -> channel 2 shift +1/3), R is right (+1/3 -> channel 0 shift -1/3).
        let format = match key.subpixel_mode {
            SubpixelMode::Grayscale => Format::Alpha,
            SubpixelMode::LcdRgb => Format::CustomSubpixel([1.0 / 3.0, 0.0, -1.0 / 3.0]),
            SubpixelMode::LcdBgr => Format::CustomSubpixel([-1.0 / 3.0, 0.0, 1.0 / 3.0]),
        };
        render
            .format(format)
            .offset(Vector::new(key.subpixel_x as f32 * 0.25, 0.0));
        if run.embolden {
            // Swash widens both edges. Keep interior gaps open in dense CJK headings.
            render.embolden(run.font_size_px / 56.0);
        }
        let Some(img) = render.render(scaler, key.glyph_id) else {
            return Self::default();
        };
        let (content, data) = match img.content {
            swash::scale::image::Content::Color => (GlyphContent::Color, img.data),
            swash::scale::image::Content::SubpixelMask => {
                // Pack 4-byte `[r, g, b, _]` subpixel mask into 3-byte `[r, g, b]` to save 25% glyph cache.
                let px_count = (img.placement.width as usize) * (img.placement.height as usize);
                let mut packed = Vec::with_capacity(px_count * 3);
                for px in img.data.as_chunks::<4>().0 {
                    packed.extend_from_slice(&px[..3]);
                }
                (GlyphContent::Subpixel, packed)
            }
            swash::scale::image::Content::Mask => (GlyphContent::Alpha, img.data),
        };
        Self {
            left: img.placement.left,
            top: img.placement.top,
            width: img.placement.width,
            height: img.placement.height,
            content,
            data,
        }
    }

    fn byte_len(&self) -> usize {
        std::mem::size_of::<Self>() + self.data.capacity()
    }
}

struct GlyphCache {
    lru: ByteLru<GlyphCacheKey, CachedGlyph>,
}

impl GlyphCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            lru: ByteLru::new(max_bytes),
        }
    }

    fn clear(&mut self) {
        self.lru.clear();
    }

    fn get(&mut self, key: &GlyphCacheKey) -> Option<&CachedGlyph> {
        self.lru.get(key)
    }

    fn insert(&mut self, key: GlyphCacheKey, glyph: CachedGlyph) {
        let bytes = glyph.byte_len();
        self.lru.insert(key, glyph, bytes);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PageCacheKey {
    pub layout_generation: u64,
    pub paint_generation: u64,
    pub page_index: usize,
    pub width: u32,
    pub height: u32,
    pub subpixel_mode: SubpixelMode,
}

#[derive(Debug, Clone)]
pub struct RenderedPage {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
    pub render_elapsed_us: u64,
    pub from_cache: bool,
    /// At least one run contains the font's missing-glyph marker.
    pub missing_glyphs: bool,
}

struct CachedPageEntry {
    page: RenderedPage,
    bytes: usize,
    last_used: u64,
    visible: bool,
    prefetch: bool,
}

struct PageCache {
    max_bytes: usize,
    cur_bytes: usize,
    tick: u64,
    hits: u64,
    misses: u64,
    evictions_prefetch: u64,
    evictions_non_visible: u64,
    evictions_visible: u64,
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
            evictions_prefetch: 0,
            evictions_non_visible: 0,
            evictions_visible: 0,
            entries: HashMap::new(),
        }
    }

    fn visible_bytes(&self) -> usize {
        self.entries
            .values()
            .filter(|e| e.visible && !e.prefetch)
            .map(|e| e.bytes)
            .sum()
    }

    fn can_fit_prefetch(&self, bytes: usize) -> bool {
        bytes <= self.max_bytes && self.visible_bytes().saturating_add(bytes) <= self.max_bytes
    }

    fn contains(&self, key: &PageCacheKey) -> bool {
        self.entries.contains_key(key)
    }

    fn get(&mut self, key: &PageCacheKey, promote_visible: bool) -> Option<RenderedPage> {
        self.tick += 1;
        if !self.entries.contains_key(key) {
            self.misses += 1;
            return None;
        }
        if promote_visible {
            for (k, entry) in &mut self.entries {
                if k != key {
                    entry.visible = false;
                }
            }
        }
        let entry = self.entries.get_mut(key).unwrap();
        entry.last_used = self.tick;
        if promote_visible {
            entry.visible = true;
            entry.prefetch = false;
        }
        self.hits += 1;
        let mut page = entry.page.clone();
        page.from_cache = true;
        page.render_elapsed_us = 0;
        Some(page)
    }

    fn insert(&mut self, key: PageCacheKey, page: RenderedPage, prefetch: bool) {
        let bytes = page.rgba.len();
        if bytes > self.max_bytes {
            return;
        }
        if prefetch && !self.can_fit_prefetch(bytes) {
            return;
        }
        self.tick += 1;
        if !prefetch {
            for entry in self.entries.values_mut() {
                entry.visible = false;
            }
        }
        // A large foreground page may only fit once the old visible page is unpinned.
        self.make_room(bytes, prefetch);
        if let Some(old) = self.entries.insert(
            key,
            CachedPageEntry {
                page,
                bytes,
                last_used: self.tick,
                visible: !prefetch,
                prefetch,
            },
        ) {
            self.cur_bytes = self.cur_bytes.saturating_sub(old.bytes);
        }
        self.cur_bytes += bytes;
    }

    fn evict_prefetch_and_non_visible(&mut self) {
        self.entries.retain(|_, entry| {
            let keep = entry.visible && !entry.prefetch;
            if !keep {
                self.cur_bytes = self.cur_bytes.saturating_sub(entry.bytes);
                if entry.prefetch {
                    self.evictions_prefetch += 1;
                } else {
                    self.evictions_non_visible += 1;
                }
            }
            keep
        });
    }

    /// Make space without disturbing the currently displayed page. Foreground
    /// renders discard speculative pages first. During prefetch, use LRU so
    /// the second column of the next spread cannot displace the first one.
    fn make_room(&mut self, bytes: usize, prefetch: bool) -> Option<Arc<[u8]>> {
        let target = self.max_bytes.checked_sub(bytes)?;
        let mut reusable = None;
        while self.cur_bytes > target {
            let victim = self
                .entries
                .iter()
                .filter(|(_, entry)| !entry.visible)
                .min_by_key(|(_, entry)| (!prefetch && !entry.prefetch, entry.last_used));
            let Some((&key, _)) = victim else {
                break;
            };
            let removed = self.entries.remove(&key).unwrap();
            self.cur_bytes -= removed.bytes;
            if removed.prefetch {
                self.evictions_prefetch += 1;
            } else {
                self.evictions_non_visible += 1;
            }
            if reusable.is_none()
                && removed.bytes == bytes
                && Arc::strong_count(&removed.page.rgba) == 1
            {
                reusable = Some(removed.page.rgba);
            }
        }
        reusable
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.cur_bytes = 0;
    }

    fn clear_stale(
        &mut self,
        layout_generations: &[u64],
        paint_generation: u64,
    ) -> Option<Arc<[u8]>> {
        let mut reusable = None;
        self.entries.retain(|k, v| {
            let keep = k.paint_generation == paint_generation
                && layout_generations.contains(&k.layout_generation);
            if !keep {
                self.cur_bytes = self.cur_bytes.saturating_sub(v.bytes);
                if reusable.is_none() && Arc::strong_count(&v.page.rgba) == 1 {
                    reusable = Some(Arc::clone(&v.page.rgba));
                }
            }
            keep
        });
        // Dropping the map entry drops its strong count; confirm uniqueness for the caller.
        reusable.filter(|buf| Arc::strong_count(buf) == 1)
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
    pub page_visible_entries: usize,
    pub page_prefetch_entries: usize,
    pub page_hits: u64,
    pub page_misses: u64,
    pub page_evictions_prefetch: u64,
    pub page_evictions_non_visible: u64,
    pub page_evictions_visible: u64,
    pub image_bytes: usize,
    pub image_entries: usize,
    pub image_hits: u64,
    pub image_misses: u64,
}

pub struct PageRenderer {
    scale_cx: ScaleContext,
    font_keys: HashMap<(u64, u32), CacheKey>,
    glyph_cache: GlyphCache,
    page_cache: PageCache,
    page_budget_bytes: usize,
    viewport: Option<(u32, u32)>,
    image_cache: ImageCache,
    book_id: Option<BookId>,
    image_decoder: ImageDecoder,
    subpixel_mode: SubpixelMode,
    /// Transiently holds a just-evicted stale page buffer between `retain_generation`
    /// and the immediate next `render_with_role` call (always `None` at rest).
    pending_reuse: Option<Arc<[u8]>>,
}

impl Default for PageRenderer {
    fn default() -> Self {
        Self::new(DEFAULT_GLYPH_CACHE_BYTES, DEFAULT_PAGE_CACHE_BYTES)
    }
}

impl PageRenderer {
    pub fn new(glyph_budget_bytes: usize, page_budget_bytes: usize) -> Self {
        Self::with_budgets(
            glyph_budget_bytes,
            page_budget_bytes,
            DEFAULT_IMAGE_CACHE_BYTES,
        )
    }

    pub fn with_budgets(
        glyph_budget_bytes: usize,
        page_budget_bytes: usize,
        image_budget_bytes: usize,
    ) -> Self {
        Self {
            scale_cx: ScaleContext::new(),
            font_keys: HashMap::new(),
            glyph_cache: GlyphCache::new(glyph_budget_bytes),
            page_cache: PageCache::new(page_budget_bytes),
            page_budget_bytes,
            viewport: None,
            image_cache: ImageCache::new(image_budget_bytes),
            book_id: None,
            image_decoder: ImageDecoder::default(),
            subpixel_mode: SubpixelMode::Grayscale,
            pending_reuse: None,
        }
    }

    /// Limit page bitmaps to the current and adjacent screens, subject to the
    /// configured byte budget. Pass the full physical viewport even for spreads.
    pub fn set_viewport(&mut self, width: u32, height: u32) {
        if self.viewport == Some((width, height)) {
            return;
        }
        self.viewport = Some((width, height));
        let screen_bytes = (width as usize)
            .saturating_mul(height as usize)
            .saturating_mul(4);
        self.page_cache.max_bytes = self.page_budget_bytes.min(screen_bytes.saturating_mul(2));
        self.page_cache.clear();
        self.pending_reuse = None;
    }

    pub fn subpixel_mode(&self) -> SubpixelMode {
        self.subpixel_mode
    }

    /// Selects text anti-aliasing mode (default `Grayscale`).
    /// Experimental LCD RGB/BGR modes should only be enabled for 1:1 physical pixel output.
    pub fn set_subpixel_mode(&mut self, mode: SubpixelMode) {
        self.subpixel_mode = mode;
    }

    pub fn stats(&self) -> RenderCacheStats {
        let page_visible_entries = self
            .page_cache
            .entries
            .values()
            .filter(|e| e.visible && !e.prefetch)
            .count();
        let page_prefetch_entries = self
            .page_cache
            .entries
            .values()
            .filter(|e| e.prefetch)
            .count();
        RenderCacheStats {
            glyph_bytes: self.glyph_cache.lru.cur_bytes(),
            glyph_entries: self.glyph_cache.lru.len(),
            glyph_hits: self.glyph_cache.lru.hits(),
            glyph_misses: self.glyph_cache.lru.misses(),
            page_bytes: self.page_cache.cur_bytes,
            page_entries: self.page_cache.entries.len(),
            page_visible_entries,
            page_prefetch_entries,
            page_hits: self.page_cache.hits,
            page_misses: self.page_cache.misses,
            page_evictions_prefetch: self.page_cache.evictions_prefetch,
            page_evictions_non_visible: self.page_cache.evictions_non_visible,
            page_evictions_visible: self.page_cache.evictions_visible,
            image_bytes: self.image_cache.cur_bytes(),
            image_entries: self.image_cache.len(),
            image_hits: self.image_cache.hits(),
            image_misses: self.image_cache.misses(),
        }
    }

    /// Evict prefetched and non-visible pages first under memory pressure,
    /// drop any transient reuse buffer, and halve decoded image residency if needed.
    pub fn evict_for_pressure(&mut self) {
        self.pending_reuse = None;
        self.page_cache.evict_prefetch_and_non_visible();
        let half_images = self.image_cache.max_bytes() / 2;
        if self.image_cache.cur_bytes() > half_images {
            self.image_cache.evict_to_bytes(half_images);
        }
    }

    /// Drop page, image, and glyph caches when leaving the reader for the shelf.
    pub fn release_for_shelf(&mut self) {
        self.pending_reuse = None;
        self.page_cache.clear();
        self.image_cache.clear();
        self.glyph_cache.clear();
        self.font_keys.clear();
    }

    /// Scope resource paths and decoded pages to this book and its image budget.
    /// The layout probe and renderer must use the same decoder.
    pub fn set_book(&mut self, book_id: BookId, book: &dyn BookSource) -> ImageDecoder {
        let decoder = ImageDecoder::for_book(book);
        if self.book_id != Some(book_id) || self.image_decoder != decoder {
            self.book_id = Some(book_id);
            self.image_decoder = decoder;
            self.pending_reuse = None;
            self.image_cache.clear();
            self.page_cache.clear();
        }
        decoder
    }

    /// Drops cached pages from superseded generations while preserving glyph and image caches.
    pub fn retain_generation(&mut self, layout_generation: u64, paint_generation: u64) {
        self.retain_generations(&[layout_generation], paint_generation);
    }

    /// Drops cached pages outside the active layout generations while preserving glyph and image caches.
    pub fn retain_generations(&mut self, layout_generations: &[u64], paint_generation: u64) {
        self.pending_reuse = self
            .page_cache
            .clear_stale(layout_generations, paint_generation);
    }

    pub fn render_page(
        &mut self,
        chapter: &ChapterLayout,
        page_index: usize,
        palette: ThemePalette,
        layout_generation: u64,
        paint_generation: u64,
    ) -> RenderedPage {
        self.render_page_with_resources(
            chapter,
            page_index,
            palette,
            layout_generation,
            paint_generation,
            None,
        )
    }

    pub fn render_page_with_resources(
        &mut self,
        chapter: &ChapterLayout,
        page_index: usize,
        palette: ThemePalette,
        layout_generation: u64,
        paint_generation: u64,
        resource_loader: Option<ResourceLoader<'_>>,
    ) -> RenderedPage {
        self.try_render_page(
            chapter,
            page_index,
            palette,
            (layout_generation, paint_generation),
            resource_loader,
            &|| false,
        )
        .expect("unconditional render")
    }

    /// Never publish a partly rendered page to the cache. Check the request
    /// between images and lines so prefetch yields to foreground navigation.
    pub fn try_render_page(
        &mut self,
        chapter: &ChapterLayout,
        page_index: usize,
        palette: ThemePalette,
        generations: (u64, u64),
        resource_loader: Option<ResourceLoader<'_>>,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<RenderedPage> {
        self.render_with_role(
            chapter,
            page_index,
            palette,
            generations,
            resource_loader,
            cancelled,
            false,
        )
    }

    /// Speculatively rasterize a neighbor page without ever evicting the visible page.
    /// Returns `None` immediately when the page budget cannot hold both pages (e.g. 4K).
    pub fn try_prefetch_page(
        &mut self,
        chapter: &ChapterLayout,
        page_index: usize,
        palette: ThemePalette,
        generations: (u64, u64),
        resource_loader: Option<ResourceLoader<'_>>,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<RenderedPage> {
        self.render_with_role(
            chapter,
            page_index,
            palette,
            generations,
            resource_loader,
            cancelled,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_with_role(
        &mut self,
        chapter: &ChapterLayout,
        page_index: usize,
        palette: ThemePalette,
        generations: (u64, u64),
        mut resource_loader: Option<ResourceLoader<'_>>,
        cancelled: &dyn Fn() -> bool,
        prefetch: bool,
    ) -> Option<RenderedPage> {
        // A hit or a cancelled request must also release a stale generation's buffer.
        let pending = self.pending_reuse.take();
        if cancelled() {
            return None;
        }
        let (layout_generation, paint_generation) = generations;
        let width = chapter.viewport_width_px.max(1);
        let height = chapter.viewport_height_px.max(1);
        let key = PageCacheKey {
            layout_generation,
            paint_generation,
            page_index,
            width,
            height,
            subpixel_mode: self.subpixel_mode,
        };

        if prefetch {
            if self.page_cache.contains(&key) {
                return self.page_cache.get(&key, false);
            }
            let byte_len = (width as usize)
                .saturating_mul(height as usize)
                .saturating_mul(4);
            if !self.page_cache.can_fit_prefetch(byte_len) {
                return None;
            }
        } else if let Some(hit) = self.page_cache.get(&key, true) {
            return Some(hit);
        }

        let started = Instant::now();
        let byte_len = (width as usize) * (height as usize) * 4;
        let reused = pending
            .filter(|b| b.len() == byte_len)
            .or_else(|| self.page_cache.make_room(byte_len, prefetch));
        // The UI can still hold the previous page while its successor is prefetched.
        let mut rgba = if let Some(mut buf_arc) = reused
            && let Some(buf) = Arc::get_mut(&mut buf_arc)
        {
            fill_bg(buf, palette.bg);
            buf_arc
        } else {
            alloc_bg_arc(byte_len, palette.bg)
        };

        let missing_glyphs = if let Some(page) = chapter.pages.get(page_index) {
            let buf = Arc::get_mut(&mut rgba).expect("unique page buffer");
            self.rasterize_page_into(buf, page, chapter, palette, &mut resource_loader, cancelled)?
        } else {
            false
        };

        if cancelled() {
            return None;
        }
        let rendered = RenderedPage {
            width,
            height,
            rgba,
            render_elapsed_us: started.elapsed().as_micros() as u64,
            from_cache: false,
            missing_glyphs,
        };
        self.page_cache.insert(key, rendered.clone(), prefetch);
        Some(rendered)
    }

    fn rasterize_page_into(
        &mut self,
        buf: &mut [u8],
        page: &PageLayout,
        chapter: &ChapterLayout,
        palette: ThemePalette,
        resource_loader: &mut Option<ResourceLoader<'_>>,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<bool> {
        let (width, height) = (
            chapter.viewport_width_px.max(1),
            chapter.viewport_height_px.max(1),
        );
        // 1. Background decorations (code backdrop, blockquote bar, rules).
        for deco in &page.decorations {
            if matches!(
                deco.kind,
                FillKind::CodeBg | FillKind::QuoteBar | FillKind::Rule | FillKind::ImagePlaceholder
            ) {
                let color = decoration_color(deco.kind, palette);
                fill_rect_alpha(buf, width, height, deco, color);
            }
        }

        // 2. Positioned images (raster & SVG, scaled & cached in 24 MiB LRU).
        for img in &page.images {
            if cancelled() {
                return None;
            }
            self.draw_positioned_image(buf, img, width, height, palette, resource_loader);
        }

        // 3. Text glyph runs.
        let mut missing_glyphs = false;
        for line in &page.lines {
            if cancelled() {
                return None;
            }
            let runs = line.positioned_runs();
            missing_glyphs |= runs
                .iter()
                .any(|run| run.glyphs.iter().any(|glyph| glyph.id == 0));
            self.draw_runs(
                buf,
                &runs,
                chapter.margin_x_px + line.x_offset_px,
                line.baseline_px,
                width,
                height,
                palette,
            );
        }

        // 4. Foreground text decorations (underlines, link underlines, strikethroughs).
        for deco in &page.decorations {
            if matches!(
                deco.kind,
                FillKind::Underline | FillKind::LinkUnderline | FillKind::Strikethrough
            ) {
                let color = decoration_color(deco.kind, palette);
                fill_rect_alpha(buf, width, height, deco, color);
            }
        }
        Some(missing_glyphs)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_runs(
        &mut self,
        buf: &mut [u8],
        runs: &[PositionedGlyphRun],
        line_left: f32,
        baseline: f32,
        width: u32,
        height: u32,
        palette: ThemePalette,
    ) {
        let baseline_y = baseline.round() as i32;
        for run in runs {
            let fg = match run.color_kind {
                RunColorKind::Normal => palette.fg,
                RunColorKind::Muted => palette.muted,
                RunColorKind::Accent => palette.accent,
            };
            let font_bytes: &[u8] = run.font_data.data.as_ref();
            let Some(mut font_ref) = FontRef::from_index(font_bytes, run.font_data.index as usize)
            else {
                continue;
            };
            let font_blob_id = run.font_data.data.id();
            font_ref.key = *self
                .font_keys
                .entry((font_blob_id, run.font_data.index))
                .or_default();
            let coords_hash = hash_coords(&run.normalized_coords);
            let half_pixel_gray =
                self.subpixel_mode == SubpixelMode::Grayscale && run.font_size_px >= 18.0;
            let glyph_key = |glyph: &sepia_layout::PositionedGlyph| {
                let abs_x = line_left + glyph.x;
                let (origin_x, subpixel_bin) = if half_pixel_gray {
                    let half = (abs_x * 2.0).round() as i32;
                    (half.div_euclid(2), (half.rem_euclid(2) as u8) * 2)
                } else {
                    let origin_x = abs_x.floor() as i32;
                    let frac_x = (abs_x - origin_x as f32).clamp(0.0, 0.999);
                    (origin_x, (frac_x * 4.0) as u8)
                };
                let origin_y = baseline_y + glyph.y_offset.round() as i32;
                let gkey = GlyphCacheKey {
                    font_blob_id,
                    font_index: run.font_data.index,
                    glyph_id: glyph.id,
                    size_bits: run.font_size_px.to_bits(),
                    embolden: run.embolden,
                    subpixel_x: subpixel_bin,
                    coords_hash,
                    subpixel_mode: self.subpixel_mode,
                };
                (origin_x, origin_y, gkey)
            };

            for (idx, glyph) in run.glyphs.iter().enumerate() {
                let (origin_x, origin_y, gkey) = glyph_key(glyph);
                if let Some(cg) = self.glyph_cache.get(&gkey) {
                    blit_cached_glyph(buf, width, height, origin_x, origin_y, cg, fg);
                    continue;
                }

                // Lazily build one Scaler per run on the first cache miss, then finish the run.
                let mut scaler = self
                    .scale_cx
                    .builder(font_ref)
                    .size(run.font_size_px)
                    .hint(true)
                    .normalized_coords(&run.normalized_coords)
                    .build();
                let first = CachedGlyph::rasterize(&mut scaler, run, gkey);
                blit_cached_glyph(buf, width, height, origin_x, origin_y, &first, fg);
                self.glyph_cache.insert(gkey, first);

                for rest in &run.glyphs[idx + 1..] {
                    let (ox, oy, key) = glyph_key(rest);
                    if let Some(cg) = self.glyph_cache.get(&key) {
                        blit_cached_glyph(buf, width, height, ox, oy, cg, fg);
                    } else {
                        let fresh = CachedGlyph::rasterize(&mut scaler, run, key);
                        blit_cached_glyph(buf, width, height, ox, oy, &fresh, fg);
                        self.glyph_cache.insert(key, fresh);
                    }
                }
                break;
            }
        }
    }

    fn draw_positioned_image(
        &mut self,
        buf: &mut [u8],
        img: &PositionedImage,
        viewport_w: u32,
        viewport_h: u32,
        palette: ThemePalette,
        resource_loader: &mut Option<ResourceLoader<'_>>,
    ) {
        let target_w = img.width.round().max(1.0) as u32;
        let target_h = img.height.round().max(1.0) as u32;
        let cache_id = if !img.resource_key.is_empty() {
            img.resource_key.as_str()
        } else {
            img.inline_svg.as_deref().unwrap_or("")
        };
        let ckey = ImageCacheKey::new(cache_id, target_w, target_h);

        let decoded = if let Some(hit) = self.image_cache.get(&ckey) {
            Some(hit)
        } else {
            let decoder = self.image_decoder.for_page();
            let loaded = if img.is_svg {
                let mut load = |k: &str| resource_loader.as_deref_mut().and_then(|f| f(k));
                let decoded_svg = if let Some(inline) = &img.inline_svg {
                    decoder
                        .decode_svg(
                            inline.as_bytes(),
                            &img.resource_key,
                            (target_w, target_h),
                            (viewport_w, viewport_h),
                            Some(&mut load),
                        )
                        .ok()
                } else {
                    let raw = resource_loader
                        .as_deref_mut()
                        .and_then(|loader| loader(&img.resource_key));
                    raw.and_then(|bytes| {
                        let mut load = |k: &str| resource_loader.as_deref_mut().and_then(|f| f(k));
                        decoder
                            .decode_svg(
                                &bytes,
                                &img.resource_key,
                                (target_w, target_h),
                                (viewport_w, viewport_h),
                                Some(&mut load),
                            )
                            .ok()
                    })
                };
                decoded_svg.map(|d| {
                    let opaque = d.rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 255);
                    (d, opaque)
                })
            } else {
                resource_loader
                    .as_deref_mut()
                    .and_then(|loader| loader(&img.resource_key))
                    .and_then(|bytes| {
                        // Drop prefetched/non-visible pages before decoding large images
                        // to keep transient full-RGBA memory peaks bounded (§4.4 / SEPIA-32).
                        let page_cache = &mut self.page_cache;
                        decoder
                            .decode_raster_with_hook(
                                &bytes,
                                (target_w, target_h),
                                (viewport_w, viewport_h),
                                || page_cache.evict_prefetch_and_non_visible(),
                            )
                            .ok()
                    })
            };

            if let Some((ref d, opaque)) = loaded {
                self.image_cache.insert(ckey, d.clone(), opaque);
            }
            loaded
        };

        if let Some((decoded, opaque)) = decoded {
            let dst_x0 = (img.x + (img.width - decoded.width as f32) * 0.5).round() as i32;
            let dst_y0 = (img.y + (img.height - decoded.height as f32) * 0.5).round() as i32;
            if opaque {
                blit_opaque_rgba(
                    buf,
                    viewport_w,
                    viewport_h,
                    dst_x0,
                    dst_y0,
                    decoded.width,
                    decoded.height,
                    &decoded.rgba,
                );
            } else {
                blit_color_glyph(
                    buf,
                    viewport_w,
                    viewport_h,
                    dst_x0,
                    dst_y0,
                    decoded.width,
                    decoded.height,
                    &decoded.rgba,
                );
            }
        } else {
            // Subtle placeholder when an image is missing, over budget or SVG is disabled.
            let box_deco = PageDecoration {
                x: img.x,
                y: img.y,
                width: img.width,
                height: img.height,
                kind: FillKind::ImagePlaceholder,
            };
            let bg = decoration_color(FillKind::ImagePlaceholder, palette);
            fill_rect_alpha(buf, viewport_w, viewport_h, &box_deco, bg);
            self.draw_runs(
                buf,
                &img.alt_runs,
                img.x,
                img.y,
                viewport_w,
                viewport_h,
                palette,
            );
        }
    }
}

#[inline]
fn blit_cached_glyph(
    buf: &mut [u8],
    width: u32,
    height: u32,
    origin_x: i32,
    origin_y: i32,
    cg: &CachedGlyph,
    fg: [u8; 4],
) {
    if cg.width == 0 || cg.height == 0 {
        return;
    }
    let dst_x0 = origin_x + cg.left;
    let dst_y0 = origin_y - cg.top;
    match cg.content {
        GlyphContent::Color => blit_color_glyph(
            buf, width, height, dst_x0, dst_y0, cg.width, cg.height, &cg.data,
        ),
        GlyphContent::Subpixel => blit_subpixel_glyph(
            buf, width, height, dst_x0, dst_y0, cg.width, cg.height, &cg.data, fg,
        ),
        GlyphContent::Alpha => blit_alpha_glyph(
            buf, width, height, dst_x0, dst_y0, cg.width, cg.height, &cg.data, fg,
        ),
    }
}

#[inline]
fn fill_bg(buf: &mut [u8], bg: [u8; 4]) {
    for px in buf.as_chunks_mut::<4>().0 {
        *px = bg;
    }
}

fn alloc_bg_arc(byte_len: usize, bg: [u8; 4]) -> Arc<[u8]> {
    (0..byte_len).map(|i| bg[i & 3]).collect()
}

/// Bit-exact `(v + 127) / 255` for all `v` in `0..=65025` without hardware division.
#[inline(always)]
fn div255_round(v: u32) -> u8 {
    let t = v + 128;
    ((t + (t >> 8)) >> 8) as u8
}

fn decoration_color(kind: FillKind, palette: ThemePalette) -> [u8; 4] {
    match kind {
        FillKind::CodeBg => [palette.fg[0], palette.fg[1], palette.fg[2], 16],
        FillKind::ImagePlaceholder => [palette.muted[0], palette.muted[1], palette.muted[2], 32],
        FillKind::QuoteBar => [palette.accent[0], palette.accent[1], palette.accent[2], 150],
        FillKind::Rule => [palette.muted[0], palette.muted[1], palette.muted[2], 90],
        FillKind::Underline => [palette.fg[0], palette.fg[1], palette.fg[2], 190],
        FillKind::LinkUnderline => [palette.accent[0], palette.accent[1], palette.accent[2], 170],
        FillKind::Strikethrough => [palette.muted[0], palette.muted[1], palette.muted[2], 210],
    }
}

fn fill_rect_alpha(buf: &mut [u8], buf_w: u32, buf_h: u32, deco: &PageDecoration, color: [u8; 4]) {
    let a = color[3] as u32;
    if a == 0 {
        return;
    }
    let x0 = (deco.x.floor() as i32).clamp(0, buf_w as i32) as usize;
    let y0 = (deco.y.floor() as i32).clamp(0, buf_h as i32) as usize;
    let x1 = ((deco.x + deco.width).ceil() as i32).clamp(0, buf_w as i32) as usize;
    let y1 = ((deco.y + deco.height).ceil() as i32).clamp(0, buf_h as i32) as usize;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let bw = buf_w as usize;
    if a == 255 {
        let opaque = [color[0], color[1], color[2], 255];
        for y in y0..y1 {
            let row = &mut buf[(y * bw + x0) * 4..(y * bw + x1) * 4];
            for px in row.as_chunks_mut::<4>().0 {
                *px = opaque;
            }
        }
        return;
    }
    let inv = 255 - a;
    let sr = color[0] as u32 * a;
    let sg = color[1] as u32 * a;
    let sb = color[2] as u32 * a;
    for y in y0..y1 {
        let row = &mut buf[(y * bw + x0) * 4..(y * bw + x1) * 4];
        for px in row.as_chunks_mut::<4>().0 {
            px[0] = div255_round(sr + px[0] as u32 * inv);
            px[1] = div255_round(sg + px[1] as u32 * inv);
            px[2] = div255_round(sb + px[2] as u32 * inv);
            px[3] = 255;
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
    let x_start = (-dst_x0).max(0) as usize;
    let y_start = (-dst_y0).max(0) as usize;
    let x_end = (bw - dst_x0).min(gw as i32).max(0) as usize;
    let y_end = (bh - dst_y0).min(gh as i32).max(0) as usize;
    if x_start >= x_end || y_start >= y_end {
        return;
    }
    let span = x_end - x_start;
    let dst_x = (dst_x0 + x_start as i32) as usize;
    let gw_usize = gw as usize;
    let bw_usize = buf_w as usize;
    let fg_r = fg[0] as u32;
    let fg_g = fg[1] as u32;
    let fg_b = fg[2] as u32;
    let fg_opaque = [fg[0], fg[1], fg[2], 255];

    for gy in y_start..y_end {
        let dy = (dst_y0 + gy as i32) as usize;
        let src_start = gy * gw_usize + x_start;
        let dst_start = (dy * bw_usize + dst_x) * 4;
        let src_row = &alpha_mask[src_start..src_start + span];
        let dst_row = &mut buf[dst_start..dst_start + span * 4];
        for (&cov, px) in src_row.iter().zip(dst_row.as_chunks_mut::<4>().0) {
            if cov == 0 {
                continue;
            }
            if cov == 255 {
                *px = fg_opaque;
            } else {
                let a = cov as u32;
                let inv = 255 - a;
                px[0] = div255_round(fg_r * a + px[0] as u32 * inv);
                px[1] = div255_round(fg_g * a + px[1] as u32 * inv);
                px[2] = div255_round(fg_b * a + px[2] as u32 * inv);
                px[3] = 255;
            }
        }
    }
}

/// Gamma-1.8 LUTs for perceptually balanced LCD subpixel blending across light and dark themes.
struct GammaLut {
    to_linear: [u16; 256],
    from_linear: [u8; 4096],
}

static GAMMA_LUT: LazyLock<GammaLut> = LazyLock::new(|| {
    const GAMMA: f64 = 1.8;
    let mut to_linear = [0u16; 256];
    for (i, slot) in to_linear.iter_mut().enumerate() {
        let norm = i as f64 / 255.0;
        *slot = (norm.powf(GAMMA) * 4095.0).round() as u16;
    }
    let mut from_linear = [0u8; 4096];
    for (i, slot) in from_linear.iter_mut().enumerate() {
        let norm = i as f64 / 4095.0;
        *slot = (norm.powf(1.0 / GAMMA) * 255.0).round().clamp(0.0, 255.0) as u8;
    }
    GammaLut {
        to_linear,
        from_linear,
    }
});

#[allow(clippy::too_many_arguments)]
fn blit_subpixel_glyph(
    buf: &mut [u8],
    buf_w: u32,
    buf_h: u32,
    dst_x0: i32,
    dst_y0: i32,
    gw: u32,
    gh: u32,
    rgb_mask: &[u8],
    fg: [u8; 4],
) {
    let lut = &*GAMMA_LUT;
    let fg_lin = [
        u32::from(lut.to_linear[fg[0] as usize]),
        u32::from(lut.to_linear[fg[1] as usize]),
        u32::from(lut.to_linear[fg[2] as usize]),
    ];
    let bw = buf_w as i32;
    let bh = buf_h as i32;
    let x_start = (-dst_x0).max(0) as usize;
    let y_start = (-dst_y0).max(0) as usize;
    let x_end = (bw - dst_x0).min(gw as i32).max(0) as usize;
    let y_end = (bh - dst_y0).min(gh as i32).max(0) as usize;
    if x_start >= x_end || y_start >= y_end {
        return;
    }
    let span = x_end - x_start;
    let dst_x = (dst_x0 + x_start as i32) as usize;
    let gw_usize = gw as usize;
    let bw_usize = buf_w as usize;
    let fg_opaque = [fg[0], fg[1], fg[2], 255];

    for gy in y_start..y_end {
        let dy = (dst_y0 + gy as i32) as usize;
        let src_start = (gy * gw_usize + x_start) * 3;
        let dst_start = (dy * bw_usize + dst_x) * 4;
        let src_row = &rgb_mask[src_start..src_start + span * 3];
        let dst_row = &mut buf[dst_start..dst_start + span * 4];
        for (covs, px) in src_row
            .as_chunks::<3>()
            .0
            .iter()
            .zip(dst_row.as_chunks_mut::<4>().0)
        {
            let [cr, cg, cb] = *covs;
            if (cr | cg | cb) == 0 {
                continue;
            }
            if (cr & cg & cb) == 255 {
                *px = fg_opaque;
            } else {
                for (ch, cov) in [cr, cg, cb].into_iter().enumerate() {
                    if cov == 0 {
                        continue;
                    }
                    if cov == 255 {
                        px[ch] = fg[ch];
                    } else {
                        let a = u32::from(cov);
                        let inv = 255 - a;
                        let bg_lin = u32::from(lut.to_linear[px[ch] as usize]);
                        let mixed = ((fg_lin[ch] * a + bg_lin * inv + 127) / 255) as usize;
                        px[ch] = lut.from_linear[mixed.min(4095)];
                    }
                }
                px[3] = 255;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn blit_opaque_rgba(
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
    let x_start = (-dst_x0).max(0) as usize;
    let y_start = (-dst_y0).max(0) as usize;
    let x_end = (bw - dst_x0).min(gw as i32).max(0) as usize;
    let y_end = (bh - dst_y0).min(gh as i32).max(0) as usize;
    if x_start >= x_end || y_start >= y_end {
        return;
    }
    let row_bytes = (x_end - x_start) * 4;
    let dst_x = (dst_x0 + x_start as i32) as usize;
    let gw_usize = gw as usize;
    let bw_usize = buf_w as usize;

    for gy in y_start..y_end {
        let dy = (dst_y0 + gy as i32) as usize;
        let src_start = (gy * gw_usize + x_start) * 4;
        let dst_start = (dy * bw_usize + dst_x) * 4;
        buf[dst_start..dst_start + row_bytes]
            .copy_from_slice(&rgba_src[src_start..src_start + row_bytes]);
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
    let x_start = (-dst_x0).max(0) as usize;
    let y_start = (-dst_y0).max(0) as usize;
    let x_end = (bw - dst_x0).min(gw as i32).max(0) as usize;
    let y_end = (bh - dst_y0).min(gh as i32).max(0) as usize;
    if x_start >= x_end || y_start >= y_end {
        return;
    }
    let span = x_end - x_start;
    let dst_x = (dst_x0 + x_start as i32) as usize;
    let gw_usize = gw as usize;
    let bw_usize = buf_w as usize;

    for gy in y_start..y_end {
        let dy = (dst_y0 + gy as i32) as usize;
        let src_start = (gy * gw_usize + x_start) * 4;
        let dst_start = (dy * bw_usize + dst_x) * 4;
        let src_row = &rgba_src[src_start..src_start + span * 4];
        let dst_row = &mut buf[dst_start..dst_start + span * 4];
        for (src, dst) in src_row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst_row.as_chunks_mut::<4>().0)
        {
            let a = src[3] as u32;
            if a == 0 {
                continue;
            }
            if a == 255 {
                *dst = [src[0], src[1], src[2], 255];
            } else {
                let inv = 255 - a;
                dst[0] = div255_round(src[0] as u32 * a + dst[0] as u32 * inv);
                dst[1] = div255_round(src[1] as u32 * a + dst[1] as u32 * inv);
                dst[2] = div255_round(src[2] as u32 * a + dst[2] as u32 * inv);
                dst[3] = 255;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use sepia_core::{
        BlockKind, BlockStyle, ChapterDoc, ImageBlockData, MAX_IMAGE_PIXELS, TextBlock, ThemeKind,
        TypographyConfig,
    };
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

    #[test]
    fn cancelled_page_does_not_pollute_the_cache() {
        let chapter = sample_layout("秋夜读书\n\n第二行", TypographyConfig::default());
        let palette = ThemeKind::Sepia.palette();
        let mut renderer = PageRenderer::default();
        let checks = std::cell::Cell::new(0);
        let cancelled = renderer.try_render_page(&chapter, 0, palette, (1, 1), None, &|| {
            checks.set(checks.get() + 1);
            checks.get() >= 3
        });
        assert!(cancelled.is_none());
        let complete = renderer.render_page(&chapter, 0, palette, 1, 1);
        assert!(!complete.from_cache);
        assert!(inked_pixels(&complete, palette) > 0);
        assert!(renderer.render_page(&chapter, 0, palette, 1, 1).from_cache);
    }

    fn inked_pixels(page: &RenderedPage, palette: ThemePalette) -> usize {
        page.rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| **px != palette.bg)
            .count()
    }

    fn make_solid_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, w, h);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            let row: Vec<u8> = rgba.repeat(w as usize);
            let mut data = Vec::with_capacity((w * h * 4) as usize);
            for _ in 0..h {
                data.extend_from_slice(&row);
            }
            writer.write_image_data(&data).unwrap();
        }
        out
    }

    /// Minimal valid PNG header claiming `w x h` without full pixel payload (tests header-only check!).
    fn make_png_header_only(w: u32, h: u32) -> Vec<u8> {
        let mut buf = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        buf.extend_from_slice(&13u32.to_be_bytes());
        let crc_start = buf.len();
        buf.extend_from_slice(b"IHDR");
        buf.extend_from_slice(&w.to_be_bytes());
        buf.extend_from_slice(&h.to_be_bytes());
        buf.extend_from_slice(&[8, 6, 0, 0, 0]);
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in &buf[crc_start..] {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if (crc & 1) != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        buf.extend_from_slice(&(!crc).to_be_bytes());
        // Append an empty IDAT chunk so `png` finishes reading pre-IDAT headers cleanly.
        buf.extend_from_slice(&0u32.to_be_bytes());
        buf.extend_from_slice(b"IDAT");
        buf.extend_from_slice(&0x35AF_061Eu32.to_be_bytes());
        buf
    }

    #[test]
    fn svg_header_probe_handles_multibyte_characters_across_byte_4096() {
        let mut svg = String::from(r#"<svg viewBox="0 0 100 50"><text>"#);
        svg.push_str(&" ".repeat(4095 - svg.len()));
        svg.push_str("中文</text></svg>");
        assert_eq!(probe_image_dimensions(svg.as_bytes(), true), Ok((100, 50)));
    }

    #[test]
    fn rejects_over_32m_pixel_image_at_header_without_decoding() {
        // 8000 x 5000 = 40,000,000 pixels > 32,000,000 limit.
        let giant_header = make_png_header_only(8000, 5000);
        let err = probe_image_dimensions(&giant_header, false).unwrap_err();
        assert_eq!(
            err,
            ImageError::TooManyPixels {
                width: 8000,
                height: 5000,
                limit: MAX_IMAGE_PIXELS
            }
        );
        let decode_err = decode_raster_downscaled(&giant_header, 400, 300, 800, 600).unwrap_err();
        assert!(matches!(decode_err, ImageError::TooManyPixels { .. }));
    }

    #[test]
    fn downscales_raster_and_serializes_concurrent_large_decodes() {
        // 1200 x 900 = 1.08M pixels (> LARGE_IMAGE_THRESHOLD_PIXELS).
        let big_png = Arc::new(make_solid_png(1200, 900, [180, 90, 40, 255]));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let bytes = Arc::clone(&big_png);
            handles.push(std::thread::spawn(move || {
                decode_raster_downscaled(&bytes, 240, 180, 800, 600).unwrap()
            }));
        }
        for h in handles {
            let img = h.join().unwrap();
            assert_eq!((img.width, img.height), (240, 180));
            assert_eq!(img.rgba.len(), 240 * 180 * 4);
        }
        assert!(peak_concurrent_large_decodes() <= 1);
    }

    #[test]
    fn hidpi_raster_fills_its_positioned_box() {
        let color = [40, 140, 90, 255];
        let png = make_solid_png(100, 80, color);
        let image = PositionedImage {
            block_index: 0,
            byte_offset: 0,
            x: 8.0,
            y: 12.0,
            width: 200.0,
            height: 160.0,
            resource_key: "photo.png".into(),
            alt: String::new(),
            alt_runs: Vec::new(),
            is_svg: false,
            inline_svg: None,
        };
        let mut renderer = PageRenderer::default();
        let mut buf = vec![0u8; 240 * 200 * 4];
        let mut loader = |_: &str| Some(png.clone());
        renderer.draw_positioned_image(
            &mut buf,
            &image,
            240,
            200,
            ThemeKind::Sepia.palette(),
            &mut Some(&mut loader),
        );
        let pixels = buf.as_chunks::<4>().0;
        assert_eq!(pixels.iter().filter(|&&px| px == color).count(), 200 * 160);
    }

    #[test]
    fn renders_raster_illustration_and_clamped_svg_into_page() {
        let png_bytes = make_solid_png(300, 200, [40, 140, 90, 255]);
        let svg_xml = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 4000 3000"><rect x="0" y="0" width="4000" height="3000" fill="#c05030"/></svg>"##;

        let font_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
        let mut engine = LayoutEngine::new(Some(&font_dir));
        let doc = ChapterDoc::new(
            "ch_img.xhtml",
            "Images",
            vec![
                TextBlock::plain(
                    0,
                    BlockKind::Image(ImageBlockData {
                        resource_key: "OEBPS/img/photo.png".into(),
                        alt: "Photo".into(),
                        caption: Some("照片说明".into()),
                        is_svg: false,
                        inline_svg: None,
                    }),
                    "照片说明".into(),
                    BlockStyle::default(),
                ),
                TextBlock::plain(
                    1,
                    BlockKind::Image(ImageBlockData {
                        resource_key: String::new(),
                        alt: "Vector".into(),
                        caption: None,
                        is_svg: true,
                        inline_svg: Some(svg_xml.into()),
                    }),
                    "Vector".into(),
                    BlockStyle {
                        page_break_before: true,
                        ..Default::default()
                    },
                ),
            ],
        );

        let params = LayoutParams {
            viewport_width_px: 600,
            viewport_height_px: 500,
            scale_factor: 1.0,
            typography: TypographyConfig::default(),
        };
        let layout = engine.layout_chapter_with_images(&doc, &params, &mut |img| {
            if img.is_svg {
                img.inline_svg
                    .as_deref()
                    .and_then(|s| probe_image_dimensions(s.as_bytes(), true).ok())
            } else {
                probe_image_dimensions(&png_bytes, false).ok()
            }
        });
        assert_eq!(layout.page_count(), 2);

        let mut renderer = PageRenderer::default();
        let palette = ThemeKind::Sepia.palette();
        let mut loader = |key: &str| (key == "OEBPS/img/photo.png").then(|| png_bytes.clone());

        let p0 = renderer.render_page_with_resources(&layout, 0, palette, 1, 1, Some(&mut loader));
        assert!(inked_pixels(&p0, palette) > 10_000);
        assert!(renderer.stats().image_entries >= 1);

        let p1 = renderer.render_page_with_resources(&layout, 1, palette, 1, 1, Some(&mut loader));
        assert!(inked_pixels(&p1, palette) > 10_000);

        // Verify SVG clamp strictly never exceeds 2x viewport even when requested larger.
        #[cfg(feature = "svg")]
        {
            let clamped =
                decode_svg_clamped(svg_xml.as_bytes(), "", 5000, 5000, 400, 300, None).unwrap();
            assert!(clamped.width <= 800 && clamped.height <= 600);
        }
    }

    #[test]
    fn inline_images_use_line_positions_and_fall_back_to_alt_text() {
        use sepia_core::{InlineSpan, InlineStyle};

        let mut mixed = TextBlock::plain(
            0,
            BlockKind::Paragraph,
            "示例说明".into(),
            BlockStyle::default(),
        );
        let image = |byte_offset| InlineSpan::InlineImage {
            resource_key: "icon.png".into(),
            alt: "图示".into(),
            byte_offset,
        };
        mixed.spans.push(image("示例".len() as u32));
        mixed.spans.push(InlineSpan::Link {
            target: "#ref".into(),
            is_footnote_ref: false,
            byte_range: 6..12,
            style: InlineStyle::default(),
        });
        let mut only = TextBlock::plain(
            1,
            BlockKind::Paragraph,
            String::new(),
            BlockStyle {
                page_break_before: true,
                ..Default::default()
            },
        );
        only.spans.push(image(0));
        let doc = ChapterDoc::new("icons", "Icons", vec![mixed, only]);
        let mut engine = LayoutEngine::new(sepia_layout::discover_font_dir().as_deref());
        let params = LayoutParams {
            viewport_width_px: 540,
            viewport_height_px: 340,
            scale_factor: 1.0,
            typography: TypographyConfig::default(),
        };
        let layout = engine.layout_chapter_with_images(&doc, &params, &mut |_| Some((64, 28)));
        let first = &layout.pages[0];
        let line = &first.lines[0];
        let icon = &first.images[0];
        assert_eq!((line.byte_start, line.byte_end), (0, 12));
        assert_eq!(icon.byte_offset, 6);
        assert!(icon.y >= line.top_px && icon.y + icon.height <= line.top_px + line.line_height_px);
        let runs = line.positioned_runs();
        let link = runs
            .iter()
            .find(|r| r.color_kind == RunColorKind::Accent)
            .unwrap();
        assert!(icon.x > layout.margin_x_px);
        assert!(icon.x + icon.width <= layout.margin_x_px + link.glyphs[0].x);
        assert_eq!(layout.page_for_position(1, 0), 1);

        let palette = ThemeKind::Sepia.palette();
        let mut renderer = PageRenderer::default();
        let missing = renderer.render_page(&layout, 1, palette, 1, 1);
        assert!(
            missing
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[0].abs_diff(palette.bg[0]) > 40)
        );

        let color = [255, 0, 0, 255];
        let png = make_solid_png(64, 28, color);
        let mut loader = |key: &str| (key == "icon.png").then(|| png.clone());
        let found =
            renderer.render_page_with_resources(&layout, 1, palette, 2, 1, Some(&mut loader));
        assert_eq!(
            found
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|pixel| **pixel == color)
                .count(),
            64 * 28
        );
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

    fn draw_first_line(
        renderer: &mut PageRenderer,
        chapter: &ChapterLayout,
        change: impl FnOnce(&mut [PositionedGlyphRun]),
    ) -> Vec<u8> {
        let line = &chapter.pages[0].lines[0];
        let mut runs = line.positioned_runs().into_owned();
        change(&mut runs);
        let (w, h) = (chapter.viewport_width_px, chapter.viewport_height_px);
        let palette = ThemeKind::Sepia.palette();
        let mut rgba = palette.bg.repeat(w as usize * h as usize);
        renderer.draw_runs(
            &mut rgba,
            &runs,
            chapter.margin_x_px + line.x_offset_px,
            line.baseline_px,
            w,
            h,
            palette,
        );
        rgba
    }

    #[test]
    fn close_physical_sizes_do_not_share_a_raster() {
        let chapter = sample_layout("字", TypographyConfig::default());
        let mut renderer = PageRenderer::default();
        draw_first_line(&mut renderer, &chapter, |runs| runs[0].font_size_px = 22.08);
        let warm = draw_first_line(&mut renderer, &chapter, |runs| runs[0].font_size_px = 22.0);
        let cold = draw_first_line(&mut PageRenderer::default(), &chapter, |runs| {
            runs[0].font_size_px = 22.0
        });
        assert_eq!(renderer.stats().glyph_misses, 2);
        assert!(warm == cold);
    }

    #[test]
    fn synthetic_bold_thickens_strokes_without_reusing_regular_glyphs() {
        let heading = sample_layout("第一章", TypographyConfig::default());
        let mut renderer = PageRenderer::default();
        let palette = ThemeKind::Sepia.palette();
        let plain = draw_first_line(&mut renderer, &heading, |runs| {
            for run in runs {
                run.embolden = false;
            }
        });
        let bold = renderer.render_page(&heading, 0, palette, 2, 2);
        let ink = |rgba: &[u8]| -> u64 {
            rgba.as_chunks::<4>()
                .0
                .iter()
                .map(|px| u64::from(palette.bg[0] - px[0]))
                .sum()
        };
        assert!(ink(&bold.rgba) > ink(&plain));
        let cold = PageRenderer::default().render_page(&heading, 0, palette, 2, 2);
        assert!(bold.rgba == cold.rgba);
    }

    #[test]
    fn rare_cjk_glyphs_render_via_a_bundled_fallback() {
        let mut fonts = TypographyConfig::default();
        std::mem::swap(&mut fonts.cjk_font, &mut fonts.latin_font);
        let mut fallback = sample_layout("龘𠂔", fonts);
        let runs = fallback.pages[0].lines[0].positioned_runs();
        let glyphs = runs.iter().flat_map(|run| &run.glyphs);
        assert_eq!(glyphs.filter(|g| g.id != 0).count(), 2);
        let primary = sample_layout("龘𠂔", TypographyConfig::default());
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
        let raw = sepia_core::test_fixtures::MIXED;
        let doc = ChapterDoc::from_plain_text("mixed.txt", "Mixed", raw);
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

            save_png(
                &root.join(format!(
                    "target/v0_snapshots/mixed_{}pct.png",
                    (scale * 100.0) as u32
                )),
                &page,
            );
        }

        let params_4k = LayoutParams {
            viewport_width_px: 3840,
            viewport_height_px: 2160,
            scale_factor: 2.0,
            typography: TypographyConfig::default(),
        };
        let long_raw = sepia_core::test_fixtures::LONG_PARAGRAPH;
        let long_doc = ChapterDoc::from_plain_text("long.txt", "Long", long_raw);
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
    }

    #[test]
    fn theme_change_uses_paint_generation_without_relayout() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut layout_engine = LayoutEngine::new(Some(&root.join("assets/fonts")));
        let raw = sepia_core::test_fixtures::CHINESE;
        let doc = ChapterDoc::from_plain_text("chinese.txt", "Chinese", raw);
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
    }

    #[test]
    fn prefetch_never_evicts_visible_page_at_4k() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut layout_engine = LayoutEngine::new(Some(&root.join("assets/fonts")));
        let long_raw = sepia_core::test_fixtures::LONG_PARAGRAPH.repeat(4);
        let doc = ChapterDoc::from_plain_text("long.txt", "Long", &long_raw);
        let params = LayoutParams {
            viewport_width_px: 3840,
            viewport_height_px: 2160,
            scale_factor: 2.0,
            typography: TypographyConfig::default(),
        };
        let chapter = layout_engine.layout_chapter(&doc, &params);
        assert!(chapter.page_count() >= 2);
        let mut renderer = PageRenderer::default();
        renderer.set_viewport(params.viewport_width_px, params.viewport_height_px);
        let palette = ThemeKind::Sepia.palette();

        let p0 = renderer.render_page(&chapter, 0, palette, 1, 1);
        assert!(!p0.from_cache);
        // 3840 * 2160 * 4 = 33,177,600 B (~31.64 MiB): prefetching page 1 cannot fit alongside visible page 0.
        let prefetched = renderer.try_prefetch_page(&chapter, 1, palette, (1, 1), None, &|| false);
        assert!(prefetched.is_none());
        let p0_again = renderer.render_page(&chapter, 0, palette, 1, 1);
        assert!(p0_again.from_cache);
        let stats = renderer.stats();
        assert!(stats.page_bytes <= DEFAULT_PAGE_CACHE_BYTES);
        assert_eq!(stats.page_visible_entries, 1);
        assert_eq!(stats.page_prefetch_entries, 0);
        assert_eq!(stats.page_evictions_visible, 0);
    }

    #[test]
    fn two_screen_cache_keeps_prefetching_while_ui_holds_previous_page() {
        let chapter = sample_layout(&"秋夜读书。\n\n".repeat(60), TypographyConfig::default());
        assert!(chapter.page_count() >= 6);
        let palette = ThemeKind::Sepia.palette();
        let (width, height) = (chapter.viewport_width_px, chapter.viewport_height_px);
        let mut renderer = PageRenderer::default();
        let mut displayed = None;
        for index in 0..5 {
            renderer.set_viewport(width, height);
            let current = renderer.render_page(&chapter, index, palette, 1, 1);
            assert_eq!(current.from_cache, index != 0);
            let prefetched = renderer
                .try_prefetch_page(&chapter, index + 1, palette, (1, 1), None, &|| false)
                .unwrap();
            if let Some(previous) = displayed {
                assert!(!Arc::ptr_eq(&previous, &prefetched.rgba));
            }
            displayed = Some(current.rgba);
            let stats = renderer.stats();
            assert_eq!(stats.page_bytes, 2 * (width * height * 4) as usize);
            assert_eq!(stats.page_visible_entries, 1);
            assert_eq!(stats.page_prefetch_entries, 1);
        }
        renderer.retain_generation(2, 1);
        assert!(renderer.pending_reuse.is_some());
        renderer.set_viewport(width / 2, height);
        assert!(renderer.pending_reuse.is_none());
        assert_eq!(renderer.stats().page_bytes, 0);
    }

    #[test]
    fn two_screen_cache_keeps_both_columns_of_prefetched_spread() {
        let chapter = sample_layout(&"秋夜读书。\n\n".repeat(60), TypographyConfig::default());
        assert!(chapter.page_count() >= 6);
        let palette = ThemeKind::Sepia.palette();
        let mut renderer = PageRenderer::default();
        renderer.set_viewport(chapter.viewport_width_px * 2, chapter.viewport_height_px);
        for start in [0, 2] {
            for index in start..start + 2 {
                let column = renderer.render_page(&chapter, index, palette, 1, 1);
                assert_eq!(column.from_cache, start != 0);
            }
            for index in start + 2..start + 4 {
                renderer
                    .try_prefetch_page(&chapter, index, palette, (1, 1), None, &|| false)
                    .unwrap();
            }
            assert_eq!(renderer.stats().page_entries, 4);
            assert_eq!(renderer.stats().page_prefetch_entries, 2);
        }
        for index in 2..6 {
            assert!(
                renderer
                    .render_page(&chapter, index, palette, 1, 1)
                    .from_cache
            );
        }
    }

    #[test]
    fn memory_pressure_evicts_prefetch_then_non_visible_before_visible() {
        let chapter = sample_layout(
            &"秋夜读书，灯影摇曳。\n\n".repeat(40),
            TypographyConfig::default(),
        );
        assert!(chapter.page_count() >= 4);
        let page_bytes =
            (chapter.viewport_width_px as usize) * (chapter.viewport_height_px as usize) * 4;
        // Budget fits exactly 3 pages.
        let mut renderer = PageRenderer::with_budgets(
            DEFAULT_GLYPH_CACHE_BYTES,
            page_bytes * 3,
            DEFAULT_IMAGE_CACHE_BYTES,
        );
        let palette = ThemeKind::Sepia.palette();

        // Render p0 (visible), prefetch p1 (prefetch), then render p2 (p0 becomes non-visible, p2 visible).
        let _ = renderer.render_page(&chapter, 0, palette, 1, 1);
        assert!(
            renderer
                .try_prefetch_page(&chapter, 1, palette, (1, 1), None, &|| false)
                .is_some()
        );
        let _ = renderer.render_page(&chapter, 2, palette, 1, 1);
        assert_eq!(renderer.stats().page_entries, 3);
        assert_eq!(renderer.stats().page_prefetch_entries, 1);

        // Rendering p3 overflows the 3-page budget: must evict prefetched p1 FIRST, NOT p0 or p2.
        let _ = renderer.render_page(&chapter, 3, palette, 1, 1);
        let stats = renderer.stats();
        assert_eq!(stats.page_evictions_prefetch, 1);
        assert_eq!(stats.page_evictions_non_visible, 0);
        assert_eq!(stats.page_evictions_visible, 0);
        assert_eq!(stats.page_entries, 3);

        // Rendering p1 now (foreground) overflows again: must evict oldest non-visible p0 next.
        let p1 = renderer.render_page(&chapter, 1, palette, 1, 1);
        assert!(
            !p1.from_cache,
            "p1 should have been the evicted prefetch entry"
        );
        let stats = renderer.stats();
        assert_eq!(stats.page_evictions_non_visible, 1);

        // Explicit pressure eviction retains only the visible page (p1).
        renderer.evict_for_pressure();
        let stats = renderer.stats();
        assert_eq!(stats.page_entries, 1);
        assert_eq!(stats.page_visible_entries, 1);
        assert!(renderer.render_page(&chapter, 1, palette, 1, 1).from_cache);

        // Returning to shelf releases all cached pages.
        renderer.release_for_shelf();
        assert_eq!(renderer.stats().page_bytes, 0);
    }

    #[test]
    fn large_image_decode_evicts_prefetch_and_non_visible_pages_first() {
        let large_png = make_solid_png(1200, 900, [48, 120, 96, 255]); // 1.08M px >= 1M threshold
        let mut blocks = vec![
            TextBlock::plain(
                0,
                BlockKind::Paragraph,
                "普通文本页".repeat(40),
                BlockStyle::default(),
            ),
            TextBlock::plain(
                1,
                BlockKind::Paragraph,
                "第二页文本".repeat(40),
                BlockStyle {
                    page_break_before: true,
                    ..Default::default()
                },
            ),
            TextBlock::plain(
                2,
                BlockKind::Image(ImageBlockData {
                    resource_key: "OEBPS/big.png".into(),
                    alt: "大图".into(),
                    caption: None,
                    is_svg: false,
                    inline_svg: None,
                }),
                String::new(),
                BlockStyle {
                    page_break_before: true,
                    ..Default::default()
                },
            ),
        ];
        blocks[0].style.margin_bottom = sepia_core::BlockSpacing::Normal;
        let doc = ChapterDoc::new("ch1.xhtml", "大图章", blocks);
        let font_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts");
        let mut engine = LayoutEngine::new(Some(&font_dir));
        let params = LayoutParams {
            viewport_width_px: 480,
            viewport_height_px: 320,
            scale_factor: 1.0,
            typography: TypographyConfig::default(),
        };
        let layout = engine.layout_chapter_with_images(&doc, &params, &mut |_| Some((1200, 900)));
        assert!(layout.page_count() >= 3);

        let mut renderer = PageRenderer::default();
        let palette = ThemeKind::Sepia.palette();
        let _ = renderer.render_page(&layout, 0, palette, 1, 1);
        let _ = renderer.try_prefetch_page(&layout, 1, palette, (1, 1), None, &|| false);
        assert_eq!(renderer.stats().page_entries, 2);

        let img_page = layout.page_count() - 1;
        let mut loader = |key: &str| (key == "OEBPS/big.png").then(|| large_png.clone());
        let rendered = renderer.render_page_with_resources(
            &layout,
            img_page,
            palette,
            1,
            1,
            Some(&mut loader),
        );
        assert!(inked_pixels(&rendered, palette) > 1000);
        let stats = renderer.stats();
        assert!(stats.page_evictions_prefetch >= 1);
        assert!(stats.image_bytes <= DEFAULT_IMAGE_CACHE_BYTES);
        assert!(peak_concurrent_large_decodes() <= 1);
    }

    #[test]
    fn div255_round_matches_exact_division() {
        for v in 0..=65025u32 {
            assert_eq!(div255_round(v), ((v + 127) / 255) as u8, "v={v}");
        }
    }

    #[test]
    fn lcd_rgb_and_bgr_align_subpixel_edges_and_isolate_caches() {
        let chapter = sample_layout("IlIlIl 秋夜读书", TypographyConfig::default());
        let palette = ThemeKind::Day.palette();
        let mut renderer = PageRenderer::default();
        assert_eq!(renderer.subpixel_mode(), SubpixelMode::Grayscale);

        let gray = renderer.render_page(&chapter, 0, palette, 1, 1);
        let gray_bytes = renderer.stats().glyph_bytes;
        assert!(inked_pixels(&gray, palette) > 0);

        renderer.set_subpixel_mode(SubpixelMode::LcdRgb);
        let rgb = renderer.render_page(&chapter, 0, palette, 1, 1);
        assert!(!rgb.from_cache);
        let rgb_bytes = renderer.stats().glyph_bytes;
        assert!(rgb_bytes > gray_bytes);
        assert_ne!(gray.rgba, rgb.rgba);

        renderer.set_subpixel_mode(SubpixelMode::LcdBgr);
        let bgr = renderer.render_page(&chapter, 0, palette, 1, 1);
        assert!(!bgr.from_cache);
        assert_ne!(rgb.rgba, bgr.rgba);

        // On Day (dark ink on light bg), RGB and BGR should produce opposite R vs B edge polarity.
        let mut rgb_b_darker_than_r = 0usize;
        let mut bgr_r_darker_than_b = 0usize;
        for (p_rgb, p_bgr) in rgb
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(bgr.rgba.as_chunks::<4>().0)
        {
            if i32::from(p_rgb[2]) + 15 < i32::from(p_rgb[0]) {
                rgb_b_darker_than_r += 1;
            }
            if i32::from(p_bgr[0]) + 15 < i32::from(p_bgr[2]) {
                bgr_r_darker_than_b += 1;
            }
        }
        assert!(rgb_b_darker_than_r > 20);
        assert!(bgr_r_darker_than_b > 20);

        // Switching back to Grayscale hits its isolated cache entry.
        renderer.set_subpixel_mode(SubpixelMode::Grayscale);
        let gray_again = renderer.render_page(&chapter, 0, palette, 1, 1);
        assert!(gray_again.from_cache);
        assert_eq!(gray_again.rgba, gray.rgba);
    }
}
