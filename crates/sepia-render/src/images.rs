use std::fmt;
use std::hash::{Hash, Hasher};
use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use image::{ImageFormat, ImageReader, Limits};
use sepia_core::{BookSource, MAX_IMAGE_PIXELS};

mod resample;
#[cfg(test)]
mod tests;

pub const DEFAULT_IMAGE_CACHE_BYTES: usize = 24 * 1024 * 1024;
const LARGE_IMAGE_THRESHOLD_PIXELS: u64 = 1_000_000;
const MAX_DECODE_BYTES: u64 = 160 * 1024 * 1024;

/// Global serialization gate ensuring at most ONE large image is decoded at a time,
/// bounding transient full-RGBA decode memory peaks (§4.4 / SEPIA-16).
static LARGE_IMAGE_DECODE_LOCK: Mutex<()> = Mutex::new(());
static ACTIVE_LARGE_DECODES: AtomicUsize = AtomicUsize::new(0);
static PEAK_CONCURRENT_LARGE_DECODES: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    /// Straight-alpha RGBA8 pixels (`width * height * 4` bytes), scaled to display size.
    pub rgba: Arc<[u8]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageError {
    TooManyPixels { width: u32, height: u32, limit: u64 },
    DecodeFailed(String),
    SvgDisabled,
    InvalidSvg(String),
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImageError::TooManyPixels {
                width,
                height,
                limit,
            } => write!(
                f,
                "image dimensions {width}x{height} exceed pixel limit {limit}"
            ),
            ImageError::DecodeFailed(e) => write!(f, "image decode failed: {e}"),
            ImageError::SvgDisabled => write!(f, "SVG vector rendering feature is disabled"),
            ImageError::InvalidSvg(e) => write!(f, "invalid SVG: {e}"),
        }
    }
}

impl std::error::Error for ImageError {}

/// Returns the observed peak concurrent large-image decodes (for verification tests).
pub fn peak_concurrent_large_decodes() -> usize {
    PEAK_CONCURRENT_LARGE_DECODES.load(Ordering::Relaxed)
}

/// Reads image dimensions with the default decode budget.
pub fn probe_image_dimensions(bytes: &[u8], is_svg: bool) -> Result<(u32, u32), ImageError> {
    ImageDecoder::default().probe_dimensions(bytes, is_svg)
}

/// Decodes a raster image (PNG/JPEG/WebP/GIF) enforcing the 32M-pixel header check,
/// single-large-image concurrency serialization, and immediate downsampling to the
/// requested target display box (capped to `2x` viewport dimensions).
pub fn decode_raster_downscaled(
    bytes: &[u8],
    target_w: u32,
    target_h: u32,
    viewport_w: u32,
    viewport_h: u32,
) -> Result<DecodedImage, ImageError> {
    ImageDecoder::default().decode_raster(bytes, (target_w, target_h), (viewport_w, viewport_h))
}

/// Callback used to fetch archived book resources (images, SVG) on demand.
pub type ResourceLoader<'a> = &'a mut dyn FnMut(&str) -> Option<Vec<u8>>;

/// Decodes an SVG image:
/// 1. If the SVG only wraps an internal raster `<image href="..."/>`, extracts and decodes that bitmap directly.
/// 2. Otherwise rasterizes the vector SVG via optional `resvg`, strictly clamped to `<= 2x` viewport size
///    and with external filesystem/network resolvers disabled.
pub fn decode_svg_clamped(
    svg_bytes: &[u8],
    svg_base_key: &str,
    target_w: u32,
    target_h: u32,
    viewport_w: u32,
    viewport_h: u32,
    resource_loader: Option<ResourceLoader<'_>>,
) -> Result<DecodedImage, ImageError> {
    ImageDecoder::default().decode_svg(
        svg_bytes,
        svg_base_key,
        (target_w, target_h),
        (viewport_w, viewport_h),
        resource_loader,
    )
}

