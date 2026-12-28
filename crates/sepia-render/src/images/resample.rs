//! Area filtering for reductions and bilinear interpolation for enlargements.
//! Both work in premultiplied alpha. The final buffer uses straight RGBA8.

use std::io::Cursor;
use std::sync::Arc;

use image::{DynamicImage, GenericImageView};

use super::{ImageError, MAX_DECODE_BYTES, decode_error};

/// Use the same decoder and color conversion as image, but keep sequential
/// JPEGs in scanline order. Progressive images need a coefficient buffer and
/// lossless JPEGs do not support converted scanline output.
pub(super) fn decode_jpeg(
    bytes: &[u8],
    source: (u32, u32),
    output: (u32, u32),
) -> Result<Option<Arc<[u8]>>, ImageError> {
    use zune_jpeg::zune_core::{
        bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions,
    };
    use zune_jpeg::{JpegDecoder, ScanlineReadStatus, ScanlineStatus};

    let options = DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(source.0 as usize)
        .set_max_height(source.1 as usize);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), options);
    decoder.decode_headers().map_err(decode_error)?;
    if !decoder
        .info()
        .is_some_and(|info| info.sof.is_sequential_dct())
    {
        return Ok(None);
    }
    let color = match decoder.input_colorspace() {
        Some(space @ (ColorSpace::Luma | ColorSpace::LumaA | ColorSpace::RGBA)) => space,
        _ => ColorSpace::RGB,
    };
    decoder.set_options(options.jpeg_set_out_colorspace(color));
    if decoder
        .output_buffer_size()
        .is_none_or(|n| n as u64 > MAX_DECODE_BYTES)
    {
        return Err(decode_error("JPEG exceeds decode budget"));
    }
    let mut rows = decoder.scanline_output();
    let stride = source.0 as usize * color.num_components();
    let mut row = vec![0; stride];
    let rgba = downscale(source, output, |_, spans, filtered| {
        let status = rows
            .read_scanlines(&mut row, stride)
            .map_err(decode_error)?;
        if !matches!(status, ScanlineReadStatus::RowsProcessed { rows: 1 }) {
            return Err(decode_error("missing JPEG scanline"));
        }
        Ok(filter_bytes(&row, color.num_components(), spans, filtered))
    })?;
    if !matches!(
        rows.finish().map_err(decode_error)?,
        ScanlineStatus::Complete
    ) {
        return Err(decode_error("incomplete JPEG stream"));
    }
    Ok(Some(rgba))
}

/// Noninterlaced 8-bit PNGs (including palettes and tRNS after expansion)
/// expose complete scanlines. Let image handle Adam7 passes, APNG and 16-bit
/// channels, which need its frame assembly or native-endian conversion.
pub(super) fn decode_png(
    mut decoder: png::Decoder<Cursor<&[u8]>>,
    output: (u32, u32),
) -> Result<Option<Arc<[u8]>>, ImageError> {
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info().map_err(decode_error)?;
    let info = reader.info();
    let (color, depth) = reader.output_color_type();
    if info.interlaced || info.animation_control.is_some() || depth != png::BitDepth::Eight {
        return Ok(None);
    }

    let source = info.size();
    if source == output {
        let mut rgba = display_buffer(output);
        let dest = Arc::get_mut(&mut rgba).expect("new display buffer");
        if color == png::ColorType::Rgba {
            reader.next_frame(dest).map_err(decode_error)?;
        } else {
            for row in dest.chunks_exact_mut(output.0 as usize * 4) {
                let src = reader
                    .next_row()
                    .map_err(decode_error)?
                    .ok_or_else(|| decode_error("missing PNG scanline"))?;
                for (pixel, bytes) in row
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(src.data().chunks_exact(color.samples()))
                {
                    *pixel = expand(bytes);
                }
            }
        }
        reader.finish().map_err(decode_error)?;
        return Ok(Some(rgba));
    }
    let stride = source.0 as usize * color.samples();
    let mut previous = vec![0; stride];
    let mut row = vec![0; stride];
    let mut opaque = true;
    let rgba = downscale(source, output, |y, spans, filtered| {
        reader
            .read_row(&mut row)
            .map_err(decode_error)?
            .ok_or_else(|| decode_error("missing PNG scanline"))?;
        // Adjacent scanlines in illustrations often repeat. Reuse the last
        // horizontal projection only when every input byte matches.
        if y == 0 || previous != row {
            opaque = filter_bytes(&row, color.samples(), spans, filtered);
            std::mem::swap(&mut row, &mut previous);
        }
        Ok(opaque)
    })?;
    // Reading the last row does not finish IDAT or validate all trailing chunks.
    if reader.read_row(&mut row).map_err(decode_error)?.is_some() {
        return Err(decode_error("extra PNG scanline"));
    }
    reader.finish().map_err(decode_error)?;
    Ok(Some(rgba))
}

