use std::error::Error;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};

use zip::result::ZipResult;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipWriter};

const CONTAINER: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;

const VECTOR_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 400"><rect width="300" height="400" fill="#2d5a4c"/><circle cx="150" cy="180" r="80" fill="#e6cfa8"/></svg>"##;

const MIXED_PARAGRAPHS: &[&str] = &[
    "在 Rust 生态中构建零 GPU 依赖的桌面阅读器，核心渲染链路可以拆解为：CPUI 窗口宿主 → Parley 文本塑形（Text Shaping）→ Swash 灰度光栅化 → RGBA Bitmap 1:1 物理像素呈现。这条管线完全绕过了 Chromium / WebView，在 1080p 与 4K（3840×2160）屏幕上都能严控常驻内存预算（目标 ≤ 88 MiB 缓存上限）。",
    "1. 标点与断行边界测试（CJK + Latin）",
    "当一句话里同时出现“中文引号”、（全角括号）、《书名号》、英文缩写（如 EPUB 3.3、UTF-8、DPI 125%/150%）、长标识符 `ReadingAnchor::from_byte_index` 以及破折号——例如“这是一段测试文本”——排版引擎既要保证行首不落入句号、逗号、右括号，又要避免长英文单词撑破栏宽。",
    "2. Unicode 大小写折叠与字节偏移一致性",
    "诸如 “İstanbul”、“Straße”、“café”、“你好 Rust 📚” 等字符串中，UTF-8 字节长度与 Unicode 标量值个数、字素簇（Grapheme Cluster）个数均不相同。因此 Sepia 全链路统一采用规范化文本 `plain_text` 的 UTF-8 `byte_offset`（与 `parley::Cluster::from_byte_index` 对齐），在改变字号、切换主题（Day / Sepia / Sage / Night）或拖拽窗口宽度时，精准恢复到用户原本阅读的那一行。",
    "3. 性能与异步唤醒模型",
    "所有耗时操作（排版、分页、光栅化）都在后台 Worker 线程按优先级执行，完成后封装带 `layout_generation` 与 `paint_generation` 的 `RenderResult`，通过 CPUI 的 `Waker::wake()` 主动唤醒主线程更新画面；快速连翻时，主线程直接丢弃过期版本号的结果，杜绝闪现旧页。",
    "4. 粗体与多字重对比说明",
    "在正文渲染中，标题采用较粗字重与较大字号，正文采用常规字重；同时验证 `18px / 20px / 24px` 切换以及生僻字（如“饕餮、氤氲、踽踽、龘”）自动回退到系统字体后，字形缓存（LRU 8 MiB）能否正确命中且不产生越界或残缺。",
];

fn write_archive<W: Write + Seek>(writer: W, files: &[(&str, &[u8])]) -> ZipResult<W> {
    let mut zip = ZipWriter::new(writer);
    let options = SimpleFileOptions::default().last_modified_time(DateTime::default());
    // EPUB requires the first entry to be an uncompressed mimetype.
    zip.start_file(
        "mimetype",
        options.compression_method(CompressionMethod::Stored),
    )?;
    zip.write_all(b"application/epub+zip")?;
    for (name, data) in files {
        zip.start_file(*name, options)?;
        zip.write_all(data)?;
    }
    zip.finish()
}

fn make_png(w: u32, h: u32, rgba: [u8; 4]) -> Result<Vec<u8>, png::EncodingError> {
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

pub fn generate(dir: &Path) -> Result<Vec<PathBuf>, Box<dyn Error>> {
    fs::create_dir_all(dir)?;
    let toc_cover = make_png(320, 480, [160, 95, 55, 255])?;
    let large_png = make_png(4096, 3072, [48, 120, 96, 255])?;
    Ok(vec![
        write_book(dir, "mixed", &mixed_chapters(), None)?,
        write_book(dir, "spine-1000", &thousand_chapters(), None)?,
        write_book(dir, "equal-2mib", &[large_chapter(&[32])], None)?,
        write_book(
            dir,
            "varied-2mib",
            &[large_chapter(&[1, 63, 35, 52, 7, 45, 21])],
            None,
        )?,
        write_book(
            dir,
            "toc-1000",
            &toc_chapters(),
            Some(Cover::png(&toc_cover)),
        )?,
        write_book(
            dir,
            "large-image",
            &[Chapter::image("cover.png")],
            Some(Cover::png(&large_png)),
        )?,
        write_book(
            dir,
            "vector",
            &[Chapter::image("cover.svg")],
            Some(Cover {
                name: "cover.svg",
                media_type: "image/svg+xml",
                bytes: VECTOR_SVG.as_bytes(),
            }),
        )?,
    ])
}

struct Cover<'a> {
    name: &'static str,
    media_type: &'static str,
    bytes: &'a [u8],
}

impl<'a> Cover<'a> {
    fn png(bytes: &'a [u8]) -> Self {
        Self {
            name: "cover.png",
            media_type: "image/png",
            bytes,
        }
    }
}

#[derive(Default)]
struct Chapter {
    body: String,
    sections: usize,
}