/// The lock must span the actual decode, including any rasterization done inside resvg.
struct LargeDecodeGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl LargeDecodeGuard {
    fn acquire() -> Self {
        let lock = LARGE_IMAGE_DECODE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let cur = ACTIVE_LARGE_DECODES.fetch_add(1, Ordering::SeqCst) + 1;
        PEAK_CONCURRENT_LARGE_DECODES.fetch_max(cur, Ordering::SeqCst);
        Self { _lock: lock }
    }
}

impl Drop for LargeDecodeGuard {
    fn drop(&mut self) {
        ACTIVE_LARGE_DECODES.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageDecoder {
    max_pixels: u64,
    upscale_rasters: bool,
}

impl Default for ImageDecoder {
    fn default() -> Self {
        Self {
            max_pixels: MAX_IMAGE_PIXELS,
            upscale_rasters: false,
        }
    }
}

impl ImageDecoder {
    pub fn for_book(book: &dyn BookSource) -> Self {
        Self {
            max_pixels: book.max_image_pixels().min(MAX_IMAGE_PIXELS),
            ..Self::default()
        }
    }

    /// Page layout already accounts for display scaling. Thumbnails stay downscale-only.
    pub(crate) fn for_page(mut self) -> Self {
        self.upscale_rasters = true;
        self
    }

    pub fn probe_dimensions(self, bytes: &[u8], is_svg: bool) -> Result<(u32, u32), ImageError> {
        if is_svg {
            // SVG viewBox units are not pixels. Check the rasterized output and embedded rasters separately.
            return probe_svg_dimensions(bytes);
        }
        let reader = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| ImageError::DecodeFailed(e.to_string()))?;
        let (w, h) = reader
            .into_dimensions()
            .map_err(|e| ImageError::DecodeFailed(e.to_string()))?;
        self.check_pixel_limit(w, h)?;
        Ok((w, h))
    }

    fn check_pixel_limit(self, width: u32, height: u32) -> Result<(), ImageError> {
        if width == 0 || height == 0 {
            return Err(ImageError::DecodeFailed("zero image dimension".into()));
        }
        let pixels = (width as u64).saturating_mul(height as u64);
        if pixels > self.max_pixels {
            return Err(ImageError::TooManyPixels {
                width,
                height,
                limit: self.max_pixels,
            });
        }
        Ok(())
    }

    pub fn decode_raster(
        self,
        bytes: &[u8],
        target: (u32, u32),
        viewport: (u32, u32),
    ) -> Result<DecodedImage, ImageError> {
        self.decode_raster_with_hook(bytes, target, viewport, || {})
            .map(|(img, _)| img)
    }

    pub(crate) fn decode_raster_with_hook(
        self,
        bytes: &[u8],
        (target_w, target_h): (u32, u32),
        (viewport_w, viewport_h): (u32, u32),
        on_large: impl FnOnce(),
    ) -> Result<(DecodedImage, bool), ImageError> {
        let mut reader = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(decode_error)?;
        // Check IHDR before asking png to allocate scanline or metadata buffers.
        let mut png = (reader.format() == Some(ImageFormat::Png)).then(|| {
            let limits = png::Limits {
                bytes: MAX_DECODE_BYTES as usize,
            };
            png::Decoder::new_with_limits(Cursor::new(bytes), limits)
        });
        let (nat_w, nat_h) = if let Some(decoder) = &mut png {
            let (width, height) = decoder.read_header_info().map_err(decode_error)?.size();
            self.check_pixel_limit(width, height)?;
            (width, height)
        } else {
            self.probe_dimensions(bytes, false)?
        };
        let pixels = (nat_w as u64).saturating_mul(nat_h as u64);

        let max_w = target_w.max(1).min(viewport_w.saturating_mul(2).max(1));
        let max_h = target_h.max(1).min(viewport_h.saturating_mul(2).max(1));
        let (out_w, out_h) = if !self.upscale_rasters && nat_w <= max_w && nat_h <= max_h {
            (nat_w, nat_h)
        } else {
            fit_preserving_aspect(nat_w, nat_h, max_w, max_h)
        };
        self.check_pixel_limit(out_w, out_h)?;
        let output_pixels = u64::from(out_w) * u64::from(out_h);
        let is_large = pixels.max(output_pixels) >= LARGE_IMAGE_THRESHOLD_PIXELS;
        if is_large {
            on_large();
        }
        let _guard = is_large.then(LargeDecodeGuard::acquire);
        let mut limits = Limits::default();
        limits.max_image_width = Some(32_768);
        limits.max_image_height = Some(32_768);
        limits.max_alloc = Some(MAX_DECODE_BYTES);
        limits
            .check_dimensions(nat_w, nat_h)
            .map_err(decode_error)?;
        let output = (out_w, out_h);
        let streamed = if out_w > nat_w || out_h > nat_h {
            None
        } else if let Some(decoder) = png {
            resample::decode_png(decoder, output)?
        } else if reader.format() == Some(ImageFormat::Jpeg) && output != (nat_w, nat_h) {
            resample::decode_jpeg(bytes, (nat_w, nat_h), output)?
        } else {
            None
        };
        let rgba = if let Some(rgba) = streamed {
            rgba
        } else {
            reader.limits(limits);
            let img = reader.decode().map_err(decode_error)?;
            resample::into_display(img, output)?
        };
        let opaque = rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 255);
        Ok((
            DecodedImage {
                width: out_w,
                height: out_h,
                rgba,
            },
            opaque,
        ))
    }

