use std::error::Error;
use std::fmt::Write;
use std::fs::{self, File};
use std::path::{Path, PathBuf};

#[path = "../../fixtures/epub.rs"]
mod epub;
#[path = "../../fixtures/images.rs"]
mod images;
use epub::{CONTAINER, write_archive};
use images::{VECTOR_SVG, make_png};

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
    for line in include_str!("../../fixtures/mixed.txt").lines().skip(1) {
        if !line.is_empty() {
            let text = line
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            write!(body, "<p>{text}</p>").unwrap();
        }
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