pub(super) fn into_display(img: DynamicImage, output: (u32, u32)) -> Result<Arc<[u8]>, ImageError> {
    let source = img.dimensions();
    if output == source {
        return Ok(Arc::from(img.into_rgba8().into_raw()));
    }
    if output.0 > source.0 || output.1 > source.1 {
        return Ok(upscale(&img, output));
    }
    let channels = img.color().channel_count() as usize;
    let stride = source.0 as usize * channels;
    let mut converted = Vec::new();
    downscale(source, output, |y, spans, filtered| {
        let (row, channels) = if usize::from(img.color().bytes_per_pixel()) == channels {
            let start = y as usize * stride;
            (&img.as_bytes()[start..start + stride], channels)
        } else {
            converted.clear();
            converted.extend((0..source.0).map(|x| img.get_pixel(x, y).0));
            (converted.as_flattened(), 4)
        };
        Ok(filter_bytes(row, channels, spans, filtered))
    })
}

// A fresh Arc can be filled in place. Converting an already filled Vec to
// Arc would allocate and copy a second display-sized buffer.
fn display_buffer((width, height): (u32, u32)) -> Arc<[u8]> {
    std::iter::repeat_n(0, width as usize * height as usize * 4).collect()
}

#[inline]
fn premultiply([r, g, b, a]: [u8; 4]) -> [f32; 4] {
    let coverage = f32::from(a) / 255.0;
    [
        f32::from(r) * coverage,
        f32::from(g) * coverage,
        f32::from(b) * coverage,
        f32::from(a),
    ]
}

#[inline]
fn straight([r, g, b, a]: [f32; 4], normalization: f32) -> [u8; 4] {
    let alpha = (a * normalization).round() as u8;
    if alpha == 0 {
        return [0; 4];
    }
    let scale = 255.0 / a;
    [
        (r * scale).round() as u8,
        (g * scale).round() as u8,
        (b * scale).round() as u8,
        alpha,
    ]
}

struct Span {
    start: u32,
    end: u32,
    first: f32,
    last: f32,
}

fn spans(src: u32, dst: u32) -> impl Iterator<Item = Span> {
    let scale = src as f32 / dst as f32;
    (0..dst).map(move |i| {
        let left = i as f32 * scale;
        let right = ((i + 1) as f32 * scale).min(src as f32);
        let start = (left.floor() as u32).min(src - 1);
        let end = (right.ceil() as u32).clamp(start + 1, src);
        Span {
            start,
            end,
            first: right.min((start + 1) as f32) - left,
            last: right - (end - 1) as f32,
        }
    })
}

/// Source rows are consumed in order, exactly once. A row can straddle
/// two output rows, so retain its horizontal projection until we advance.
fn downscale(
    source: (u32, u32),
    output: (u32, u32),
    mut read: impl FnMut(u32, &[Span], &mut [[f32; 4]]) -> Result<bool, ImageError>,
) -> Result<Arc<[u8]>, ImageError> {
    let x_spans: Vec<_> = spans(source.0, output.0).collect();
    let inv_area = (output.0 as f32 * output.1 as f32) / (source.0 as f32 * source.1 as f32);
    let mut filtered = vec![[0.0; 4]; output.0 as usize];
    let mut accum = vec![[0.0; 4]; output.0 as usize];
    let mut rgba = display_buffer(output);
    let rows = Arc::get_mut(&mut rgba)
        .expect("new display buffer")
        .chunks_exact_mut(output.0 as usize * 4);
    let mut current = None;
    let mut row_opaque = false;
    for (dst, ys) in rows.zip(spans(source.1, output.1)) {
        accum.fill([0.0; 4]);
        let mut opaque = true;
        for y in ys.start..ys.end {
            if current != Some(y) {
                row_opaque = read(y, &x_spans, &mut filtered)?;
                current = Some(y);
            }
            opaque &= row_opaque;
            let weight = if y == ys.start {
                ys.first
            } else if y + 1 == ys.end {
                ys.last
            } else {
                1.0
            };
            for (acc, color) in accum.iter_mut().zip(&filtered) {
                for c in 0..4 {
                    acc[c] += color[c] * weight;
                }
            }
        }
        let pixels = dst.as_chunks_mut::<4>().0;
        if opaque {
            for (pixel, &[r, g, b, _]) in pixels.iter_mut().zip(&accum) {
                *pixel = [
                    (r * inv_area).round() as u8,
                    (g * inv_area).round() as u8,
                    (b * inv_area).round() as u8,
                    255,
                ];
            }
        } else {
            for (pixel, &color) in pixels.iter_mut().zip(&accum) {
                *pixel = straight(color, inv_area);
            }
        }
    }
    Ok(rgba)
}