    pub fn decode_svg(
        self,
        svg_bytes: &[u8],
        svg_base_key: &str,
        target: (u32, u32),
        viewport: (u32, u32),
        mut resource_loader: Option<ResourceLoader<'_>>,
    ) -> Result<DecodedImage, ImageError> {
        // Direct bitmap extraction for `<svg><image href="..."/></svg>` cover wrappers.
        if let Ok(svg_str) = std::str::from_utf8(svg_bytes)
            && let Some(rel_href) = extract_simple_svg_bitmap_href(svg_str)
            && let Some(ref mut loader) = resource_loader
            && let Some(resolved_key) = resolve_svg_relative_key(svg_base_key, &rel_href)
            && let Some(bitmap_bytes) = loader(&resolved_key)
        {
            return self.decode_raster(&bitmap_bytes, target, viewport);
        }

        #[cfg(feature = "svg")]
        {
            self.render_vector_svg_resvg(svg_bytes, target, viewport)
        }

        #[cfg(not(feature = "svg"))]
        {
            Err(ImageError::SvgDisabled)
        }
    }

    #[cfg(feature = "svg")]
    fn render_vector_svg_resvg(
        self,
        svg_bytes: &[u8],
        (target_w, target_h): (u32, u32),
        (viewport_w, viewport_h): (u32, u32),
    ) -> Result<DecodedImage, ImageError> {
        use resvg::tiny_skia::{Pixmap, Transform};
        use resvg::usvg::{ImageHrefResolver, Options, Resolvers, Tree};

        let opt = Options {
            resources_dir: None,
            max_depth: 256,
            ..Options::default()
        };

        // Security guardrail: disable ALL host filesystem/string href resolution inside SVG,
        // and enforce the book's pixel limit on any embedded data-URL raster images.
        let has_large_raster = std::sync::atomic::AtomicBool::new(false);
        let default_data = ImageHrefResolver::default_data_resolver();
        let resolvers = Resolvers {
            image_href: ImageHrefResolver {
                resolve_string: Box::new(|_, _, _| None),
                resolve_data: Box::new(|mime, data, opts, res| {
                    if mime != "image/svg+xml" {
                        let (w, h) = self.probe_dimensions(&data, false).ok()?;
                        if u64::from(w) * u64::from(h) >= LARGE_IMAGE_THRESHOLD_PIXELS {
                            has_large_raster.store(true, Ordering::Relaxed);
                        }
                    }
                    default_data(mime, data, opts, res)
                }),
            },
            ..Resolvers::default()
        };

        let tree = Tree::from_data(svg_bytes, &opt, &resolvers)
            .map_err(|e| ImageError::InvalidSvg(e.to_string()))?;

        let svg_size = tree.size();
        let nat_w = svg_size.width().max(1.0);
        let nat_h = svg_size.height().max(1.0);

        // Clamp output strictly to <= min(target, 2x viewport) (§4.2).
        let max_w = target_w.max(1).min(viewport_w.saturating_mul(2).max(1)) as f32;
        let max_h = target_h.max(1).min(viewport_h.saturating_mul(2).max(1)) as f32;
        let scale = (max_w / nat_w).min(max_h / nat_h);
        let out_w = (nat_w * scale).round().max(1.0) as u32;
        let out_h = (nat_h * scale).round().max(1.0) as u32;
        self.check_pixel_limit(out_w, out_h)?;

        let mut pixmap = Pixmap::new(out_w, out_h).ok_or_else(|| {
            ImageError::InvalidSvg(format!("cannot allocate {out_w}x{out_h} pixmap"))
        })?;
        let sx = out_w as f32 / nat_w;
        let sy = out_h as f32 / nat_h;
        {
            let _guard = has_large_raster
                .load(Ordering::Relaxed)
                .then(LargeDecodeGuard::acquire);
            resvg::render(&tree, Transform::from_scale(sx, sy), &mut pixmap.as_mut());
        }

        // Convert premultiplied RGBA from tiny-skia to straight RGBA for uniform blending.
        let mut rgba = pixmap.take();
        for px in rgba.as_chunks_mut::<4>().0 {
            let a = px[3];
            if a > 0 && a < 255 {
                let a_u16 = a as u16;
                px[0] = ((px[0] as u16 * 255 + a_u16 / 2) / a_u16).min(255) as u8;
                px[1] = ((px[1] as u16 * 255 + a_u16 / 2) / a_u16).min(255) as u8;
                px[2] = ((px[2] as u16 * 255 + a_u16 / 2) / a_u16).min(255) as u8;
            }
        }

        Ok(DecodedImage {
            width: out_w,
            height: out_h,
            rgba: Arc::from(rgba),
        })
    }
}

