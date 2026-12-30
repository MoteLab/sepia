use super::*;
use png::{BitDepth, ColorType, Encoder};

fn png_bytes(width: u32, height: u32, color: ColorType, depth: BitDepth, data: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = Encoder::new(&mut bytes, width, height);
    encoder.set_color(color);
    encoder.set_depth(depth);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(data)
        .unwrap();
    bytes
}

fn resize(bytes: &[u8], size: (u32, u32)) -> DecodedImage {
    ImageDecoder::default()
        .for_page()
        .decode_raster(bytes, size, size)
        .unwrap()
}

#[test]
fn jpeg_scanlines_match_full_frame_color_conversion() {
    use image::codecs::jpeg::JpegEncoder;
    use image::{ExtendedColorType, ImageEncoder};

    let compare = |bytes: &[u8], target| {
        let full = image::load_from_memory(bytes).unwrap();
        let resized = resize(bytes, target);
        let expected = resample::into_display(full, (resized.width, resized.height)).unwrap();
        assert_eq!(resized.rgba, expected);
    };
    for color in [ExtendedColorType::L8, ExtendedColorType::Rgb8] {
        let mut bytes = Vec::new();
        let mut encoder = JpegEncoder::new(&mut bytes);
        // Exercise multi-segment ICC metadata, including a partial final segment.
        encoder.set_icc_profile(vec![127; 70_000]).unwrap();
        let data: Vec<_> = (0..67 * 35 * usize::from(color.channel_count()))
            .map(|i| (i * 37) as u8)
            .collect();
        encoder.encode(&data, 67, 35, color).unwrap();
        compare(&bytes, (9, 7));
    }

    // The image encoder only writes grayscale and RGB. This 2x1 Adobe CMYK
    // fixture is a magenta and a dark cyan pixel encoded by libjpeg at Q80.
    let cmyk = [
        255, 216, 255, 238, 0, 14, 65, 100, 111, 98, 101, 0, 100, 0, 0, 0, 0, 0, 255, 219, 0, 67,
        0, 6, 4, 5, 6, 5, 4, 6, 6, 5, 6, 7, 7, 6, 8, 10, 16, 10, 10, 9, 9, 10, 20, 14, 15, 12, 16,
        23, 20, 24, 24, 23, 20, 22, 22, 26, 29, 37, 31, 26, 27, 35, 28, 22, 22, 32, 44, 32, 35, 38,
        39, 41, 42, 41, 25, 31, 45, 48, 45, 40, 48, 37, 40, 41, 40, 255, 192, 0, 20, 8, 0, 1, 0, 2,
        4, 67, 17, 0, 77, 17, 0, 89, 17, 0, 75, 17, 0, 255, 196, 0, 21, 0, 1, 1, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 7, 8, 255, 196, 0, 32, 16, 0, 1, 2, 5, 5, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 2, 4, 6, 7, 55, 117, 179, 1, 5, 53, 115, 178, 255, 218, 0, 14, 4, 67, 0, 77, 0,
        89, 0, 75, 0, 0, 63, 0, 159, 230, 197, 83, 140, 175, 79, 115, 172, 127, 148, 244, 178, 13,
        178, 178, 192, 130, 169, 23, 247, 110, 85, 239, 114, 253, 106, 127, 255, 217,
    ];
    compare(&cmyk, (1, 1));
}

#[test]
fn reduced_jpegs_enforce_source_budget_and_require_complete_scanlines() {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut bytes)
        .encode(
            &vec![41; 1_000_000],
            1000,
            1000,
            image::ExtendedColorType::L8,
        )
        .unwrap();
    let size = (7, 7);
    let decoder = ImageDecoder::default();
    let mut large = false;
    let (image, opaque) = decoder
        .decode_raster_with_hook(&bytes, size, size, || large = true)
        .unwrap();
    assert!(large && opaque);
    assert_eq!((image.width, image.height), size);
    let limited = ImageDecoder {
        max_pixels: 999_999,
        ..decoder
    };
    assert!(matches!(
        limited.decode_raster(&bytes, size, size),
        Err(ImageError::TooManyPixels { .. })
    ));
    let truncated = &bytes[..bytes.len() / 2];
    assert!(decoder.decode_raster(truncated, size, size).is_err());
}

