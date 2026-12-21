//! SEPIA-37: Six-category v1.0 EPUB regression suite (§5).
//!
//! Covers:
//! 1. 1,000,000+ Chinese character novel
//! 2. 5,000,000+ character & 1,000-chapter web novel
//! 3. 2 MiB single chapter & giant punctuationless single `<p>`
//! 4. CJK/Latin technical book & rich in-chapter + cross-file footnotes
//! 5. High-resolution illustrations & `<svg><image>` / vector SVG covers
//! 6. Malformed XHTML, bad relative paths, corrupt archives & resource-limit triggers

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{Cursor, Write as _};
use std::path::{Path, PathBuf};
use std::time::Instant;

use sepia_core::{
    BlockKind, BookError, BookId, BookSource, InlineSpan, MAX_PARAGRAPH_CHUNK_BYTES,
    ResourceLimitKind, SearchSegment, ThemeKind, TypographyConfig, VIRTUAL_CHAPTER_CHUNK_BYTES,
};
use sepia_epub::{EpubBook, ResourceLimits};
use sepia_layout::{LayoutEngine, LayoutParams, discover_font_dir};
use sepia_render::{
    DEFAULT_IMAGE_CACHE_BYTES, DEFAULT_PAGE_CACHE_BYTES, ImageError, PageRenderer,
    peak_concurrent_large_decodes, probe_image_dimensions,
};
use sepia_storage::{Library, Probe, interaction_time};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipWriter};

#[path = "support/epub.rs"]
mod epub;
#[path = "support/images.rs"]
mod images;

use epub::{CONTAINER, write_archive};
use images::{VECTOR_SVG, make_png};

const FORBIDDEN_LINE_START: &[char] = &[
    '，', '。', '、', '；', '：', '！', '？', '）', '》', '】', '」', '』', '”', '’', '·', '…',
    '—', ',', '.', ';', ':', '!', '?', ')', ']',
];

fn regression_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/v10-regression")
}

/// Preserves a failing EPUB artifact under `target/v10-regression/failures/` if a test unwinds.
struct FailureArtifactGuard {
    case_name: &'static str,
    sample_path: PathBuf,
    armed: bool,
}

