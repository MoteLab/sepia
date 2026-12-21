//! SEPIA-38: Deterministic headless layout & rasterization visual snapshots.
//!
//! Renders representative CJK, mixed CJK/Latin, and illustrated pages across themes and
//! DPI scales into `target/snapshots/` without opening a GUI window or requiring a display server.

#[path = "../tests/support/epub.rs"]
mod epub;
#[path = "../tests/support/images.rs"]
mod images;

use std::error::Error;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Cursor;
use std::path::Path;

use sepia_core::{BookId, BookSource, ChapterDoc, ThemeKind, TypographyConfig};
use sepia_epub::{EpubBook, ResourceLimits};
use sepia_layout::{LayoutEngine, LayoutParams, discover_font_dir};
use sepia_render::PageRenderer;

const CJK_NOVEL_SAMPLE: &str = "\
第一章　秋夜读书

窗外起风了，梧桐叶贴着青砖墙一路翻滚过去，发出沙沙的声响。案头那盏老旧的台灯微微偏着头，把暖黄色的光圈洒在摊开的书页上——纸面略微泛黄，墨迹清晰而不刺眼，连行尾的句号都像是轻轻按进纤维里的。

“你瞧，真正耐读的版面从来不喧宾夺主。”老先生合上书脊，指节在封面上轻叩了两下，“字距太紧则局促，行距太疏则涣散；标点若孤零零落到下一行开头，读到兴头处便像忽然踩空了一级台阶。”

我点点头，又翻回前几页细看。长段落里有顿号、分号、破折号、省略号，还有嵌套的双引号与书名号：《东京梦华录》《陶庵梦忆》《浮生六记》……每一行收束得都极从容，既没有被生硬裁断的半行字，也没有突兀的留白。";

const MIXED_TECH_SAMPLE: &str = "\
Sepia 排版渲染管线验证

在 Rust 生态中构建零 GPU 依赖的桌面阅读器，核心链路为：CPUI 窗口宿主 → Parley 文本塑形（Text Shaping）→ Swash 灰度光栅化 → RGBA Bitmap 1:1 物理像素呈现。

当一句话里同时出现“中文引号”、（全角括号）、《书名号》、英文缩写（EPUB 3.3、UTF-8、DPI 125%/150%）、标识符 `ReadingAnchor::from_byte_index` 与破折号——例如“这是一段测试文本”——排版引擎需保证行首禁则与中西文微距准确对齐。

Unicode 大小写折叠测试：İstanbul、Straße、café 与“饕餮、氤氲、踽踽、龘”均在统一规范化正文上保持稳定 UTF-8 字节坐标。";