#[test]
fn invisible_rgb_cannot_tint_downscaled_or_interpolated_pixels() {
    for hidden in [[255, 0, 0, 0], [0, 255, 0, 0], [0, 0, 255, 0]] {
        let blue = [0, 0, 255, 255];
        let bytes = png_bytes(
            2,
            2,
            ColorType::Rgba,
            BitDepth::Eight,
            &[hidden, blue, blue, hidden].concat(),
        );
        let small = resize(&bytes, (1, 1));
        assert_eq!(&*small.rgba, &[0, 0, 255, 128]);
        let large = resize(&bytes, (3, 3));
        assert_eq!(&large.rgba[16..20], &[0, 0, 255, 128]);
        assert_eq!(&large.rgba[..4], &[0, 0, 0, 0]);
    }
}

#[test]
fn partial_alpha_uses_coverage_for_color_and_area_for_opacity() {
    let bytes = png_bytes(
        2,
        1,
        ColorType::Rgba,
        BitDepth::Eight,
        &[255, 0, 0, 64, 0, 0, 255, 128],
    );
    assert_eq!(&*resize(&bytes, (1, 1)).rgba, &[85, 0, 170, 96]);
    assert_eq!(&resize(&bytes, (3, 2)).rgba[4..8], &[85, 0, 170, 96]);
}

#[test]
fn gray_alpha_and_sixteen_bit_sources_respect_coverage() {
    let gray = png_bytes(
        2,
        1,
        ColorType::GrayscaleAlpha,
        BitDepth::Eight,
        &[0, 0, 213, 255],
    );
    let gray16 = png_bytes(
        2,
        1,
        ColorType::GrayscaleAlpha,
        BitDepth::Sixteen,
        &[0, 0, 0, 0, 213, 213, 255, 255],
    );
    for bytes in [gray, gray16] {
        assert_eq!(&*resize(&bytes, (1, 1)).rgba, &[213, 213, 213, 128]);
        assert_eq!(&resize(&bytes, (3, 2)).rgba[4..8], &[213, 213, 213, 128]);
    }
}

#[test]
fn fractional_coverage_uses_each_source_row_once() {
    // Three columns, five rows, downsampled to 2x3. Both axes have shared
    // source pixels, and the first two source rows are identical.
    let mut data = Vec::new();
    for y in [0, 0, 50, 100, 150] {
        for x in [0, 90, 180] {
            data.extend_from_slice(&[x, y, 12, 255]);
        }
    }
    let expected = [
        [30, 0, 12, 255],
        [150, 0, 12, 255],
        [30, 50, 12, 255],
        [150, 50, 12, 255],
        [30, 130, 12, 255],
        [150, 130, 12, 255],
    ];
    let rgba = png_bytes(3, 5, ColorType::Rgba, BitDepth::Eight, &data);
    let rgb = png_bytes(
        3,
        5,
        ColorType::Rgb,
        BitDepth::Eight,
        &data
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| &p[..3])
            .copied()
            .collect::<Vec<_>>(),
    );
    for bytes in [rgba, rgb] {
        let scaled = resize(&bytes, (2, 3));
        assert_eq!((scaled.width, scaled.height), (2, 3));
        assert_eq!(scaled.rgba.as_chunks::<4>().0, expected);
    }
}

#[test]
fn png_palette_transparency_expands_before_filtering() {
    let mut bytes = Vec::new();
    let mut encoder = Encoder::new(&mut bytes, 2, 1);
    encoder.set_color(ColorType::Indexed);
    encoder.set_depth(BitDepth::One);
    encoder.set_palette(&[255, 0, 0, 0, 0, 255]);
    encoder.set_trns(&[0, 255]);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&[0b01000000])
        .unwrap();
    assert_eq!(&*resize(&bytes, (1, 1)).rgba, &[0, 0, 255, 128]);
}