impl FailureArtifactGuard {
    fn new(case_name: &'static str, sample_path: PathBuf) -> Self {
        Self {
            case_name,
            sample_path,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for FailureArtifactGuard {
    fn drop(&mut self) {
        if self.armed && self.sample_path.exists() {
            let failures = regression_dir().join("failures");
            if fs::create_dir_all(&failures).is_ok() {
                let dst = failures.join(format!("{}.epub", self.case_name));
                let _ = fs::copy(&self.sample_path, &dst);
                let _ = fs::write(
                    failures.join(format!("{}.txt", self.case_name)),
                    format!(
                        "Failed regression case: {}\nPreserved artifact: {}\n",
                        self.case_name,
                        dst.display()
                    ),
                );
            }
        }
    }
}

fn record_result(case_id: &str, title: &str, details: &str, elapsed_ms: u128) {
    eprintln!("[v1.0-regression] PASS {case_id} ({title}) in {elapsed_ms} ms — {details}");
    if std::env::var_os("SEPIA_REGRESSION_REPORT").is_none() {
        return;
    }
    let results_dir = regression_dir().join("results");
    if fs::create_dir_all(&results_dir).is_ok() {
        let json = serde_json::json!({
            "id": case_id,
            "title": title,
            "status": "PASS",
            "elapsed_ms": elapsed_ms as u64,
            "details": details,
        });
        let _ = fs::write(
            results_dir.join(format!("{case_id}.json")),
            serde_json::to_string_pretty(&json).unwrap(),
        );
    }
}

fn inked_pixels(rgba: &[u8], bg: [u8; 4]) -> usize {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .filter(|px| **px != bg)
        .count()
}

fn write_epub_stored(path: &Path, files: &[(&str, &[u8])]) {
    let file = File::create(path).expect("create epub");
    let mut zip = ZipWriter::new(file);
    let stored = SimpleFileOptions::default()
        .last_modified_time(DateTime::default())
        .compression_method(CompressionMethod::Stored);
    zip.start_file("mimetype", stored).unwrap();
    zip.write_all(b"application/epub+zip").unwrap();
    for (name, data) in files {
        zip.start_file(*name, stored).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap();
}

fn write_epub_deflated(path: &Path, files: &[(&str, &[u8])]) {
    let file = File::create(path).expect("create epub");
    write_archive(file, files).unwrap();
}

fn engine_with_plan_a() -> LayoutEngine {
    let font_dir = discover_font_dir().expect("discover assets/fonts");
    let mut engine = LayoutEngine::new(Some(&font_dir));
    for family in ["LXGW WenKai GB Screen", "Literata", "JetBrains Mono"] {
        assert!(engine.has_family(family), "missing Plan A font: {family}");
    }
    engine
}

/// Category 1: 1,000,000+ Chinese character novel.
#[test]
fn category_1_million_char_chinese_novel() {
    let started = Instant::now();
    let dir = tempfile::tempdir().unwrap();
    let epub_path = dir.path().join("million-char-novel.epub");
    let mut guard = FailureArtifactGuard::new("category_1_million_char", epub_path.clone());

    const CHAPTERS: usize = 100;
    const PARA: &str = "窗外秋风掠过青砖巷口，檐下铜铃轻轻晃动；老先生合上手中《山居杂录》，笑着说道：“真正耐读的版面从不喧宾夺主——行气连贯、疏密有度，标点绝不孤零零坠在行首……”话音未落，远山已浸在暮色与细雨之中，灯火明灭间又翻过安稳一页。";
    // Each paragraph has 100 CJK chars/punctuation; 101 paragraphs per chapter => >1,010,000 chars total.
    let para_chars = PARA.chars().count();
    assert!(para_chars >= 100);

    let mut manifest = String::new();
    let mut spine = String::new();
    let mut toc = String::new();
    let mut docs = Vec::with_capacity(CHAPTERS);
    let mut total_chars = 0usize;

    let repeated_paras = format!("<p>{PARA}</p>").repeat(101);
    for i in 1..=CHAPTERS {
        let href = format!("ch{i:03}.xhtml");
        write!(
            manifest,
            r#"<item id="ch{i}" href="{href}" media-type="application/xhtml+xml"/>"#
        )
        .unwrap();
        write!(spine, r#"<itemref idref="ch{i}"/>"#).unwrap();
        write!(toc, r#"<li><a href="{href}">第 {i} 章</a></li>"#).unwrap();
        let marker = format!("第{i}章独有印记·秋夜灯火");
        let html = format!(
            r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>第 {i} 章</title></head><body><h1>第 {i} 章</h1><p id="m-{i}">{marker}。</p>{repeated_paras}</body></html>"#
        );
        total_chars += marker.chars().count() + para_chars * 101;
        docs.push((format!("OEBPS/{href}"), html));
    }
    assert!(
        total_chars >= 1_000_000,
        "expected >= 1,000,000 chars, got {total_chars}"
    );

    let opf = format!(
        r#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf" unique-identifier="id">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="id">sepia-v10-million</dc:identifier>
    <dc:title>百万字秋夜长篇</dc:title>
    <dc:creator>回归作者</dc:creator>
    <dc:language>zh-CN</dc:language>
  </metadata>
  <manifest>
    <item id="nav" href="toc.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    {manifest}
  </manifest>
  <spine>{spine}</spine>
</package>"#
    );
    let nav = format!(
        r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol>{toc}</ol></nav></body></html>"#
    );

    let mut files: Vec<(&str, &[u8])> = vec![
        ("META-INF/container.xml", CONTAINER.as_bytes()),
        ("OEBPS/content.opf", opf.as_bytes()),
        ("OEBPS/toc.xhtml", nav.as_bytes()),
    ];
    for (p, html) in &docs {
        files.push((p.as_str(), html.as_bytes()));
    }
    write_epub_deflated(&epub_path, &files);

    let book = EpubBook::open(&epub_path).expect("open 1M-char novel");
    assert_eq!(book.spine().len(), CHAPTERS);
    assert_eq!(book.toc().len(), CHAPTERS);
    // Lazy open: must NOT decompress body chapters (> 3 MiB).
    assert!(
        book.total_decompressed_bytes() < 64 * 1024,
        "lazy open read too much: {}",
        book.total_decompressed_bytes()
    );

    let mut engine = engine_with_plan_a();
    let mut renderer = PageRenderer::default();
    let palette = ThemeKind::Sepia.palette();
    let params = LayoutParams {
        viewport_width_px: 1040,
        viewport_height_px: 760,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };

    // Layout & render first, middle, and last chapters; verify kinsoku line starts & ink.
    for idx in [0usize, 49, 99] {
        let doc = book.load_chapter(idx).unwrap();
        let layout = engine.layout_chapter(&doc, &params);
        assert!(layout.page_count() >= 5);
        for page in &layout.pages {
            for line in &page.lines {
                if let Some(block) = doc.blocks.iter().find(|b| {
                    b.block_index == line.block_index
                        && line.byte_start >= b.base_byte_offset
                        && (line.byte_end - b.base_byte_offset) as usize <= b.text.len()
                }) {
                    let s = (line.byte_start - block.base_byte_offset) as usize;
                    let e = (line.byte_end - block.base_byte_offset) as usize;
                    if let Some(first_ch) = block.text[s..e].chars().next() {
                        assert!(
                            !FORBIDDEN_LINE_START.contains(&first_ch),
                            "chapter {idx} kinsoku violation: line starts with '{first_ch}'"
                        );
                    }
                }
            }
        }
        let page0 = renderer.render_page(&layout, 0, palette, idx as u64 + 1, 1);
        assert!(inked_pixels(&page0.rgba, palette.bg) > 1_000);
    }

    // Full-book weight calibration + search across all 100 chapters.
    let mut calibrated_weights = Vec::with_capacity(CHAPTERS);
    let mut found_markers = 0usize;
    for i in 0..CHAPTERS {
        let doc = book.load_background_chapter(i).unwrap();
        let weight: u64 = doc
            .blocks
            .iter()
            .map(|b| b.text.chars().count() as u64)
            .sum();
        calibrated_weights.push(weight.max(1));
        if doc.blocks.iter().any(|b| b.text.contains("第50章独有印记")) {
            found_markers += 1;
        }
    }
    assert_eq!(found_markers, 1);
    let total_weight: u64 = calibrated_weights.iter().sum();
    assert!(total_weight >= 1_000_000);

    // SQLite Library + anchor persistence + reflow restore across font size & viewport width.
    let lib_dir = dir.path().join("lib");
    let mut lib = Library::open(&lib_dir).unwrap();
    let verified = Probe::open(&epub_path).unwrap().verify().unwrap();
    let lib_id = lib.register(&verified, book.metadata()).unwrap();
    lib.save_weights(lib_id, &calibrated_weights).unwrap();
    assert_eq!(
        lib.weights(lib_id, CHAPTERS).unwrap().unwrap().len(),
        CHAPTERS
    );

    let mid_doc = book.load_chapter(49).unwrap();
    let mid_layout = engine.layout_chapter(&mid_doc, &params);
    let target_page = mid_layout.page_count() / 2;
    let anchor = mid_layout.pages[target_page].first_anchor_in_doc(&mid_doc);
    let rev = lib
        .save_with_progress(lib_id, 0, interaction_time(), &anchor, Some(0.5))
        .unwrap()
        .unwrap();
    assert_eq!(rev, 1);
    lib.bookmark(lib_id, &anchor, "第 50 章", "秋风掠过青砖巷口")
        .unwrap();
    assert_eq!(lib.bookmarks(lib_id).unwrap().len(), 1);

    let restored = lib.position(lib_id).unwrap().unwrap();
    assert_eq!(restored.anchor, anchor);
    let narrow_large = LayoutParams {
        viewport_width_px: 680,
        viewport_height_px: 760,
        scale_factor: 1.25,
        typography: TypographyConfig {
            font_size: 26.0,
            ..Default::default()
        },
    };
    let reflowed = engine.layout_chapter(&mid_doc, &narrow_large);
    let restored_page = reflowed.page_for_anchor(&restored.anchor);
    let lines = &reflowed.pages[restored_page].lines;
    let first = lines.first().unwrap();
    let last = lines.last().unwrap();
    assert!(
        (first.block_index, first.byte_start)
            <= (restored.anchor.block_index, restored.anchor.byte_offset)
            && (restored.anchor.block_index, restored.anchor.byte_offset)
                < (last.block_index, last.byte_end)
    );

    guard.disarm();
    record_result(
        "cat1_million_char_novel",
        "100万字常规中文小说",
        &format!(
            "chapters={CHAPTERS}, chars={total_chars}, calibrated_chars={total_weight}, epub_kib={}",
            fs::metadata(&epub_path).unwrap().len() / 1024
        ),
        started.elapsed().as_millis(),
    );
}

/// Category 2: 5,000,000+ character & 1,000-chapter web novel.
#[test]
fn category_2_five_million_char_thousand_chapter_novel() {
    let started = Instant::now();
    let dir = tempfile::tempdir().unwrap();
    let epub_path = dir.path().join("five-million-1000ch.epub");
    let mut guard = FailureArtifactGuard::new("category_2_five_million_1000ch", epub_path.clone());

    const CHAPTERS: usize = 1000;
    const LINE: &str =
        "山间夜雨微凉，旅人挑灯翻卷，长路迢迢未曾歇止；远处钟声随风传来，照见满纸烟云与旧年山河。";
    let line_chars = LINE.chars().count(); // 44 chars
    let body_block = format!("<p>{LINE}</p>").repeat(115); // 5,060 chars/chapter => 5,060,000 chars total!
    let padding_comment = "<!-- html-metadata-padding-for-estimated-vs-calculated -->".repeat(160);

    let mut manifest = String::with_capacity(CHAPTERS * 80);
    let mut spine = String::with_capacity(CHAPTERS * 32);
    let mut toc = String::with_capacity(CHAPTERS * 48);
    let mut docs: Vec<(String, String)> = Vec::with_capacity(CHAPTERS);
    let mut total_chars = 0usize;

    for i in 1..=CHAPTERS {
        let href = format!("c{i:04}.xhtml");
        write!(
            manifest,
            r#"<item id="c{i}" href="{href}" media-type="application/xhtml+xml"/>"#
        )
        .unwrap();
        write!(spine, r#"<itemref idref="c{i}"/>"#).unwrap();
        write!(toc, r#"<li><a href="{href}">第 {i} 章</a></li>"#).unwrap();
        let extra = if i <= 500 {
            padding_comment.as_str()
        } else {
            ""
        };
        let html = format!(
            r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>第 {i} 章</title></head><body>{extra}<h1>第 {i} 章</h1>{body_block}</body></html>"#
        );
        total_chars += line_chars * 115;
        docs.push((format!("OEBPS/{href}"), html));
    }
    assert!(
        total_chars >= 5_000_000,
        "expected >= 5,000,000 chars, got {total_chars}"
    );

    let opf = format!(
        r#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf" unique-identifier="id">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="id">sepia-v10-5m</dc:identifier>
    <dc:title>五百万字千章长篇</dc:title>
    <dc:creator>网文回归测试</dc:creator>
    <dc:language>zh-CN</dc:language>
  </metadata>
  <manifest>
    <item id="nav" href="toc.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    {manifest}
  </manifest>
  <spine>{spine}</spine>
</package>"#
    );
    let nav = format!(
        r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol>{toc}</ol></nav></body></html>"#
    );

    let mut files: Vec<(&str, &[u8])> = vec![
        ("META-INF/container.xml", CONTAINER.as_bytes()),
        ("OEBPS/content.opf", opf.as_bytes()),
        ("OEBPS/toc.xhtml", nav.as_bytes()),
    ];
    for (p, html) in &docs {
        files.push((p.as_str(), html.as_bytes()));
    }
    // Use Stored for fast deterministic construction while keeping real uncompressed sizes in ZIP central dir.
    write_epub_stored(&epub_path, &files);

    let t_open = Instant::now();
    let book = EpubBook::open(&epub_path).expect("open 5M-char 1000-chapter EPUB");
    let open_ms = t_open.elapsed().as_millis();
    assert_eq!(book.spine().len(), CHAPTERS);
    assert_eq!(book.toc().len(), CHAPTERS);

    // Lazy open: ONLY container, OPF, and NAV (~150 KiB), NOT the 20+ MiB of chapter XHTML!
    let open_decompressed = book.total_decompressed_bytes();
    assert!(
        open_decompressed < 256 * 1024,
        "expected lazy open < 256 KiB, got {open_decompressed}"
    );

    // Zero-decompression estimated weights reflect comment bloat in chapters 0..500.
    let est = book.estimated_chapter_weights();
    let est_first_half: u64 = est[..500].iter().sum();
    let est_total: u64 = est.iter().sum();
    let est_mid_ratio = est_first_half as f64 / est_total as f64;
    assert!(
        est_mid_ratio > 0.56,
        "expected estimated midpoint > 56% before calibration, got {:.2}%",
        est_mid_ratio * 100.0
    );

    // First-screen & random jumps across chapter 0, 500, 999 stay bounded within 32 MiB page cache.
    let mut engine = engine_with_plan_a();
    let mut renderer = PageRenderer::default();
    let palette = ThemeKind::Sepia.palette();
    let params = LayoutParams {
        viewport_width_px: 1200,
        viewport_height_px: 800,
        scale_factor: 1.5,
        typography: TypographyConfig::default(),
    };
    for (step, idx) in [0usize, 500, 999, 250].into_iter().enumerate() {
        let doc = book.load_chapter(idx).unwrap();
        let layout = engine.layout_chapter(&doc, &params);
        let page = renderer.render_page(&layout, 0, palette, step as u64 + 1, 1);
        assert!(inked_pixels(&page.rgba, palette.bg) > 1_000);
        assert!(renderer.stats().page_bytes <= DEFAULT_PAGE_CACHE_BYTES);
    }

    // Background exact weight calibration across all 1,000 chapters removes comment bias -> 50.0%.
    let mut exact = Vec::with_capacity(CHAPTERS);
    for i in 0..CHAPTERS {
        let doc = book.load_background_chapter(i).unwrap();
        let chars: u64 = doc
            .blocks
            .iter()
            .map(|b| b.text.chars().count() as u64)
            .sum();
        exact.push(chars.max(1));
    }
    let calc_first_half: u64 = exact[..500].iter().sum();
    let calc_total: u64 = exact.iter().sum();
    let calc_mid_ratio = calc_first_half as f64 / calc_total as f64;
    assert!(
        (0.495..=0.505).contains(&calc_mid_ratio),
        "expected calibrated midpoint ~50%, got {:.2}%",
        calc_mid_ratio * 100.0
    );
    // Foreground navigation still works after full background calibration.
    assert!(book.load_chapter(999).is_ok());

    guard.disarm();
    record_result(
        "cat2_five_million_1000ch",
        "500万字长篇网络小说与1000章EPUB",
        &format!(
            "chapters={CHAPTERS}, chars={total_chars}, open_ms={open_ms}, open_decompressed_kib={}, est_mid={:.2}%, calc_mid={:.2}%",
            open_decompressed / 1024,
            est_mid_ratio * 100.0,
            calc_mid_ratio * 100.0
        ),
        started.elapsed().as_millis(),
    );
}

/// Category 3: 2 MiB single chapter & giant punctuationless single `<p>`.
#[test]
fn category_3_two_mib_chapter_and_giant_paragraph() {
    let started = Instant::now();
    let dir = tempfile::tempdir().unwrap();
    let epub_path = dir.path().join("giant-2mib-chapter.epub");
    let mut guard = FailureArtifactGuard::new("category_3_two_mib_chapter", epub_path.clone());

    let opf = r#"<?xml version="1.0" encoding="UTF-8"?>
<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>单章2MiB与巨段压测</dc:title>
  </metadata>
  <manifest><item id="c1" href="Text/giant.xhtml" media-type="application/xhtml+xml"/></manifest>
  <spine><itemref idref="c1"/></spine>
</package>"#;

    let mut html = String::with_capacity(2_600_000);
    html.push_str("<html><body><h1>单章超长与无标点巨段测试</h1>");
    let normal_paras = 1000u32;
    let para_tail = "沿溪水溯流而上，远山隐入雾中，English prose mixed cleanly。".repeat(25);
    for i in 0..normal_paras {
        write!(html, r#"<p id="p-{i}">第{i}段：{para_tail}</p>"#).unwrap();
    }
    let giant_unit = "无标点长段e\u{0301}👨‍👩‍👧‍👦中英混排Rust";
    let giant_para = giant_unit.repeat(6800); // > 260 KiB single <p>
    assert!(giant_para.len() > VIRTUAL_CHAPTER_CHUNK_BYTES);
    write!(html, r#"<p id="giant-p">{giant_para}</p></body></html>"#).unwrap();
    assert!(html.len() > 2 * 1024 * 1024);

    write_epub_deflated(
        &epub_path,
        &[
            ("META-INF/container.xml", CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/Text/giant.xhtml", html.as_bytes()),
        ],
    );

    let book = EpubBook::open(&epub_path).unwrap();
    let doc = book.load_chapter(0).unwrap();
    assert!(doc.total_text_bytes() > 2 * 1024 * 1024);
    assert!(doc.virtual_chunks.len() >= 10);

    let giant_block_index = 1 + normal_paras;
    let giant_slices: Vec<_> = doc
        .blocks
        .iter()
        .filter(|b| b.block_index == giant_block_index)
        .collect();
    assert!(giant_slices.len() > 50);

    let mut rebuilt = String::with_capacity(giant_para.len());
    for slice in &giant_slices {
        assert!(slice.text.len() <= MAX_PARAGRAPH_CHUNK_BYTES + 64);
        assert_eq!(slice.base_byte_offset as usize, rebuilt.len());
        assert!(!slice.text.starts_with('\u{0301}'));
        assert!(!slice.text.starts_with('\u{200d}'));
        rebuilt.push_str(&slice.text);
    }
    assert_eq!(rebuilt, giant_para);

    // Save anchor inside giant paragraph to SQLite, rename file, and restore across widths & DPIs.
    let mid_slice = giant_slices[giant_slices.len() / 2];
    let anchor = doc.anchor_at(mid_slice.block_index, mid_slice.base_byte_offset);
    assert_eq!(anchor.element_id.as_deref(), Some("giant-p"));

    let lib_dir = dir.path().join("lib");
    let mut lib = Library::open(&lib_dir).unwrap();
    let verified = Probe::open(&epub_path).unwrap().verify().unwrap();
    let lib_id = lib.register(&verified, book.metadata()).unwrap();
    lib.save_with_progress(lib_id, 0, interaction_time(), &anchor, Some(0.92))
        .unwrap();

    // Rename file to Chinese filename and verify two-stage BLAKE3 identity restores the anchor.
    let renamed = dir.path().join("重命名后的巨章样本.epub");
    fs::rename(&epub_path, &renamed).unwrap();
    let probe = Probe::open(&renamed).unwrap();
    assert_eq!(lib.preview(&probe).unwrap(), Some(anchor.clone()));

    let reopened = EpubBook::open(&renamed).unwrap();
    let reopened_doc = reopened.load_chapter(0).unwrap();
    let (rb, ro) = reopened_doc.resolve_anchor(&anchor);
    assert_eq!((rb, ro), (giant_block_index, mid_slice.base_byte_offset));

    let mut engine = engine_with_plan_a();
    let chunk_idx = reopened_doc.chunk_for_position(rb, ro);
    for (w, h, scale) in [(540, 480, 1.0), (1200, 840, 1.5), (1920, 1080, 2.0)] {
        let params = LayoutParams {
            viewport_width_px: w,
            viewport_height_px: h,
            scale_factor: scale,
            typography: TypographyConfig::default(),
        };
        let layout =
            engine.layout_chunk_with_images(&reopened_doc, chunk_idx, &params, &mut |_| None);
        let page_idx = layout.page_for_anchor(&anchor);
        let lines = &layout.pages[page_idx].lines;
        let first = lines.first().unwrap();
        let last = lines.last().unwrap();
        assert!(
            (first.block_index, first.byte_start) <= (anchor.block_index, anchor.byte_offset)
                && (anchor.block_index, anchor.byte_offset) < (last.block_index, last.byte_end)
        );
    }

    guard.disarm();
    record_result(
        "cat3_two_mib_and_giant_p",
        "单章2MiB超长文本与单p超长段落",
        &format!(
            "chapter_bytes={}, virtual_chunks={}, giant_subchunks={}",
            doc.total_text_bytes(),
            doc.virtual_chunks.len(),
            giant_slices.len()
        ),
        started.elapsed().as_millis(),
    );
}

/// Category 4: CJK/Latin technical & humanities book with rich in-chapter and cross-file footnotes.
#[test]
fn category_4_cjk_latin_tech_book_and_rich_footnotes() {
    let started = Instant::now();
    let dir = tempfile::tempdir().unwrap();
    let epub_path = dir.path().join("tech-and-footnotes.epub");
    let mut guard = FailureArtifactGuard::new("category_4_tech_footnotes", epub_path.clone());

    let opf = r#"<?xml version="1.0" encoding="UTF-8"?>
<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>中英混排与学术脚注选集</dc:title>
    <dc:creator>Sepia Press</dc:creator>
  </metadata>
  <manifest>
    <item id="nav" href="toc.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="notes" href="notes.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine><itemref idref="ch1"/></spine>
</package>"#;
    let nav = r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body><nav epub:type="toc"><ol><li><a href="ch1.xhtml">第一章 排版、Unicode 与学术注释</a></li></ol></nav></body></html>"#;

    let mut ch1 = String::from(
        r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body>
        <h1>第一章 排版、Unicode 与学术注释</h1>
        <p>在 <strong>Rust 2024</strong> 与 <em>Parley / Swash</em> 管线中，<code>ReadingAnchor</code> 需精准处理 <u>İstanbul</u>、Straße、café 与“中英混排 DPI 125%/150%”——既保持中西文微距，又不错位字节偏移。</p>
        <blockquote><p>“Good typography honors both CJK rhythm and Latin kerning.”</p></blockquote>
        <pre>fn anchor_at(block: u32, byte_offset: u32) -> ReadingAnchor</pre>
        <ul><li>EPUB 3 <code>noteref</code> 脚注</li><li>跨文件非 spine 注释页</li></ul>
        <table><tr><th>主题</th><th>对比度</th></tr><tr><td>暖纸</td><td>11.80:1</td></tr><tr><td>夜间</td><td>11.71:1</td></tr></table>"#,
    );

    let mut notes = String::from(
        r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body>"#,
    );

    // 15 EPUB 3 noterefs (in-chapter + cross-file) + 15 heuristic numeric/CJK footnote refs = 30 footnotes.
    for i in 1..=15 {
        if i % 2 == 1 {
            write!(
                ch1,
                r##"<p>正文中英混排条目 {i}：Unicode UAX #14 与 CJK 禁则协同工作<a epub:type="noteref" href="#in-fn-{i}">[{i}]</a>。</p>"##
            )
            .unwrap();
        } else {
            write!(
                ch1,
                r#"<p>正文中英混排条目 {i}：跨文件注释说明 CPU rasterization 细节<a epub:type="noteref" href="notes.xhtml#ext-fn-{i}">[{i}]</a>。</p>"#
            )
            .unwrap();
            write!(
                notes,
                r#"<aside epub:type="footnote" id="ext-fn-{i}"><p>跨文件脚注 #{i}：详细解释 Swash 灰度抗锯齿与 1:1 物理像素对齐。</p></aside>"#
            )
            .unwrap();
        }
    }
    for j in 16..=30 {
        let label = match j % 3 {
            0 => format!("注{j}"),
            1 => format!("[{j}]"),
            _ => format!("{j}"),
        };
        write!(
            ch1,
            r#"<p>社科引文段落 {j}：参见文献考证<sup><a href="notes.xhtml#heur-fn-{j}">{label}</a></sup>。</p>"#
        )
        .unwrap();
        write!(
            notes,
            r#"<div id="heur-fn-{j}"><p>启发式跨文件脚注 #{j}：保留原文位置并在关闭弹窗后不改变阅读进度。</p></div>"#
        )
        .unwrap();
    }
    for i in (1..=15).step_by(2) {
        write!(
            ch1,
            r#"<aside epub:type="footnote" id="in-fn-{i}"><p>章内脚注 #{i}：本条位于同章末尾，支持弹窗预览。</p></aside>"#
        )
        .unwrap();
    }
    ch1.push_str("</body></html>");
    notes.push_str("</body></html>");

    write_epub_deflated(
        &epub_path,
        &[
            ("META-INF/container.xml", CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/toc.xhtml", nav.as_bytes()),
            ("OEBPS/ch1.xhtml", ch1.as_bytes()),
            ("OEBPS/notes.xhtml", notes.as_bytes()),
        ],
    );

    let book = EpubBook::open(&epub_path).unwrap();
    let doc = book.load_chapter(0).unwrap();

    // Verify all 30 footnote references are recognized and resolve to non-empty footnote text.
    let mut footnote_targets = Vec::new();
    for block in &doc.blocks {
        for span in &block.spans {
            if let InlineSpan::Link {
                target,
                is_footnote_ref: true,
                ..
            } = span
            {
                footnote_targets.push(target.clone());
            }
        }
    }
    assert_eq!(footnote_targets.len(), 30, "expected 30 footnote refs");
    for target in &footnote_targets {
        let note_text = book
            .load_footnote(target)
            .unwrap_or_else(|e| panic!("failed to load footnote {target}: {e}"));
        assert!(note_text.contains("脚注 #"), "unexpected note: {note_text}");
    }
    let resolved_ext = book.resolve_href(0, "notes.xhtml#ext-fn-2").unwrap();
    assert_eq!(resolved_ext.spine_href, "OEBPS/notes.xhtml");
    assert_eq!(resolved_ext.fragment.as_deref(), Some("ext-fn-2"));

    // Verify Unicode case-folding SearchSegment mapping on `İstanbul` (2 UTF-8 bytes -> 3 bytes when lowercased).
    let intro_block = doc
        .blocks
        .iter()
        .find(|b| b.text.contains("İstanbul"))
        .expect("intro block with İstanbul");
    let mut normalized = String::new();
    let mut segments = Vec::new();
    for (idx, ch) in intro_block.text.char_indices() {
        let start = normalized.len();
        normalized.extend(ch.to_lowercase());
        if normalized.len() - start != ch.len_utf8() {
            segments.push(SearchSegment {
                normalized_range: start as u32..normalized.len() as u32,
                source_range: idx as u32..(idx + ch.len_utf8()) as u32,
                block_index: intro_block.block_index,
            });
        }
    }
    assert!(
        !segments.is_empty(),
        "İstanbul should produce a SearchSegment length delta"
    );
    assert!(normalized.contains("straße") && normalized.contains("café"));

    // Verify layout + all 4 themes render cleanly with repaint-only theme switching.
    let mut engine = engine_with_plan_a();
    let mut renderer = PageRenderer::default();
    let params = LayoutParams {
        viewport_width_px: 1080,
        viewport_height_px: 780,
        scale_factor: 1.5,
        typography: TypographyConfig::default(),
    };
    let layout = engine.layout_chapter(&doc, &params);
    assert!(layout.page_count() >= 2);
    for (paint_gen, theme) in ThemeKind::ALL.into_iter().enumerate() {
        let pal = theme.palette();
        let page = renderer.render_page(&layout, 0, pal, 1, paint_gen as u64 + 1);
        assert!(inked_pixels(&page.rgba, pal.bg) > 1_500);
    }

    guard.disarm();
    record_result(
        "cat4_tech_and_footnotes",
        "中英混排技术/社科书与大量脚注",
        &format!(
            "footnotes_verified={}, pages={}, themes=4, search_segments={}",
            footnote_targets.len(),
            layout.page_count(),
            segments.len()
        ),
        started.elapsed().as_millis(),
    );
}

/// Category 5: High-resolution illustrations & `<svg><image>` / vector SVG covers.
#[test]
fn category_5_hd_illustrations_and_svg_covers() {
    let started = Instant::now();
    let dir = tempfile::tempdir().unwrap();
    let epub2_path = dir.path().join("hd-svg-wrapper-cover.epub");
    let mut guard = FailureArtifactGuard::new("category_5_hd_and_svg", epub2_path.clone());

    let cover_png = make_png(640, 960, [145, 92, 54, 255]).unwrap();
    let hd_png = make_png(4096, 3072, [44, 114, 92, 255]).unwrap(); // 12.6M px
    let badge_png = make_png(48, 48, [180, 72, 48, 255]).unwrap();

    // Book A (EPUB 2): <svg><image> cover wrapper + 12.6M px HD figure + caption + inline image.
    let opf2 = r#"<?xml version="1.0" encoding="UTF-8"?>
<package version="2.0" xmlns="http://www.idpf.org/2007/opf">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>高清插图与SVG封面壳</dc:title>
    <meta name="cover" content="cover-doc"/>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="cover-doc" href="Text/cover.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch1" href="Text/ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="cover-img" href="Images/cover.png" media-type="image/png"/>
    <item id="hd-img" href="Images/hd.png" media-type="image/png"/>
    <item id="badge-img" href="Images/badge.png" media-type="image/png"/>
  </manifest>
  <spine toc="ncx">
    <itemref idref="cover-doc"/>
    <itemref idref="ch1"/>
  </spine>
</package>"#;
    let ncx2 = r#"<?xml version="1.0" encoding="UTF-8"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
  <navMap>
    <navPoint id="p1" playOrder="1"><navLabel><text>封面</text></navLabel><content src="Text/cover.xhtml"/></navPoint>
    <navPoint id="p2" playOrder="2"><navLabel><text>高清插图章</text></navLabel><content src="Text/ch1.xhtml"/></navPoint>
  </navMap>
</ncx>"#;
    let cover_xhtml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
      <svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 640 960">
        <image width="640" height="960" xlink:href="../Images/cover.png"/>
      </svg>
    </body></html>"#;
    let ch1_xhtml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
      <h1>高清插图测试</h1>
      <p>正文内嵌行内图标 <img src="../Images/badge.png" alt="徽标"/> 与后续文字保持连续字节坐标。</p>
      <figure>
        <img src="../Images/hd.png" alt="4096x3072 高清插图"/>
        <figcaption>图 1：4096×3072（12.6M 像素）高清插图下采样渲染</figcaption>
      </figure>
    </body></html>"#;

    write_epub_deflated(
        &epub2_path,
        &[
            ("META-INF/container.xml", CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf2.as_bytes()),
            ("OEBPS/toc.ncx", ncx2.as_bytes()),
            ("OEBPS/Text/cover.xhtml", cover_xhtml.as_bytes()),
            ("OEBPS/Text/ch1.xhtml", ch1_xhtml.as_bytes()),
            ("OEBPS/Images/cover.png", &cover_png),
            ("OEBPS/Images/hd.png", &hd_png),
            ("OEBPS/Images/badge.png", &badge_png),
        ],
    );

    let book2 = EpubBook::open(&epub2_path).unwrap();
    assert_eq!(
        book2.metadata().cover_resource.as_deref(),
        Some("OEBPS/Images/cover.png")
    );
    let cover_doc = book2.load_chapter(0).unwrap();
    assert!(matches!(
        &cover_doc.blocks[0].kind,
        BlockKind::Image(img) if !img.is_svg && img.resource_key == "OEBPS/Images/cover.png"
    ));

    let mut engine = engine_with_plan_a();
    let mut renderer = PageRenderer::default();
    let decoder = renderer.set_book(BookId(50), &book2);
    assert_eq!(decoder.probe_dimensions(&hd_png, false), Ok((4096, 3072)));

    let ch1 = book2.load_chapter(1).unwrap();
    let palette = ThemeKind::Sepia.palette();
    for (idx, scale) in [1.0f32, 1.25, 1.5, 2.0].into_iter().enumerate() {
        let w = (960.0 * scale).round() as u32;
        let h = (720.0 * scale).round() as u32;
        let params = LayoutParams {
            viewport_width_px: w,
            viewport_height_px: h,
            scale_factor: scale,
            typography: TypographyConfig::default(),
        };
        let mut sizer = |img: &sepia_core::ImageBlockData| {
            book2
                .load_resource(&img.resource_key)
                .ok()
                .and_then(|r| decoder.probe_dimensions(&r.bytes, img.is_svg).ok())
        };
        let layout = engine.layout_chapter_with_images(&ch1, &params, &mut sizer);
        let hd_page_idx = layout
            .pages
            .iter()
            .position(|p| {
                p.images
                    .iter()
                    .any(|img| img.resource_key == "OEBPS/Images/hd.png")
            })
            .expect("HD illustration should be placed on a page");
        let mut loader = |k: &str| book2.load_resource(k).ok().map(|r| r.bytes);
        let page = renderer.render_page_with_resources(
            &layout,
            hd_page_idx,
            palette,
            idx as u64 + 1,
            1,
            Some(&mut loader),
        );
        assert_eq!((page.width, page.height), (w, h));
        assert!(inked_pixels(&page.rgba, palette.bg) > 10_000);
        assert!(renderer.stats().image_bytes <= DEFAULT_IMAGE_CACHE_BYTES);
    }
    assert!(peak_concurrent_large_decodes() <= 1);
    let hd_image_cache_kib = renderer.stats().image_bytes / 1024;
    assert!(
        hd_image_cache_kib > 0,
        "HD image should populate image cache"
    );

    // Book B (EPUB 3): Vector SVG cover clamped <= 2x viewport (or ImageError::SvgDisabled without feature).
    let opf3 = r#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
      <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>矢量SVG测试</dc:title></metadata>
      <manifest>
        <item id="cov" href="cover.svg" media-type="image/svg+xml" properties="cover-image"/>
        <item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/>
      </manifest>
      <spine><itemref idref="c1"/></spine>
    </package>"#;
    let c1_svg = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body><img src="cover.svg" alt="SVG"/></body></html>"#;
    let bytes3 = write_archive(
        Cursor::new(Vec::new()),
        &[
            ("META-INF/container.xml", CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf3.as_bytes()),
            ("OEBPS/cover.svg", VECTOR_SVG.as_bytes()),
            ("OEBPS/c1.xhtml", c1_svg.as_bytes()),
        ],
    )
    .unwrap()
    .into_inner();
    let book3 = EpubBook::from_bytes(bytes3, ResourceLimits::default()).unwrap();
    let svg_res = book3.load_resource("OEBPS/cover.svg").unwrap();
    let dec3 = renderer.set_book(BookId(51), &book3);
    // Requesting a huge 5000x5000 SVG target must clamp within <= 2x viewport (400x300 -> max 800x600).
    let svg_out = dec3.decode_svg(&svg_res.bytes, &svg_res.key, (5000, 5000), (400, 300), None);
    #[cfg(feature = "svg")]
    {
        let decoded = svg_out.expect("vector SVG should render when svg feature is enabled");
        assert!(decoded.width <= 800 && decoded.height <= 600);
        assert!(decoded.rgba.as_chunks::<4>().0.iter().any(|p| p[3] > 0));
    }
    #[cfg(not(feature = "svg"))]
    {
        assert!(matches!(svg_out, Err(ImageError::SvgDisabled)));
    }

    guard.disarm();
    record_result(
        "cat5_hd_images_and_svg",
        "高清插图与SVG封面电子书",
        &format!(
            "hd_px=4096x3072, dpis=4, image_cache_kib={hd_image_cache_kib}, peak_concurrent_large_decodes={}, svg_feature={}",
            peak_concurrent_large_decodes(),
            cfg!(feature = "svg")
        ),
        started.elapsed().as_millis(),
    );
}

/// Craft a valid PNG IHDR chunk claiming huge `(width, height)` without allocating pixel buffers.
fn fake_png_header(width: u32, height: u32) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    let mut data = Vec::with_capacity(33);
    data.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    data.extend_from_slice(&13u32.to_be_bytes());
    let ihdr_start = data.len();
    data.extend_from_slice(b"IHDR");
    data.extend_from_slice(&width.to_be_bytes());
    data.extend_from_slice(&height.to_be_bytes());
    data.extend_from_slice(&[8, 6, 0, 0, 0]); // RGBA8
    let crc = crc32(&data[ihdr_start..]);
    data.extend_from_slice(&crc.to_be_bytes());
    // Minimal IDAT chunk header so PNG header probes finish reading pre-IDAT metadata without EOF.
    data.extend_from_slice(&0u32.to_be_bytes());
    data.extend_from_slice(b"IDAT");
    data.extend_from_slice(&crc32(b"IDAT").to_be_bytes());
    data
}

/// Category 6: Malformed XHTML, bad relative paths, corrupt archives & all ResourceLimits triggers.
#[test]
fn category_6_malformed_xhtml_bad_paths_and_resource_limits() {
    let started = Instant::now();
    let dir = tempfile::tempdir().unwrap();
    let malformed_path = dir.path().join("malformed-recoverable.epub");
    let mut guard = FailureArtifactGuard::new("category_6_malformed", malformed_path.clone());

    // 6a. Recoverable malformed XHTML, script/network blocking, missing stylesheet/image/TOC targets.
    let opf_mal = r#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
      <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>畸形样本容错测试</dc:title></metadata>
      <manifest>
        <item id="nav" href="nav/toc.xhtml" media-type="application/xhtml+xml" properties="nav"/>
        <item id="c1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/>
      </manifest>
      <spine><itemref idref="c1"/></spine>
    </package>"#;
    let nav_mal = r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body>
      <nav epub:type="toc"><ol>
        <li><a href="../text/ch1.xhtml">正常章节</a></li>
        <li><a href="../text/does-not-exist.xhtml">错误相对路径</a></li>
        <li><a href="../../../../etc/passwd">逃逸路径</a></li>
      </ol></nav>
    </body></html>"#;
    let mut bad_xhtml = Vec::from(
        r#"<html><head><link rel="stylesheet" href="../css/missing.css"/><script>alert(1)</script></head><body>
        <h1>未闭合标题
        <p>容错段落保留可见内容 <a href="javascript:alert(1)">脚本链接</a> <a href="https://evil.example/x">外链</a>
        <img src="../images/missing.png" alt="缺图"/>
        <img src="file:///etc/passwd" alt="本地文件"/>
        <p>包含非UTF8字节："#
            .as_bytes(),
    );
    bad_xhtml.extend_from_slice(&[0xFF, 0xFE]);
    bad_xhtml.extend_from_slice("依然可读。</p><ul><li>未闭合列表项</body></html>".as_bytes());

    write_epub_deflated(
        &malformed_path,
        &[
            ("META-INF/container.xml", CONTAINER.as_bytes()),
            ("OEBPS/content.opf", opf_mal.as_bytes()),
            ("OEBPS/nav/toc.xhtml", nav_mal.as_bytes()),
            ("OEBPS/text/ch1.xhtml", &bad_xhtml),
        ],
    );
    let book_mal = EpubBook::open(&malformed_path).expect("malformed EPUB should open safely");
    let doc_mal = book_mal
        .load_chapter(0)
        .expect("malformed XHTML parses cleanly");
    assert!(doc_mal.blocks.iter().any(|b| b.text.contains("容错段落")));
    assert!(!doc_mal.blocks.iter().any(|b| b.text.contains("alert(1)")));
    assert!(
        !doc_mal.blocks.iter().any(
            |b| matches!(&b.kind, BlockKind::Image(img) if img.resource_key.contains("passwd"))
        )
    );
    // Render malformed chapter cleanly with missing images gracefully skipped.
    let mut engine = engine_with_plan_a();
    let mut renderer = PageRenderer::default();
    let params = LayoutParams {
        viewport_width_px: 800,
        viewport_height_px: 600,
        scale_factor: 1.0,
        typography: TypographyConfig::default(),
    };
    let layout_mal = engine.layout_chapter(&doc_mal, &params);
    let page_mal = renderer.render_page(&layout_mal, 0, ThemeKind::Sepia.palette(), 1, 1);
    assert!(inked_pixels(&page_mal.rgba, ThemeKind::Sepia.palette().bg) > 300);

    // 6b. Path traversal & external URI rejection.
    for traversal in [
        "../../etc/passwd",
        "%2e%2e/%2e%2e/etc/passwd",
        "C:\\Windows\\win.ini",
        "OEBPS/ch1%00.xhtml",
    ] {
        assert!(
            matches!(
                book_mal.load_resource(traversal),
                Err(BookError::PathTraversal(_))
            ),
            "expected PathTraversal for {traversal}"
        );
    }
    for external in [
        "https://evil.example/a.png",
        "file:///etc/hosts",
        "javascript:alert(1)",
    ] {
        assert!(
            matches!(
                book_mal.load_resource(external),
                Err(BookError::ExternalAccessDenied(_))
            ),
            "expected ExternalAccessDenied for {external}"
        );
    }

    // 6c. Corrupt / invalid archives fail explicitly without panic.
    assert!(matches!(
        EpubBook::from_bytes(
            b"not a zip archive at all".to_vec(),
            ResourceLimits::default()
        ),
        Err(BookError::InvalidArchive(_))
    ));
    let missing_container = write_archive(Cursor::new(Vec::new()), &[("OEBPS/dummy.txt", b"hi")])
        .unwrap()
        .into_inner();
    assert!(matches!(
        EpubBook::from_bytes(missing_container, ResourceLimits::default()),
        Err(BookError::NotFound(_))
    ));
    let empty_spine_opf = br#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
      <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Empty</dc:title></metadata>
      <manifest/><spine/>
    </package>"#;
    let empty_spine = write_archive(
        Cursor::new(Vec::new()),
        &[
            ("META-INF/container.xml", CONTAINER.as_bytes()),
            ("OEBPS/content.opf", empty_spine_opf),
        ],
    )
    .unwrap()
    .into_inner();
    assert!(matches!(
        EpubBook::from_bytes(empty_spine, ResourceLimits::default()),
        Err(BookError::ParseError(_))
    ));

    // 6d. Exact resource limit guardrails (all 8 §4.2 limits).
    // (1) ZipEntryCount
    let mut many_names = Vec::new();
    for i in 0..18 {
        many_names.push(format!("OEBPS/f{i}.txt"));
    }
    let many_files: Vec<(&str, &[u8])> = many_names
        .iter()
        .map(|s| (s.as_str(), b"x".as_slice()))
        .collect();
    let many_zip = write_archive(Cursor::new(Vec::new()), &many_files)
        .unwrap()
        .into_inner();
    assert!(matches!(
        EpubBook::from_bytes(
            many_zip,
            ResourceLimits {
                max_zip_entries: 16,
                ..Default::default()
            }
        ),
        Err(BookError::ResourceLimitExceeded {
            kind: ResourceLimitKind::ZipEntryCount,
            ..
        })
    ));

    // (2) XhtmlBytes, (3) ResourceBytes, (4) TotalDecompressedBytes, (7) DomNodeCount, (8) DomTextBytes
    let limit_opf = br#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
      <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Limits</dc:title></metadata>
      <manifest>
        <item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/>
        <item id="r1" href="blob.bin" media-type="application/octet-stream"/>
      </manifest>
      <spine><itemref idref="c1"/></spine>
    </package>"#;
    let limit_xhtml = format!(
        "<html><body>{}</body></html>",
        "<p>0123456789</p>".repeat(30)
    );
    let limit_blob = vec![b'B'; 1024];
    let limit_zip = write_archive(
        Cursor::new(Vec::new()),
        &[
            ("META-INF/container.xml", CONTAINER.as_bytes()),
            ("OEBPS/content.opf", limit_opf),
            ("OEBPS/c1.xhtml", limit_xhtml.as_bytes()),
            ("OEBPS/blob.bin", &limit_blob),
        ],
    )
    .unwrap()
    .into_inner();

    // XhtmlBytes limit+1
    let book_xhtml_lim = EpubBook::from_bytes(
        limit_zip.clone(),
        ResourceLimits {
            max_xhtml_bytes: (limit_xhtml.len() - 1) as u64,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(matches!(
        book_xhtml_lim.load_chapter(0),
        Err(BookError::ResourceLimitExceeded {
            kind: ResourceLimitKind::XhtmlBytes,
            ..
        })
    ));

    // ResourceBytes limit+1
    let book_res_lim = EpubBook::from_bytes(
        limit_zip.clone(),
        ResourceLimits {
            max_resource_bytes: 1023,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(matches!(
        book_res_lim.load_resource("OEBPS/blob.bin"),
        Err(BookError::ResourceLimitExceeded {
            kind: ResourceLimitKind::ResourceBytes,
            ..
        })
    ));

    // TotalDecompressedBytes limit+1
    let book_total_lim = EpubBook::from_bytes(
        limit_zip.clone(),
        ResourceLimits {
            max_total_decompressed_bytes: 1200,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(matches!(
        book_total_lim.load_resource("OEBPS/blob.bin"),
        Err(BookError::ResourceLimitExceeded {
            kind: ResourceLimitKind::TotalDecompressedBytes,
            ..
        })
    ));

    // DomNodeCount
    let book_nodes_lim = EpubBook::from_bytes(
        limit_zip.clone(),
        ResourceLimits {
            max_dom_nodes: 20,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(matches!(
        book_nodes_lim.load_chapter(0),
        Err(BookError::ResourceLimitExceeded {
            kind: ResourceLimitKind::DomNodeCount,
            ..
        })
    ));

    // DomTextBytes
    let book_text_lim = EpubBook::from_bytes(
        limit_zip,
        ResourceLimits {
            max_dom_text_bytes: 64,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(matches!(
        book_text_lim.load_chapter(0),
        Err(BookError::ResourceLimitExceeded {
            kind: ResourceLimitKind::DomTextBytes,
            ..
        })
    ));

    // (5) ImagePixels (> 32,000,000 px rejected via header probe without OOM!)
    let bomb_png = fake_png_header(10_000, 4_000);
    assert!(matches!(
        probe_image_dimensions(&bomb_png, false),
        Err(ImageError::TooManyPixels {
            width: 10_000,
            height: 4_000,
            ..
        })
    ));

    // (6) DomDepth (> 256 nested <div> flattened safely without stack overflow)
    let deep_html = format!(
        "<html><body>{}<p>深层文本</p>{}</body></html>",
        "<div>".repeat(320),
        "</div>".repeat(320)
    );
    let deep_zip = write_archive(
        Cursor::new(Vec::new()),
        &[
            ("META-INF/container.xml", CONTAINER.as_bytes()),
            ("OEBPS/content.opf", limit_opf),
            ("OEBPS/c1.xhtml", deep_html.as_bytes()),
        ],
    )
    .unwrap()
    .into_inner();
    let deep_book = EpubBook::from_bytes(deep_zip, ResourceLimits::default()).unwrap();
    let deep_doc = deep_book
        .load_chapter(0)
        .expect("deep DOM > 256 should flatten safely without stack overflow");
    assert!(deep_doc.blocks.iter().any(|b| b.text.contains("深层文本")));

    guard.disarm();
    record_result(
        "cat6_malformed_and_limits",
        "畸形XHTML、错误路径与资源超限",
        "malformed_recovery=ok, traversal_blocked=4, external_blocked=3, corrupt_archives=3, resource_limits=8/8",
        started.elapsed().as_millis(),
    );
}