fn fit_preserving_aspect(nat_w: u32, nat_h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let scale = (max_w as f64 / nat_w as f64).min(max_h as f64 / nat_h as f64);
    let w = ((nat_w as f64 * scale).round() as u32).clamp(1, max_w.max(1));
    let h = ((nat_h as f64 * scale).round() as u32).clamp(1, max_h.max(1));
    (w, h)
}

fn decode_error(error: impl fmt::Display) -> ImageError {
    ImageError::DecodeFailed(error.to_string())
}

/// Lightweight SVG natural dimension probe (`viewBox` or `width`/`height` attributes).
/// Works even when the optional `svg` (`resvg`) feature is disabled.
fn probe_svg_dimensions(bytes: &[u8]) -> Result<(u32, u32), ImageError> {
    let text =
        std::str::from_utf8(bytes).map_err(|_| ImageError::InvalidSvg("non-UTF-8 SVG".into()))?;
    let head = &text[..text.floor_char_boundary(4096)];
    let lower = head.to_ascii_lowercase();
    let Some(svg_start) = lower.find("<svg") else {
        return Err(ImageError::InvalidSvg("missing <svg> root".into()));
    };
    let tag_end = head[svg_start..]
        .find('>')
        .map_or(head.len(), |off| svg_start + off);
    let open_tag = &head[svg_start..tag_end];

    if let Some(vb) = extract_xml_attr(open_tag, "viewBox") {
        let nums: Vec<f32> = vb
            .split(|c: char| c.is_ascii_whitespace() || c == ',')
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<f32>().ok())
            .collect();
        if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
            return Ok((
                nums[2].round().max(1.0) as u32,
                nums[3].round().max(1.0) as u32,
            ));
        }
    }

    let w = extract_xml_attr(open_tag, "width").and_then(parse_svg_len);
    let h = extract_xml_attr(open_tag, "height").and_then(parse_svg_len);
    match (w, h) {
        (Some(w), Some(h)) => Ok((w.round().max(1.0) as u32, h.round().max(1.0) as u32)),
        _ => Ok((400, 300)),
    }
}