#[test]
fn image_decoder_assembles_interlaced_and_animated_png_frames() {
    // Two solid pixels in separate Adam7 passes, ordered blue, red.
    let interlaced = [
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 2, 8, 6,
        0, 0, 1, 238, 134, 134, 177, 0, 0, 0, 17, 73, 68, 65, 84, 120, 1, 99, 96, 96, 248, 255,
        159, 225, 63, 144, 4, 0, 17, 248, 3, 253, 90, 165, 67, 197, 0, 0, 0, 0, 73, 69, 78, 68,
        174, 66, 96, 130,
    ];
    let mut animated = Vec::new();
    {
        let mut encoder = Encoder::new(&mut animated, 1, 2);
        encoder.set_color(ColorType::Rgba);
        encoder.set_depth(BitDepth::Eight);
        encoder.set_animated(2, 0).unwrap();
        let mut writer = encoder.write_header().unwrap();
        writer
            .write_image_data(&[0, 0, 255, 255, 255, 0, 0, 255])
            .unwrap();
        writer
            .write_image_data(&[1, 2, 3, 255, 4, 5, 6, 255])
            .unwrap();
    }
    for bytes in [interlaced.as_slice(), animated.as_slice()] {
        assert_eq!(&*resize(bytes, (1, 1)).rgba, &[128, 0, 128, 255]);
    }
}

#[test]
fn png_scanline_decoder_does_not_accept_truncated_or_corrupt_data() {
    let mut bytes = png_bytes(
        12,
        7,
        ColorType::Rgba,
        BitDepth::Eight,
        &[64, 33, 2, 255].repeat(12 * 7),
    );
    let decoder = ImageDecoder::default();
    for n in [1, 12, 20] {
        let truncated = &bytes[..bytes.len() - n];
        assert!(decoder.decode_raster(truncated, (2, 2), (2, 2)).is_err());
    }
    let crc = bytes.len() - 13;
    bytes[crc] ^= 1;
    assert!(decoder.decode_raster(&bytes, (2, 2), (2, 2)).is_err());
}

#[test]
fn streaming_downscale_enforces_both_axis_and_book_limits() {
    let wide = png_bytes(32769, 1, ColorType::Grayscale, BitDepth::Eight, &[0; 32769]);
    let decoder = ImageDecoder::default();
    assert!(decoder.decode_raster(&wide, (3, 1), (3, 1)).is_err());
    let thin = png_bytes(
        1,
        32768,
        ColorType::Grayscale,
        BitDepth::Eight,
        &[42; 32768],
    );
    assert_eq!(&*resize(&thin, (1, 1)).rgba, &[42, 42, 42, 255]);
    let book = ImageDecoder {
        max_pixels: 32_767,
        ..decoder
    };
    assert!(matches!(
        book.decode_raster(&thin, (1, 1), (1, 1)),
        Err(ImageError::TooManyPixels { .. })
    ));
}

#[test]
fn natural_size_png_preserves_unassociated_and_grayscale_channels() {
    for (color, data, expected) in [
        (
            ColorType::Rgba,
            vec![1, 2, 3, 0, 5, 7, 11, 255],
            [1, 2, 3, 0, 5, 7, 11, 255],
        ),
        (
            ColorType::Rgb,
            vec![1, 2, 3, 5, 7, 11],
            [1, 2, 3, 255, 5, 7, 11, 255],
        ),
        (
            ColorType::Grayscale,
            vec![1, 11],
            [1, 1, 1, 255, 11, 11, 11, 255],
        ),
        (
            ColorType::GrayscaleAlpha,
            vec![1, 0, 11, 255],
            [1, 1, 1, 0, 11, 11, 11, 255],
        ),
    ] {
        let bytes = png_bytes(2, 1, color, BitDepth::Eight, &data);
        assert_eq!(&*resize(&bytes, (2, 1)).rgba, &expected);
        let mut corrupt = bytes;
        let crc = corrupt.len() - 13;
        corrupt[crc] ^= 1;
        assert!(
            ImageDecoder::default()
                .decode_raster(&corrupt, (2, 1), (2, 1))
                .is_err()
        );
    }
}

#[test]
fn transparent_interior_samples_do_not_leak_color_across_scanlines() {
    let red = [255, 0, 0, 255];
    let blue = [0, 0, 255, 255];
    let hidden = [0, 255, 0, 0];
    // The first row is opaque, the second has invisible middle pixels.
    let bytes = png_bytes(
        4,
        2,
        ColorType::Rgba,
        BitDepth::Eight,
        &[red, red, red, red, blue, hidden, hidden, blue].concat(),
    );
    assert_eq!(&*resize(&bytes, (1, 1)).rgba, &[170, 0, 85, 191]);
}
