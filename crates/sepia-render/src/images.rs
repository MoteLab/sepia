use std::fmt;
use std::hash::{Hash, Hasher};
use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use image::{DynamicImage, GenericImageView, ImageReader, Limits};
use sepia_core::{BookSource, MAX_IMAGE_PIXELS};

pub const DEFAULT_IMAGE_CACHE_BYTES: usize = 24 * 1024 * 1024;
const LARGE_IMAGE_THRESHOLD_PIXELS: u64 = 1_000_000;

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
        let (nat_w, nat_h) = self.probe_dimensions(bytes, false)?;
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
        let mut reader = ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| ImageError::DecodeFailed(e.to_string()))?;
        let mut limits = Limits::default();
        limits.max_image_width = Some(32_768);
        limits.max_image_height = Some(32_768);
        limits.max_alloc = Some(160 * 1024 * 1024);
        reader.limits(limits);

        let img = reader
            .decode()
            .map_err(|e| ImageError::DecodeFailed(e.to_string()))?;

        let inherently_opaque = matches!(
            img,
            DynamicImage::ImageRgb8(_)
                | DynamicImage::ImageLuma8(_)
                | DynamicImage::ImageRgb16(_)
                | DynamicImage::ImageLuma16(_)
                | DynamicImage::ImageRgb32F(_)
        );

        // Resample directly into the final RGBA8 display buffer without allocating
        // an intermediate full-width Rgba32F image (saves ~100–200 MiB on 12–32M px images).
        let raw = if img.width() != out_w || img.height() != out_h {
            resample_to_rgba8(&img, out_w, out_h)
        } else {
            img.into_rgba8().into_raw()
        };
        let opaque = inherently_opaque || raw.as_chunks::<4>().0.iter().all(|px| px[3] == 255);
        Ok((
            DecodedImage {
                width: out_w,
                height: out_h,
                rgba: Arc::from(raw),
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

/// Resamples `img` directly into a straight-alpha RGBA8 buffer of `(out_w, out_h)`.
/// Uses exact area-box averaging for downscaling (~`out_w * 16 B` scratch) and
/// bilinear interpolation when upscaling, avoiding `image::resize_exact`'s huge
/// `Rgba32FImage` intermediate allocation on multi-megapixel book illustrations.
fn resample_to_rgba8(img: &DynamicImage, out_w: u32, out_h: u32) -> Vec<u8> {
    let (src_w, src_h) = img.dimensions();
    if out_w <= src_w && out_h <= src_h {
        downscale_area_rgba8(img, src_w, src_h, out_w, out_h)
    } else {
        upscale_bilinear_rgba8(img, src_w, src_h, out_w, out_h)
    }
}

#[inline]
fn sample_rgba(img: &DynamicImage, x: u32, y: u32) -> [f32; 4] {
    match img {
        DynamicImage::ImageRgba8(buf) => {
            let p = buf.get_pixel(x, y).0;
            [p[0] as f32, p[1] as f32, p[2] as f32, p[3] as f32]
        }
        DynamicImage::ImageRgb8(buf) => {
            let p = buf.get_pixel(x, y).0;
            [p[0] as f32, p[1] as f32, p[2] as f32, 255.0]
        }
        DynamicImage::ImageLuma8(buf) => {
            let v = buf.get_pixel(x, y).0[0] as f32;
            [v, v, v, 255.0]
        }
        DynamicImage::ImageLumaA8(buf) => {
            let p = buf.get_pixel(x, y).0;
            let v = p[0] as f32;
            [v, v, v, p[1] as f32]
        }
        other => {
            let p = other.get_pixel(x, y).0;
            [p[0] as f32, p[1] as f32, p[2] as f32, p[3] as f32]
        }
    }
}

struct AxisSpan {
    start: u32,
    end: u32,
    first_w: f32,
    last_w: f32,
}

fn build_area_spans(src: u32, dst: u32) -> Vec<AxisSpan> {
    let scale = src as f32 / dst as f32;
    (0..dst)
        .map(|o| {
            let f0 = o as f32 * scale;
            let f1 = ((o + 1) as f32 * scale).min(src as f32);
            let start = (f0.floor() as u32).min(src - 1);
            let end = (f1.ceil() as u32).clamp(start + 1, src);
            let first_w = if end == start + 1 {
                f1 - f0
            } else {
                (start + 1) as f32 - f0
            };
            let last_w = if end == start + 1 {
                0.0
            } else {
                (f1 - (end - 1) as f32).max(0.0)
            };
            AxisSpan {
                start,
                end,
                first_w,
                last_w,
            }
        })
        .collect()
}

fn downscale_area_rgba8(
    img: &DynamicImage,
    src_w: u32,
    src_h: u32,
    out_w: u32,
    out_h: u32,
) -> Vec<u8> {
    let x_spans = build_area_spans(src_w, out_w);
    let y_spans = build_area_spans(src_h, out_h);
    let inv_area = (out_w as f32 * out_h as f32) / (src_w as f32 * src_h as f32);
    let mut row_accum = vec![[0.0f32; 4]; out_w as usize];
    let mut out = vec![0u8; (out_w as usize) * (out_h as usize) * 4];

    for (oy, ys) in y_spans.iter().enumerate() {
        row_accum.fill([0.0; 4]);
        for sy in ys.start..ys.end {
            let wy = if sy == ys.start {
                ys.first_w
            } else if sy + 1 == ys.end {
                ys.last_w
            } else {
                1.0
            };
            if wy <= 0.0 {
                continue;
            }
            match img {
                DynamicImage::ImageRgba8(buf) => {
                    let row_start = (sy as usize) * (src_w as usize) * 4;
                    let row = &buf.as_raw()[row_start..row_start + (src_w as usize) * 4];
                    accumulate_row_rgba(&x_spans, row, wy, &mut row_accum);
                }
                DynamicImage::ImageRgb8(buf) => {
                    let row_start = (sy as usize) * (src_w as usize) * 3;
                    let row = &buf.as_raw()[row_start..row_start + (src_w as usize) * 3];
                    accumulate_row_rgb(&x_spans, row, wy, &mut row_accum);
                }
                _ => {
                    for (ox, xs) in x_spans.iter().enumerate() {
                        let mut acc = [0.0f32; 4];
                        for sx in xs.start..xs.end {
                            let wx = if sx == xs.start {
                                xs.first_w
                            } else if sx + 1 == xs.end {
                                xs.last_w
                            } else {
                                1.0
                            };
                            let p = sample_rgba(img, sx, sy);
                            acc[0] += p[0] * wx;
                            acc[1] += p[1] * wx;
                            acc[2] += p[2] * wx;
                            acc[3] += p[3] * wx;
                        }
                        row_accum[ox][0] += acc[0] * wy;
                        row_accum[ox][1] += acc[1] * wy;
                        row_accum[ox][2] += acc[2] * wy;
                        row_accum[ox][3] += acc[3] * wy;
                    }
                }
            }
        }
        let dst_row = &mut out[oy * (out_w as usize) * 4..(oy + 1) * (out_w as usize) * 4];
        for (ox, acc) in row_accum.iter().enumerate() {
            let d = ox * 4;
            dst_row[d] = (acc[0] * inv_area).round().clamp(0.0, 255.0) as u8;
            dst_row[d + 1] = (acc[1] * inv_area).round().clamp(0.0, 255.0) as u8;
            dst_row[d + 2] = (acc[2] * inv_area).round().clamp(0.0, 255.0) as u8;
            dst_row[d + 3] = (acc[3] * inv_area).round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

fn accumulate_row_rgba(x_spans: &[AxisSpan], row: &[u8], wy: f32, row_accum: &mut [[f32; 4]]) {
    let pixels = row.as_chunks::<4>().0;
    for (acc, xs) in row_accum.iter_mut().zip(x_spans) {
        let start = xs.start as usize;
        let end = xs.end as usize;
        let first = pixels[start];
        let mut r = first[0] as f32 * xs.first_w;
        let mut g = first[1] as f32 * xs.first_w;
        let mut b = first[2] as f32 * xs.first_w;
        let mut a = first[3] as f32 * xs.first_w;
        if end > start + 1 {
            let mid_end = end - 1;
            if mid_end > start + 1 {
                let (mut mr, mut mg, mut mb, mut ma) = (0u32, 0u32, 0u32, 0u32);
                for px in &pixels[start + 1..mid_end] {
                    mr += px[0] as u32;
                    mg += px[1] as u32;
                    mb += px[2] as u32;
                    ma += px[3] as u32;
                }
                r += mr as f32;
                g += mg as f32;
                b += mb as f32;
                a += ma as f32;
            }
            if xs.last_w > 0.0 {
                let last = pixels[mid_end];
                r += last[0] as f32 * xs.last_w;
                g += last[1] as f32 * xs.last_w;
                b += last[2] as f32 * xs.last_w;
                a += last[3] as f32 * xs.last_w;
            }
        }
        acc[0] += r * wy;
        acc[1] += g * wy;
        acc[2] += b * wy;
        acc[3] += a * wy;
    }
}

fn accumulate_row_rgb(x_spans: &[AxisSpan], row: &[u8], wy: f32, row_accum: &mut [[f32; 4]]) {
    let pixels = row.as_chunks::<3>().0;
    for (acc, xs) in row_accum.iter_mut().zip(x_spans) {
        let start = xs.start as usize;
        let end = xs.end as usize;
        let first = pixels[start];
        let mut r = first[0] as f32 * xs.first_w;
        let mut g = first[1] as f32 * xs.first_w;
        let mut b = first[2] as f32 * xs.first_w;
        let mut w_sum = xs.first_w;
        if end > start + 1 {
            let mid_end = end - 1;
            if mid_end > start + 1 {
                let (mut mr, mut mg, mut mb) = (0u32, 0u32, 0u32);
                for px in &pixels[start + 1..mid_end] {
                    mr += px[0] as u32;
                    mg += px[1] as u32;
                    mb += px[2] as u32;
                }
                r += mr as f32;
                g += mg as f32;
                b += mb as f32;
                w_sum += (mid_end - (start + 1)) as f32;
            }
            if xs.last_w > 0.0 {
                let last = pixels[mid_end];
                r += last[0] as f32 * xs.last_w;
                g += last[1] as f32 * xs.last_w;
                b += last[2] as f32 * xs.last_w;
                w_sum += xs.last_w;
            }
        }
        acc[0] += r * wy;
        acc[1] += g * wy;
        acc[2] += b * wy;
        acc[3] += 255.0 * w_sum * wy;
    }
}

fn upscale_bilinear_rgba8(
    img: &DynamicImage,
    src_w: u32,
    src_h: u32,
    out_w: u32,
    out_h: u32,
) -> Vec<u8> {
    let mut out = vec![0u8; (out_w as usize) * (out_h as usize) * 4];
    let scale_x = src_w as f32 / out_w as f32;
    let scale_y = src_h as f32 / out_h as f32;
    let x_map: Vec<(usize, usize, f32)> = (0..out_w)
        .map(|ox| {
            let fx = ((ox as f32 + 0.5) * scale_x - 0.5).clamp(0.0, (src_w - 1) as f32);
            let x0 = fx.floor() as u32;
            let x1 = (x0 + 1).min(src_w - 1);
            (x0 as usize, x1 as usize, fx - x0 as f32)
        })
        .collect();
    let dst_stride = out_w as usize * 4;
    match img {
        DynamicImage::ImageRgba8(buf) => {
            let src = buf.as_raw().as_chunks::<4>().0;
            let sw = src_w as usize;
            for oy in 0..out_h {
                let fy = ((oy as f32 + 0.5) * scale_y - 0.5).clamp(0.0, (src_h - 1) as f32);
                let y0 = fy.floor() as usize;
                let y1 = (y0 + 1).min(src_h as usize - 1);
                let ty = fy - y0 as f32;
                let r0 = &src[y0 * sw..(y0 + 1) * sw];
                let r1 = &src[y1 * sw..(y1 + 1) * sw];
                let dst = &mut out[oy as usize * dst_stride..(oy as usize + 1) * dst_stride];
                for (px, &(x0, x1, tx)) in dst.as_chunks_mut::<4>().0.iter_mut().zip(&x_map) {
                    let (c00, c10, c01, c11) = (r0[x0], r0[x1], r1[x0], r1[x1]);
                    for ch in 0..4 {
                        let a = c00[ch] as f32;
                        let b = c10[ch] as f32;
                        let c = c01[ch] as f32;
                        let d = c11[ch] as f32;
                        let top = a + (b - a) * tx;
                        let bot = c + (d - c) * tx;
                        px[ch] = (top + (bot - top) * ty).round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
        DynamicImage::ImageRgb8(buf) => {
            let src = buf.as_raw().as_chunks::<3>().0;
            let sw = src_w as usize;
            for oy in 0..out_h {
                let fy = ((oy as f32 + 0.5) * scale_y - 0.5).clamp(0.0, (src_h - 1) as f32);
                let y0 = fy.floor() as usize;
                let y1 = (y0 + 1).min(src_h as usize - 1);
                let ty = fy - y0 as f32;
                let r0 = &src[y0 * sw..(y0 + 1) * sw];
                let r1 = &src[y1 * sw..(y1 + 1) * sw];
                let dst = &mut out[oy as usize * dst_stride..(oy as usize + 1) * dst_stride];
                for (px, &(x0, x1, tx)) in dst.as_chunks_mut::<4>().0.iter_mut().zip(&x_map) {
                    let (c00, c10, c01, c11) = (r0[x0], r0[x1], r1[x0], r1[x1]);
                    for ch in 0..3 {
                        let a = c00[ch] as f32;
                        let b = c10[ch] as f32;
                        let c = c01[ch] as f32;
                        let d = c11[ch] as f32;
                        let top = a + (b - a) * tx;
                        let bot = c + (d - c) * tx;
                        px[ch] = (top + (bot - top) * ty).round().clamp(0.0, 255.0) as u8;
                    }
                    px[3] = 255;
                }
            }
        }
        _ => {
            for oy in 0..out_h {
                let fy = ((oy as f32 + 0.5) * scale_y - 0.5).clamp(0.0, (src_h - 1) as f32);
                let y0 = fy.floor() as u32;
                let y1 = (y0 + 1).min(src_h - 1);
                let ty = fy - y0 as f32;
                let dst = &mut out[oy as usize * dst_stride..(oy as usize + 1) * dst_stride];
                for (px, &(x0, x1, tx)) in dst.as_chunks_mut::<4>().0.iter_mut().zip(&x_map) {
                    let c00 = sample_rgba(img, x0 as u32, y0);
                    let c10 = sample_rgba(img, x1 as u32, y0);
                    let c01 = sample_rgba(img, x0 as u32, y1);
                    let c11 = sample_rgba(img, x1 as u32, y1);
                    for ch in 0..4 {
                        let top = c00[ch] + (c10[ch] - c00[ch]) * tx;
                        let bot = c01[ch] + (c11[ch] - c01[ch]) * tx;
                        px[ch] = (top + (bot - top) * ty).round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
    }
    out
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