impl Chapter {
    fn image(name: &str) -> Self {
        Self {
            body: format!(r#"<img src="{name}" alt="插图"/>"#),
            sections: 0,
        }
    }
}

fn mixed_chapters() -> Vec<Chapter> {
    let mut body = String::new();
    for line in MIXED_PARAGRAPHS {
        let text = line
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        write!(body, "<p>{text}</p>").unwrap();
    }
    let text = body.repeat(10);
    (1..=8)
        .map(|i| Chapter {
            body: format!("<h1>第 {i} 章</h1>{text}"),
            sections: 0,
        })
        .collect()
}

// Both distributions use the same 32,768 numbered 64-byte sentences. Only the
// paragraph boundaries change. The longest paragraph stays below 4 KiB.
fn large_chapter(lengths: &[usize]) -> Chapter {
    const SENTENCE: &str = " 微风吹过山间的小路，溪水潺潺。A quiet path.";
    const _: () = assert!(SENTENCE.len() + 5 == 64);
    let mut chapter = Chapter::default();
    let mut number = 0;
    for &count in lengths.iter().cycle().take(1024) {
        chapter.body.push_str("<p>");
        for _ in 0..count {
            write!(chapter.body, "{number:05}{SENTENCE}").unwrap();
            number += 1;
        }
        chapter.body.push_str("</p>");
    }
    assert_eq!(number * 64, 2 * 1024 * 1024);
    chapter
}

// Unlike the nested TOC sample, each entry here is a separate XHTML file.
// Extra markup in the first half should disappear from calculated weights.
fn thousand_chapters() -> Vec<Chapter> {
    (0..1000)
        .map(|index| {
            let markup = if index < 500 {
                "<!-- extra markup -->".repeat(20)
            } else {
                String::new()
            };
            Chapter {
                body: format!("{markup}<p>沿溪水溯流而上，远山隐入雾中。</p>"),
                sections: 0,
            }
        })
        .collect()
}

fn toc_chapters() -> Vec<Chapter> {
    (1..=20)
        .map(|i| {
            let mut chapter = Chapter {
                body: format!("<h1>第 {i} 章</h1>"),
                sections: 49,
            };
            for j in 1..=chapter.sections {
                write!(chapter.body, r#"<h2 id="s{j}">第 {i} 章 · 第 {j} 节</h2>"#).unwrap();
                chapter
                    .body
                    .push_str("<p>沿溪水溯流而上，远山隐入雾中。</p>");
            }
            chapter
        })
        .collect()
}

fn write_book(
    dir: &Path,
    name: &str,
    chapters: &[Chapter],
    cover: Option<Cover<'_>>,
) -> Result<PathBuf, Box<dyn Error>> {
    let mut manifest = String::new();
    let mut spine = String::new();
    let mut toc = String::new();
    let mut documents = Vec::new();
    for (index, chapter) in chapters.iter().enumerate() {
        let i = index + 1;
        let href = format!("ch{i}.xhtml");
        write!(
            manifest,
            r#"<item id="ch{i}" href="{href}" media-type="application/xhtml+xml"/>"#
        )?;
        write!(spine, r#"<itemref idref="ch{i}"/>"#)?;
        write!(toc, r#"<li><a href="{href}">第 {i} 章</a>"#)?;
        if chapter.sections > 0 {
            toc.push_str("<ol>");
            for j in 1..=chapter.sections {
                write!(toc, r#"<li><a href="{href}#s{j}">第 {j} 节</a></li>"#)?;
            }
            toc.push_str("</ol>");
        }
        toc.push_str("</li>");
        let html = format!(
            r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>第 {i} 章</title></head><body>{}</body></html>"#,
            chapter.body
        );
        documents.push((format!("OEBPS/{href}"), html));
    }
    let mut files = vec![("META-INF/container.xml", CONTAINER.as_bytes())];
    let cover_path;
    if let Some(image) = cover {
        write!(
            manifest,
            r#"<item id="cover" href="{}" media-type="{}" properties="cover-image"/>"#,
            image.name, image.media_type
        )?;
        cover_path = format!("OEBPS/{}", image.name);
        files.push((&cover_path, image.bytes));
    }
    let opf = format!(
        r#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf" unique-identifier="id">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="id">sepia-{name}</dc:identifier>
    <dc:title>{name}</dc:title>
    <dc:language>zh-CN</dc:language>
    <meta property="dcterms:modified">2026-01-01T00:00:00Z</meta>
  </metadata>
  <manifest>
    <item id="nav" href="toc.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    {manifest}
  </manifest>
  <spine>{spine}</spine>
</package>"#
    );
    let nav = format!(
        r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
  <head><title>目录</title></head>
  <body><nav epub:type="toc"><ol>{toc}</ol></nav></body>
</html>"#
    );
    files.push(("OEBPS/content.opf", opf.as_bytes()));
    files.push(("OEBPS/toc.xhtml", nav.as_bytes()));
    for (path, html) in &documents {
        files.push((path.as_str(), html.as_bytes()));
    }
    let path = dir.join(format!("{name}.epub"));
    write_archive(File::create(&path)?, &files)?;
    Ok(path)
}
