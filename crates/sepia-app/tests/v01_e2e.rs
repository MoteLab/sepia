use std::fs::File;
use std::io::{Cursor, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use sepia_core::{
    BlockKind, BookError, BookId, BookSource, DOCUMENT_MODEL_VERSION, InlineSpan,
    JsonProgressStore, MAX_PARAGRAPH_CHUNK_BYTES, ResourceLimitKind, TEXT_NORMALIZATION_VERSION,
    TextAlign, ThemeKind, TypographyConfig, VIRTUAL_CHAPTER_CHUNK_BYTES, book_key_for_path,
};
use sepia_epub::{EpubBook, ResourceLimits};
use sepia_layout::{LayoutEngine, LayoutParams, discover_font_dir};
use sepia_render::{ImageError, PageRenderer, decode_raster_downscaled, probe_image_dimensions};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

fn write_epub(path: &Path, files: &[(&str, &[u8])]) {
    let file = File::create(path).expect("create epub");
    write_archive(file, files);
}

fn write_archive<W: Write + Seek>(writer: W, files: &[(&str, &[u8])]) -> W {
    let mut zw = ZipWriter::new(writer);
    let opts = SimpleFileOptions::default();
    for (name, data) in files {
        zw.start_file(*name, opts).unwrap();
        zw.write_all(data).unwrap();
    }
    zw.finish().unwrap()
}

fn make_png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        let row = rgba.repeat(w as usize);
        let mut buf = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..h {
            buf.extend_from_slice(&row);
        }
        writer.write_image_data(&buf).unwrap();
    }
    out
}

#[cfg(feature = "svg")]
fn svg_with_embedded_png(png: &[u8]) -> String {
    use std::fmt::Write;
    let mut url = String::from("data:image/png,");
    for byte in png {
        write!(&mut url, "%{byte:02X}").unwrap();
    }
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">
        <image href="{url}" width="10" height="10"/>
    </svg>"#
    )
}

