use std::env;
use std::error::Error;
use std::fs::File;
use std::path::PathBuf;

use image::ExtendedColorType;
use image::codecs::ico::{IcoEncoder, IcoFrame};
use image::imageops::{FilterType, resize};

const ICON: &str = "../../assets/icons/paper-wing-warm-gold.png";

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo:rerun-if-changed={ICON}");
    let out = PathBuf::from(env::var("OUT_DIR")?);
    let source = image::open(ICON)?.into_rgba8();
    resize(&source, 64, 64, FilterType::Lanczos3).save(out.join("window.png"))?;

    if env::var("CARGO_CFG_TARGET_OS")? == "windows" {
        let mut frames = Vec::new();
        for size in [16, 20, 24, 32, 40, 48, 64, 128, 256] {
            let pixels = resize(&source, size, size, FilterType::Lanczos3);
            frames.push(IcoFrame::as_png(
                &pixels,
                size,
                size,
                ExtendedColorType::Rgba8,
            )?);
        }
        let path = out.join("sepia.ico");
        IcoEncoder::new(File::create(&path)?).encode_images(&frames)?;
        winresource::WindowsResource::new()
            .set("ProductName", "Sepia")
            .set("FileDescription", "Sepia")
            .set_icon(path.to_str().ok_or("invalid icon path")?)
            .compile_for("sepia")?;
    }
    Ok(())
}
