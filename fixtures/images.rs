use std::io::Write;

pub const VECTOR_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 400"><rect width="300" height="400" fill="#2d5a4c"/><circle cx="150" cy="180" r="80" fill="#e6cfa8"/></svg>"##;

pub fn make_png(w: u32, h: u32, rgba: [u8; 4]) -> Result<Vec<u8>, png::EncodingError> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    let row = rgba.repeat(w as usize);
    let mut stream = writer.stream_writer()?;
    for _ in 0..h {
        stream.write_all(&row)?;
    }
    stream.finish()?;
    writer.finish()?;
    Ok(out)
}