fn save_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), Box<dyn Error>> {
    let file = File::create(path)?;
    let mut encoder = png::Encoder::new(file, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(rgba)?;
    Ok(())
}

fn inked_pixels(rgba: &[u8], bg: [u8; 4]) -> usize {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .filter(|px| **px != bg)
        .count()
}

fn main() -> Result<(), Box<dyn Error>> {
    let out_dir = Path::new("target/snapshots");
    fs::create_dir_all(out_dir)?;

    let font_dir = discover_font_dir().ok_or("missing assets/fonts directory")?;
    let mut engine = LayoutEngine::new(Some(&font_dir));
    for family in ["LXGW WenKai GB Screen", "Literata", "JetBrains Mono"] {
        if !engine.has_family(family) {
            return Err(format!("missing bundled Plan A font '{family}'; run git lfs pull").into());
        }
    }

    let mut manifest = String::from("# Sepia Headless Layout Snapshots\n\n");
    let cjk_doc = ChapterDoc::from_plain_text("cjk.xhtml", "秋夜读书", CJK_NOVEL_SAMPLE);
    let mixed_doc = ChapterDoc::from_plain_text("mixed.xhtml", "中英混排", MIXED_TECH_SAMPLE);

    let cases: [(&str, &ChapterDoc, ThemeKind, u32, u32, f32); 4] = [
        (
            "cjk_sepia_100pct.png",
            &cjk_doc,
            ThemeKind::Sepia,
            960,
            720,
            1.0,
        ),
        (
            "mixed_day_150pct.png",
            &mixed_doc,
            ThemeKind::Day,
            1440,
            1080,
            1.5,
        ),
        (
            "mixed_sage_100pct.png",
            &mixed_doc,
            ThemeKind::Sage,
            960,
            720,
            1.0,
        ),
        (
            "mixed_night_200pct.png",
            &mixed_doc,
            ThemeKind::Night,
            1920,
            1440,
            2.0,
        ),
    ];

    let mut renderer = PageRenderer::default();
    for (idx, (file_name, doc, theme, w, h, scale)) in cases.into_iter().enumerate() {
        let params = LayoutParams {
            viewport_width_px: w,
            viewport_height_px: h,
            scale_factor: scale,
            typography: TypographyConfig::default(),
        };
        let layout = engine.layout_chapter(doc, &params);
        let palette = theme.palette();
        let page = renderer.render_page(&layout, 0, palette, idx as u64 + 1, idx as u64 + 1);
        let inked = inked_pixels(&page.rgba, palette.bg);
        if inked < 1_000 {
            return Err(format!("{file_name} rendered too few inked pixels: {inked}").into());
        }
        save_png(
            &out_dir.join(file_name),
            page.width,
            page.height,
            &page.rgba,
        )?;
        writeln!(
            manifest,
            "- `{file_name}`: {}x{} @ {:.0}% ({:?}), pages={}, inked_px={}, layout={}us, render={}us",
            page.width,
            page.height,
            scale * 100.0,
            theme,
            layout.page_count(),
            inked,
            layout.layout_elapsed_us,
            page.render_elapsed_us
        )?;
    }

    // Illustrated EPUB snapshot (raster illustration + caption + optional SVG).
    let fig_png = images::make_png(640, 400, [52, 118, 96, 255])?;
    let opf = r#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
      <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>图文快照</dc:title></metadata>
      <manifest>
        <item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
        <item id="fig" href="fig.png" media-type="image/png"/>
        <item id="vec" href="cover.svg" media-type="image/svg+xml" properties="cover-image"/>
      </manifest>
      <spine><itemref idref="c1"/></spine>
    </package>"#;
    let xhtml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
      <h1>图文混排快照</h1>
      <p>正文段落与居中插图及图注在同一版心内排布，检验图片等比缩放与文字留白。</p>
      <figure><img src="fig.png" alt="插图"/><figcaption>图 1：无头排版插图验证</figcaption></figure>
    </body></html>"#;
    let bytes = epub::write_archive(
        Cursor::new(Vec::new()),
        &[
            ("META-INF/container.xml", epub::CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/ch1.xhtml", xhtml.as_bytes()),
            ("OEBPS/fig.png", &fig_png),
            ("OEBPS/cover.svg", images::VECTOR_SVG.as_bytes()),
        ],
    )?
    .into_inner();
    let book = EpubBook::from_bytes(bytes, ResourceLimits::default())?;
    let decoder = renderer.set_book(BookId(99), &book);
    let chapter = book.load_chapter(0)?;
    let params = LayoutParams {
        viewport_width_px: 960,
        viewport_height_px: 720,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let mut sizer = |img: &sepia_core::ImageBlockData| {
        book.load_resource(&img.resource_key)
            .ok()
            .and_then(|r| decoder.probe_dimensions(&r.bytes, img.is_svg).ok())
    };
    let layout = engine.layout_chapter_with_images(&chapter, &params, &mut sizer);
    let mut loader = |k: &str| book.load_resource(k).ok().map(|r| r.bytes);
    let palette = ThemeKind::Sepia.palette();
    let page = renderer.render_page_with_resources(&layout, 0, palette, 10, 10, Some(&mut loader));
    let inked = inked_pixels(&page.rgba, palette.bg);
    if inked < 10_000 {
        return Err(format!("illustrated snapshot rendered too few inked pixels: {inked}").into());
    }
    save_png(
        &out_dir.join("illustrated_sepia_100pct.png"),
        page.width,
        page.height,
        &page.rgba,
    )?;
    writeln!(
        manifest,
        "- `illustrated_sepia_100pct.png`: {}x{} @ 100% (Sepia), pages={}, inked_px={}, layout={}us, render={}us",
        page.width,
        page.height,
        layout.page_count(),
        inked,
        layout.layout_elapsed_us,
        page.render_elapsed_us
    )?;

    fs::write(out_dir.join("manifest.txt"), &manifest)?;
    print!("{manifest}");
    Ok(())
}