#[inline]
fn expand(pixel: &[u8]) -> [u8; 4] {
    match *pixel {
        [v] => [v, v, v, 255],
        [v, a] => [v, v, v, a],
        [r, g, b] => [r, g, b, 255],
        [r, g, b, a] => [r, g, b, a],
        _ => unreachable!("grayscale or RGB, with optional alpha"),
    }
}

fn filter_bytes(row: &[u8], channels: usize, spans: &[Span], filtered: &mut [[f32; 4]]) -> bool {
    match channels {
        1 => filter_pixels::<1, true>(row, spans, filtered),
        2 => filter_pixels::<2, false>(row, spans, filtered),
        3 => filter_pixels::<3, true>(row, spans, filtered),
        4 if row.as_chunks::<4>().0.iter().fold(255, |a, p| a & p[3]) == 255 => {
            filter_pixels::<4, true>(row, spans, filtered)
        }
        4 => filter_pixels::<4, false>(row, spans, filtered),
        _ => unreachable!("grayscale or RGB, with optional alpha"),
    }
}

fn filter_pixels<const N: usize, const OPAQUE: bool>(
    row: &[u8],
    spans: &[Span],
    filtered: &mut [[f32; 4]],
) -> bool {
    let pixels = row.as_chunks::<N>().0;
    let sample = |p: [u8; N]| {
        if OPAQUE {
            expand(&p).map(f32::from)
        } else {
            premultiply(expand(&p))
        }
    };
    for (out, span) in filtered.iter_mut().zip(spans) {
        let src = &pixels[span.start as usize..span.end as usize];
        let mut sum = sample(src[0]).map(|v| v * span.first);
        // Preserve the original rounding for opaque channels. A row has
        // at most 32768 pixels, so the premultiplied sums fit in u32.
        if src.len() > 2 {
            let mut middle = [0u32; 4];
            for &pixel in &src[1..src.len() - 1] {
                let [r, g, b, a] = expand(&pixel).map(u32::from);
                let weight = if OPAQUE { 1 } else { a };
                middle[0] += r * weight;
                middle[1] += g * weight;
                middle[2] += b * weight;
                middle[3] += a;
            }
            for c in 0..3 {
                sum[c] += if OPAQUE {
                    middle[c] as f32
                } else {
                    middle[c] as f32 / 255.0
                };
            }
            sum[3] += middle[3] as f32;
        }
        if src.len() > 1 {
            let last = sample(src[src.len() - 1]);
            for c in 0..4 {
                sum[c] += last[c] * span.last;
            }
        }
        *out = sum;
    }
    OPAQUE
}

fn positions(src: u32, dst: u32) -> impl Iterator<Item = (u32, u32, f32)> {
    let scale = src as f32 / dst as f32;
    (0..dst).map(move |x| {
        let f = ((x as f32 + 0.5) * scale - 0.5).clamp(0.0, (src - 1) as f32);
        let first = f.floor() as u32;
        (first, (first + 1).min(src - 1), f - first as f32)
    })
}

#[inline]
fn lerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    std::array::from_fn(|ch| a[ch] + (b[ch] - a[ch]) * t)
}

fn upscale(img: &DynamicImage, output: (u32, u32)) -> Arc<[u8]> {
    let mut rgba = display_buffer(output);
    let rows = Arc::get_mut(&mut rgba)
        .expect("new display buffer")
        .chunks_exact_mut(output.0 as usize * 4);
    let x_map: Vec<_> = positions(img.width(), output.0).collect();
    // Each source row is horizontally enlarged once, then shared across
    // adjacent output rows in the vertical pass.
    let mut top = vec![[0.0; 4]; output.0 as usize];
    let mut bottom = vec![[0.0; 4]; output.0 as usize];
    let expand = |y: u32, row: &mut [[f32; 4]]| {
        for (dst, &(x0, x1, tx)) in row.iter_mut().zip(&x_map) {
            *dst = lerp(
                premultiply(img.get_pixel(x0, y).0),
                premultiply(img.get_pixel(x1, y).0),
                tx,
            );
        }
    };
    let mut current = 0;
    expand(0, &mut top);
    expand(1.min(img.height() - 1), &mut bottom);
    for (dst, (y0, y1, ty)) in rows.zip(positions(img.height(), output.1)) {
        if current != y0 {
            std::mem::swap(&mut top, &mut bottom);
            current = y0;
            if y0 != y1 {
                expand(y1, &mut bottom);
            }
        }
        for ((px, &a), &b) in dst.as_chunks_mut::<4>().0.iter_mut().zip(&top).zip(&bottom) {
            let color = lerp(a, b, ty);
            *px = if color[3] == 255.0 {
                color.map(|v| v.round() as u8)
            } else {
                straight(color, 1.0)
            };
        }
    }
    rgba
}