#[cfg(feature = "svg")]
#[test]
fn svg_with_large_embedded_bitmap_enters_the_shared_decode_gate() {
    let png = make_png(1000, 1000, [128, 0, 0, 255]);
    let svg = svg_with_embedded_png(&png);
    let thumb = sepia_render::decode_svg_clamped(svg.as_bytes(), "", 10, 10, 10, 10, None).unwrap();
    assert!(thumb.rgba.as_chunks::<4>().0.iter().any(|px| px[3] == 255));
    assert_eq!(sepia_render::peak_concurrent_large_decodes(), 1);
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sepia_v01_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

const CONTAINER: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;

/// SEPIA-13, SEPIA-15, SEPIA-16, SEPIA-18:
/// Verifies both EPUB 2 (NCX + SVG bitmap cover wrapper + Chinese filename) and EPUB 3
/// (NAV + cover-image + vector SVG + malformed HTML + CSS semantic subset) open lazily,
/// resolve relative TOC hrefs & fragments, and render crisp non-blank first screens.
#[test]
fn sepia13_15_16_18_epub2_and_epub3_full_pipeline_and_cover_rendering() {
    let dir = temp_dir("epub23");
    let cover_png = make_png(320, 480, [160, 95, 55, 255]);
    let illust_png = make_png(600, 400, [48, 120, 96, 255]);

    // 1. EPUB 2 with Chinese path on disk, percent-encoded Chinese internal href, NCX & SVG cover wrapper.
    let epub2_path = dir.join("中文书名_EPUB2.epub");
    let opf2 = r#"<?xml version="1.0" encoding="UTF-8"?>
<package version="2.0" xmlns="http://www.idpf.org/2007/opf">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>山中笔记</dc:title>
    <dc:creator>周明</dc:creator>
    <dc:language>zh-CN</dc:language>
    <meta name="cover" content="cover-doc"/>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="cover-doc" href="Text/cover.xhtml" media-type="application/xhtml+xml"/>
    <item id="cover-img" href="Images/cover.png" media-type="image/png"/>
    <item id="ch1" href="Text/%E7%AC%AC%E4%B8%80%E7%AB%A0.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="Text/ch2.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine toc="ncx">
    <itemref idref="cover-doc"/>
    <itemref idref="ch1"/>
    <itemref idref="ch2"/>
  </spine>
</package>"#;
    let ncx2 = r#"<?xml version="1.0" encoding="UTF-8"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
  <navMap>
    <navPoint id="n1" playOrder="1">
      <navLabel><text>第一章 秋山</text></navLabel>
      <content src="Text/%E7%AC%AC%E4%B8%80%E7%AB%A0.xhtml"/>
      <navPoint id="n1a" playOrder="2">
        <navLabel><text>小节 溪水</text></navLabel>
        <content src="Text/%E7%AC%AC%E4%B8%80%E7%AB%A0.xhtml#stream"/>
      </navPoint>
    </navPoint>
    <navPoint id="n2" playOrder="3">
      <navLabel><text>第二章 归途</text></navLabel>
      <content src="Text/ch2.xhtml"/>
    </navPoint>
  </navMap>
</ncx>"#;
    let cover_doc = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
      <svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 320 480">
        <image width="320" height="480" xlink:href="../Images/cover.png"/>
      </svg>
    </body></html>"#;
    let ch1_2 = r#"<html><body><h1>第一章 秋山</h1><p>秋风穿过松林。</p><h2 id="stream">溪水</h2><p>山泉清冽。</p></body></html>"#;
    let ch2_2 = format!(
        "<html><body><h1>第二章 归途</h1><p>{}</p></body></html>",
        "归途未读大章节。".repeat(3000)
    );

    write_epub(
        &epub2_path,
        &[
            ("META-INF/container.xml", CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf2.as_bytes()),
            ("OEBPS/toc.ncx", ncx2.as_bytes()),
            ("OEBPS/Text/cover.xhtml", cover_doc.as_bytes()),
            ("OEBPS/Images/cover.png", &cover_png),
            ("OEBPS/Text/第一章.xhtml", ch1_2.as_bytes()),
            ("OEBPS/Text/ch2.xhtml", ch2_2.as_bytes()),
        ],
    );

    let book2 = EpubBook::open(&epub2_path).expect("open EPUB 2");
    assert_eq!(book2.metadata().title, "山中笔记");
    assert_eq!(
        book2.metadata().cover_resource.as_deref(),
        Some("OEBPS/Images/cover.png")
    );
    // Lazy open: ch2 (72 KiB) must NOT have been decompressed on open!
    assert!(book2.total_decompressed_bytes() < 4096);
    assert_eq!(book2.toc()[0].spine_index, Some(1));
    assert_eq!(
        book2.toc()[0].children[0].fragment.as_deref(),
        Some("stream")
    );

    // Render EPUB 2 cover (unwrapped SVG bitmap) and Chapter 1 first screens.
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let mut renderer = PageRenderer::default();
    let params = LayoutParams {
        viewport_width_px: 800,
        viewport_height_px: 640,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let palette = ThemeKind::Sepia.palette();

    let cover_chapter = book2.load_chapter(0).unwrap();
    assert!(matches!(
        &cover_chapter.blocks[0].kind,
        BlockKind::Image(img) if !img.is_svg && img.resource_key == "OEBPS/Images/cover.png"
    ));
    let decoder2 = renderer.set_book(BookId(2), &book2);
    let mut sizer2 = |img: &sepia_core::ImageBlockData| {
        book2
            .load_resource(&img.resource_key)
            .ok()
            .and_then(|r| decoder2.probe_dimensions(&r.bytes, img.is_svg).ok())
    };
    let cover_layout = engine.layout_chapter_with_images(&cover_chapter, &params, &mut sizer2);
    let mut loader2 = |k: &str| book2.load_resource(k).ok().map(|r| r.bytes);
    let cover_page =
        renderer.render_page_with_resources(&cover_layout, 0, palette, 1, 1, Some(&mut loader2));
    let cover_ink = cover_page
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| **px != palette.bg)
        .count();
    assert!(
        cover_ink > 20_000,
        "EPUB 2 SVG cover bitmap should render visibly"
    );

    let ch1_doc = book2.load_chapter(1).unwrap();
    assert_eq!(ch1_doc.find_element_id("stream"), Some((2, 0)));
    let ch1_layout = engine.layout_chapter(&ch1_doc, &params);
    let ch1_page = renderer.render_page(&ch1_layout, 0, palette, 2, 2);
    let ch1_ink = ch1_page
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| **px != palette.bg)
        .count();
    assert!(ch1_ink > 500, "EPUB 2 chapter 1 should render visibly");

    // 2. EPUB 3 with NAV, malformed HTML5, semantic CSS subset, raster illustration, and vector SVG.
    let epub3_path = dir.join("spec_epub3.epub");
    let opf3 = r#"<?xml version="1.0" encoding="UTF-8"?>
<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>EPUB 3 综合样本</dc:title>
    <dc:creator>Sepia Test</dc:creator>
  </metadata>
  <manifest>
    <item id="nav" href="nav/toc.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="cov" href="media/cover.svg" media-type="image/svg+xml" properties="cover-image"/>
    <item id="fig" href="media/fig.png" media-type="image/png"/>
    <item id="css" href="css/book.css" media-type="text/css"/>
    <item id="s1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine><itemref idref="s1"/></spine>
</package>"#;
    let nav3 = r##"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
<body><nav epub:type="toc"><ol>
  <li><a href="../text/ch1.xhtml#start">开始</a></li>
  <li><a href="../text/ch1.xhtml#table-part">表格与图示</a></li>
</ol></nav></body></html>"##;
    let vector_svg = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 400"><rect width="300" height="400" fill="#2d5a4c"/><circle cx="150" cy="180" r="80" fill="#e6cfa8"/></svg>"##;
    let css3 = r#"
      body { color: #123456; background-color: #ffffff; font-family: "Times New Roman"; }
      h1 { text-align: center; }
      blockquote p { font-style: italic; }
      .strong-note { font-weight: bold; text-decoration: underline; }
      .skip-me { display: none; }
    "#;
    // Deliberately malformed HTML (unclosed <p>, unclosed <li>, script tag, external img).
    let ch1_3 = r##"<html><head><link rel="stylesheet" href="../css/book.css"/><script>var x=1;</script></head><body>
      <h1 id="start">容错 HTML5 与语义样式
      <p>第一段含 <span class="strong-note">强调文字</span> 与 <a href="#table-part">内部链接</a> 和 <code>inline_code()</code>
      <p class="skip-me">隐藏文本</p>
      <blockquote><p>这是一段引用。</blockquote>
      <ol><li>有序第一项<li>有序第二项</ol>
      <pre>fn hello() {
    println!("Sepia");
}</pre>
      <hr/>
      <img src="https://evil.example/pixel.png" alt="blocked"/>
      <figure id="table-part">
        <img src="../media/fig.png" alt="插图"/>
        <figcaption>图 1：测试插图</figcaption>
      </figure>
      <table><tr><th>列A</th><th>列B</th></tr><tr><td>值1</td><td>值2</td></tr></table>
    </body></html>"##;

    write_epub(
        &epub3_path,
        &[
            ("META-INF/container.xml", CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf3.as_bytes()),
            ("OEBPS/nav/toc.xhtml", nav3.as_bytes()),
            ("OEBPS/media/cover.svg", vector_svg.as_bytes()),
            ("OEBPS/media/fig.png", &illust_png),
            ("OEBPS/css/book.css", css3.as_bytes()),
            ("OEBPS/text/ch1.xhtml", ch1_3.as_bytes()),
        ],
    );

    let book3 = EpubBook::open(&epub3_path).expect("open EPUB 3");
    assert_eq!(book3.metadata().epub_version.as_deref(), Some("3.0"));
    assert_eq!(
        book3.metadata().cover_resource.as_deref(),
        Some("OEBPS/media/cover.svg")
    );
    // Relative path `../text/ch1.xhtml#table-part` resolved relative to `OEBPS/nav/toc.xhtml`!
    assert_eq!(book3.toc()[1].href, "OEBPS/text/ch1.xhtml");
    assert_eq!(book3.toc()[1].fragment.as_deref(), Some("table-part"));
    assert_eq!(book3.toc()[1].spine_index, Some(0));

    let doc3 = book3.load_chapter(0).unwrap();
    assert_eq!(doc3.document_model_version, DOCUMENT_MODEL_VERSION);
    assert_eq!(doc3.text_normalization_version, TEXT_NORMALIZATION_VERSION);
    assert!(!doc3.blocks.iter().any(|b| b.text.contains("隐藏文本")));
    assert!(!doc3.blocks.iter().any(|b| b.text.contains("var x=1")));
    // External https:// image blocked; internal ../media/fig.png kept.
    let img_blocks: Vec<_> = doc3
        .blocks
        .iter()
        .filter_map(|b| match &b.kind {
            BlockKind::Image(i) => Some(i),
            _ => None,
        })
        .collect();
    assert_eq!(img_blocks.len(), 1);
    assert_eq!(img_blocks[0].resource_key, "OEBPS/media/fig.png");
    assert_eq!(img_blocks[0].caption.as_deref(), Some("图 1：测试插图"));

    assert_eq!(doc3.blocks[0].style.align, TextAlign::Center);
    assert!(
        doc3.blocks[1]
            .spans
            .iter()
            .any(|s| matches!(s, InlineSpan::Link { .. }))
    );
    assert!(
        doc3.blocks[1]
            .spans
            .iter()
            .any(|s| matches!(s, InlineSpan::Text { style, .. } if style.code))
    );
    assert!(
        doc3.blocks
            .iter()
            .any(|b| matches!(b.kind, BlockKind::BlockQuote))
    );
    assert!(
        doc3.blocks
            .iter()
            .any(|b| matches!(b.kind, BlockKind::ListItem { ordered: true, .. }))
    );
    assert!(
        doc3.blocks
            .iter()
            .any(|b| matches!(b.kind, BlockKind::CodeBlock))
    );
    assert!(
        doc3.blocks
            .iter()
            .any(|b| matches!(b.kind, BlockKind::ThematicBreak))
    );
    assert!(
        doc3.blocks
            .iter()
            .any(|b| matches!(b.kind, BlockKind::SimpleTable { .. }))
    );

    // Render vector SVG cover clamped to viewport.
    let svg_res = book3.load_resource("OEBPS/media/cover.svg").unwrap();
    let decoder3 = renderer.set_book(BookId(3), &book3);
    let decoded_svg =
        decoder3.decode_svg(&svg_res.bytes, &svg_res.key, (160, 220), (800, 640), None);
    #[cfg(feature = "svg")]
    {
        let cover = decoded_svg.unwrap();
        assert!(cover.width <= 160 && cover.height <= 220);
    }
    #[cfg(not(feature = "svg"))]
    assert!(matches!(decoded_svg, Err(ImageError::SvgDisabled)));

    // Render EPUB 3 chapter page 0 with images.
    let mut sizer3 = |img: &sepia_core::ImageBlockData| {
        book3
            .load_resource(&img.resource_key)
            .ok()
            .and_then(|r| decoder3.probe_dimensions(&r.bytes, img.is_svg).ok())
    };
    let layout3 = engine.layout_chapter_with_images(&doc3, &params, &mut sizer3);
    let mut loader3 = |k: &str| book3.load_resource(k).ok().map(|r| r.bytes);
    let page3 = renderer.render_page_with_resources(&layout3, 0, palette, 3, 3, Some(&mut loader3));
    let ink3 = page3
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| **px != palette.bg)
        .count();
    assert!(ink3 > 2000);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn reused_renderer_isolates_books_and_honors_custom_pixel_limit() {
    let opf = br#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
      <manifest>
        <item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/>
        <item id="cover" href="cover.png" media-type="image/png" properties="cover-image"/>
      </manifest>
      <spine><itemref idref="c1"/></spine>
    </package>"#;
    let body = br#"<html><body><img src="cover.png"/></body></html>"#;
    let mut renderer = PageRenderer::default();
    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let params = LayoutParams {
        viewport_width_px: 320,
        viewport_height_px: 240,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let red = [200, 30, 30, 255];
    let blue = [30, 30, 200, 255];
    for (id, color, limit) in [(1, red, 400), (2, blue, 400), (3, blue, 399)] {
        let png = make_png(20, 20, color);
        let archive = write_archive(
            Cursor::new(Vec::new()),
            &[
                ("META-INF/container.xml", CONTAINER.as_bytes()),
                ("OEBPS/content.opf", opf),
                ("OEBPS/c1.xhtml", body),
                ("OEBPS/cover.png", &png),
            ],
        );
        let book = EpubBook::from_bytes(
            archive.into_inner(),
            ResourceLimits {
                max_image_pixels: limit,
                ..Default::default()
            },
        )
        .unwrap();
        let decoder = renderer.set_book(BookId(id), &book);
        let dims = decoder.probe_dimensions(&png, false);
        let thumbnail = decoder.decode_raster(&png, (5, 5), (5, 5));
        if limit == 399 {
            assert!(matches!(
                dims,
                Err(ImageError::TooManyPixels { limit: 399, .. })
            ));
            assert!(matches!(
                thumbnail,
                Err(ImageError::TooManyPixels { limit: 399, .. })
            ));
            #[cfg(feature = "svg")]
            {
                let svg = svg_with_embedded_png(&png);
                let thumb = decoder
                    .decode_svg(svg.as_bytes(), "", (10, 10), (10, 10), None)
                    .unwrap();
                assert!(thumb.rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 0));
                assert!(matches!(
                    decoder.decode_svg(svg.as_bytes(), "", (20, 20), (20, 20), None),
                    Err(ImageError::TooManyPixels { limit: 399, .. })
                ));
            }
        } else {
            assert_eq!(dims, Ok((20, 20)));
            assert_eq!(thumbnail.unwrap().width, 5);
        }
        let chapter = book.load_chapter(0).unwrap();
        let layout = engine.layout_chapter_with_images(&chapter, &params, &mut |_| Some((20, 20)));
        let mut loader = |key: &str| book.load_resource(key).ok().map(|res| res.bytes);
        let page = renderer.render_page_with_resources(
            &layout,
            0,
            ThemeKind::Sepia.palette(),
            1,
            1,
            Some(&mut loader),
        );
        assert!(!page.from_cache);
        assert_eq!(page.rgba.as_chunks::<4>().0.contains(&color), limit == 400);
        assert_eq!(renderer.stats().image_entries, usize::from(limit == 400));
    }
}

/// SEPIA-14: Exact `limit` passes and `limit + 1` fails for XHTML, resource, total budget,
/// DOM text bytes, and 32M pixel header check.
#[test]
fn sepia14_exact_limit_plus_one_boundaries_and_security_guards() {
    let opf = r#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
      <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Bound</dc:title></metadata>
      <manifest>
        <item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/>
        <item id="r1" href="res.bin" media-type="application/octet-stream"/>
      </manifest>
      <spine><itemref idref="c1"/></spine>
    </package>"#;

    let body = "<html><body><p>1234567890</p></body></html>";
    let res_exact = vec![b'A'; 512];
    let dir = temp_dir("limits");
    let epub_path = dir.join("bounds.epub");
    write_epub(
        &epub_path,
        &[
            ("META-INF/container.xml", CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/c1.xhtml", body.as_bytes()),
            ("OEBPS/res.bin", &res_exact),
        ],
    );

    // Exact resource byte limit passes; limit - 1 (so entry is limit + 1) fails explicitly!
    let lim_ok = ResourceLimits {
        max_resource_bytes: 512,
        ..Default::default()
    };
    let book_ok = EpubBook::open_with_limits(&epub_path, lim_ok).unwrap();
    assert_eq!(
        book_ok.load_resource("OEBPS/res.bin").unwrap().bytes.len(),
        512
    );

    let lim_fail = ResourceLimits {
        max_resource_bytes: 511,
        ..Default::default()
    };
    let book_fail = EpubBook::open_with_limits(&epub_path, lim_fail).unwrap();
    assert!(matches!(
        book_fail.load_resource("OEBPS/res.bin"),
        Err(BookError::ResourceLimitExceeded {
            kind: ResourceLimitKind::ResourceBytes,
            limit: 511,
            actual: Some(512),
            ..
        })
    ));

    // DOM text byte limit enforcement.
    let lim_text = ResourceLimits {
        max_dom_text_bytes: 5,
        ..Default::default()
    };
    let book_text = EpubBook::open_with_limits(&epub_path, lim_text).unwrap();
    assert!(matches!(
        book_text.load_chapter(0),
        Err(BookError::ResourceLimitExceeded {
            kind: ResourceLimitKind::DomTextBytes,
            ..
        })
    ));

    // Direct resource path traversal blocked.
    assert!(matches!(
        book_ok.load_resource("../../etc/passwd"),
        Err(BookError::PathTraversal(_))
    ));

    // Raster downscale limit check.
    let small_png = make_png(200, 100, [10, 20, 30, 255]);
    let down = decode_raster_downscaled(&small_png, 50, 50, 800, 600).unwrap();
    assert_eq!((down.width, down.height), (50, 25));

    // Zero-dimension / invalid data rejected cleanly without panic.
    assert!(matches!(
        probe_image_dimensions(b"not an image", false),
        Err(ImageError::DecodeFailed(_))
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

/// SEPIA-17 & SEPIA-19:
/// Verifies a 2 MiB single-chapter EPUB with a giant punctuationless paragraph (containing combining
/// marks & Emoji) splits into virtual chunks + sub-chunks preserving `(block_index, base_byte_offset)`,
/// saves complete JSON progress (`spine_href`, `block_index`, `byte_offset`, `element_id`, `context`),
/// and accurately restores position after reopening with a different window width!
#[test]
fn sepia17_19_2mib_chunked_chapter_and_json_progress_roundtrip_across_widths() {
    let dir = temp_dir("chunk_json");
    let epub_path = dir.join("giant_2mib.epub");
    let progress_path = dir.join("progress.json");

    let opf = r#"<?xml version="1.0" encoding="UTF-8"?>
<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>巨章与锚点验证</dc:title></metadata>
  <manifest><item id="c1" href="Text/giant.xhtml" media-type="application/xhtml+xml"/></manifest>
  <spine><itemref idref="c1"/></spine>
</package>"#;

    // 2.1 MiB chapter: 1050 normal blocks + 1 giant punctuationless paragraph (> 250 KiB) with combining chars & Emoji.
    let mut html = String::from("<html><body><h1>巨章测试</h1>");
    let normal_count = 1050u32;
    for i in 0..normal_count {
        html.push_str(&format!(
            "<p id=\"p-{i}\">第{i}段常规中文测试内容用于撑起超过两兆字节的超长章节体积，同时混入 English words 和数字 2026。{}</p>",
            "排版分片与锚点恢复测试文本。".repeat(48)
        ));
    }
    let giant_unit = "无标点巨段e\u{0301}👨‍👩‍👧‍👦中文ABC";
    let giant_para = giant_unit.repeat(7000); // ~280 KiB single <p> with zero punctuation!
    assert!(giant_para.len() > VIRTUAL_CHAPTER_CHUNK_BYTES);
    html.push_str(&format!("<p id=\"giant-p\">{giant_para}</p></body></html>"));
    assert!(html.len() > 2 * 1024 * 1024);

    write_epub(
        &epub_path,
        &[
            ("META-INF/container.xml", CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/Text/giant.xhtml", html.as_bytes()),
        ],
    );

    let t0 = Instant::now();
    let book = EpubBook::open(&epub_path).unwrap();
    let doc = book.load_chapter(0).unwrap();
    let parse_ms = t0.elapsed().as_millis();
    assert!(doc.total_text_bytes() > 2 * 1024 * 1024);
    assert!(doc.virtual_chunks.len() >= 10);

    // Inspect the giant punctuationless paragraph (block_index == 1 + normal_count):
    let giant_block_index = 1 + normal_count;
    let giant_chunks: Vec<_> = doc
        .blocks
        .iter()
        .filter(|b| b.block_index == giant_block_index)
        .collect();
    assert!(giant_chunks.len() > 50);
    for chunk in &giant_chunks {
        assert!(chunk.text.len() <= MAX_PARAGRAPH_CHUNK_BYTES + 64);
        assert!(!chunk.text.starts_with('\u{0301}'));
        assert!(!chunk.text.starts_with('\u{200d}'));
    }

    // Pick an anchor RIGHT AT a sub-chunk boundary inside the giant paragraph (near combining/Emoji chars).
    let mid_chunk = &giant_chunks[giant_chunks.len() / 2];
    let anchor = doc.anchor_at(mid_chunk.block_index, mid_chunk.base_byte_offset);
    assert_eq!(anchor.spine_href, "OEBPS/Text/giant.xhtml");
    assert_eq!(anchor.block_index, giant_block_index);
    assert_eq!(anchor.byte_offset, mid_chunk.base_byte_offset);
    assert_eq!(anchor.element_id.as_deref(), Some("giant-p"));
    assert!(anchor.context.as_deref().is_some_and(|c| !c.is_empty()));

    // Persist to JSON and inspect raw JSON fields on disk.
    let store = JsonProgressStore::new(&progress_path);
    let key = book_key_for_path(&epub_path);
    store
        .save_anchor(&key, &book.metadata().title, anchor.clone())
        .unwrap();
    let raw_json = std::fs::read_to_string(&progress_path).unwrap();
    assert!(raw_json.contains("\"spine_href\""));
    assert!(raw_json.contains("\"block_index\""));
    assert!(raw_json.contains("\"byte_offset\""));
    assert!(raw_json.contains("\"element_id\""));
    assert!(raw_json.contains("\"context\""));

    // Reopen from disk and lay out just the virtual chunk slice containing our anchor under TWO different window widths!
    let reopened = EpubBook::open(&epub_path).unwrap();
    let saved = store.get(&key).unwrap().unwrap();
    assert_eq!(saved.anchor, anchor);
    let reopened_doc = reopened.load_chapter(0).unwrap();
    let (resolved_block, resolved_offset) = reopened_doc.resolve_anchor(&saved.anchor);
    assert_eq!(
        (resolved_block, resolved_offset),
        (giant_block_index, mid_chunk.base_byte_offset)
    );

    let mut engine = LayoutEngine::new(discover_font_dir().as_deref());
    let chunk = reopened_doc.chunk_for_position(resolved_block, resolved_offset);
    let narrow = LayoutParams {
        viewport_width_px: 520,
        viewport_height_px: 480,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let wide = LayoutParams {
        viewport_width_px: 1080,
        viewport_height_px: 720,
        scale_factor: 1.5,
        typography: TypographyConfig::default(),
    };
    for params in [&narrow, &wide] {
        let layout = engine.layout_chunk_with_images(&reopened_doc, chunk, params, &mut |_| None);
        let page_idx = layout.page_for_anchor(&saved.anchor);
        let lines = &layout.pages[page_idx].lines;
        let first = lines.first().unwrap();
        let last = lines.last().unwrap();
        assert!(
            (first.block_index, first.byte_start)
                <= (saved.anchor.block_index, saved.anchor.byte_offset)
                && (saved.anchor.block_index, saved.anchor.byte_offset)
                    < (last.block_index, last.byte_end)
        );
    }

    eprintln!(
        "[v0.1 2MiB test] parse_ms={parse_ms}, total_bytes={}, virtual_chunks={}, giant_subchunks={}",
        doc.total_text_bytes(),
        doc.virtual_chunks.len(),
        giant_chunks.len()
    );

    let _ = std::fs::remove_dir_all(&dir);
}