fn extract_xml_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let lower = tag.to_ascii_lowercase();
    let needle = format!("{}=", name.to_ascii_lowercase());
    let idx = lower.find(&needle)?;
    let rest = tag[idx + needle.len()..].trim_start();
    let quote = rest.as_bytes().first().copied()?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let after = &rest[1..];
    let end = after.find(quote as char)?;
    Some(&after[..end])
}

fn parse_svg_len(val: &str) -> Option<f32> {
    let trimmed = val.trim();
    if trimmed.ends_with('%') {
        return None;
    }
    let num_part: String = trimmed
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '+')
        .collect();
    let n: f32 = num_part.parse().ok()?;
    (n > 0.0).then_some(n)
}

fn extract_simple_svg_bitmap_href(svg: &str) -> Option<String> {
    let lower = svg.to_ascii_lowercase();
    for shape in [
        "<path",
        "<circle",
        "<ellipse",
        "<rect",
        "<polygon",
        "<polyline",
        "<line",
        "<text",
    ] {
        if lower.contains(shape) {
            return None;
        }
    }
    let img_idx = lower.find("<image")?;
    let end = svg[img_idx..].find('>')?;
    let tag = &svg[img_idx..img_idx + end];
    let href = extract_xml_attr(tag, "xlink:href").or_else(|| extract_xml_attr(tag, "href"))?;
    let trimmed = href.trim();
    if trimmed.is_empty()
        || trimmed.contains("://")
        || trimmed.starts_with("data:")
        || trimmed.starts_with('/')
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn resolve_svg_relative_key(base_key: &str, rel_href: &str) -> Option<String> {
    let base_dir = match base_key.rfind('/') {
        Some(pos) => &base_key[..pos],
        None => "",
    };
    let mut stack: Vec<&str> = base_dir
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    for seg in rel_href.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                stack.pop()?;
            }
            other => stack.push(other),
        }
    }
    (!stack.is_empty()).then(|| stack.join("/"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ImageCacheKey {
    source_hash: u64,
    width: u32,
    height: u32,
}

impl ImageCacheKey {
    pub(crate) fn new(id_str: &str, width: u32, height: u32) -> Self {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        id_str.hash(&mut h);
        Self {
            source_hash: h.finish(),
            width,
            height,
        }
    }
}

pub(crate) struct CachedImage {
    pub(crate) image: DecodedImage,
    pub(crate) opaque: bool,
}

/// Byte-budgeted O(1) LRU cache for downsampled display-sized images (24 MiB default).
pub(crate) struct ImageCache {
    lru: crate::lru::ByteLru<ImageCacheKey, CachedImage>,
}

impl ImageCache {
    pub(crate) fn new(max_bytes: usize) -> Self {
        Self {
            lru: crate::lru::ByteLru::new(max_bytes),
        }
    }

    pub(crate) fn max_bytes(&self) -> usize {
        self.lru.max_bytes()
    }

    pub(crate) fn cur_bytes(&self) -> usize {
        self.lru.cur_bytes()
    }

    pub(crate) fn len(&self) -> usize {
        self.lru.len()
    }

    pub(crate) fn hits(&self) -> u64 {
        self.lru.hits()
    }

    pub(crate) fn misses(&self) -> u64 {
        self.lru.misses()
    }

    pub(crate) fn clear(&mut self) {
        self.lru.clear();
    }

    pub(crate) fn evict_to_bytes(&mut self, target_bytes: usize) {
        self.lru.evict_to_bytes(target_bytes);
    }

    pub(crate) fn get(&mut self, key: &ImageCacheKey) -> Option<(DecodedImage, bool)> {
        self.lru.get(key).map(|c| (c.image.clone(), c.opaque))
    }

    pub(crate) fn insert(&mut self, key: ImageCacheKey, image: DecodedImage, opaque: bool) {
        let bytes = image.rgba.len();
        self.lru.insert(key, CachedImage { image, opaque }, bytes);
    }
}
