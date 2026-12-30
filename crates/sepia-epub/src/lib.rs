//! EPUB 2/3 parser, resource security guardrails, and HTML5/CSS subset -> Document IR.

pub mod archive;
pub mod css;
mod css_cache;
pub mod dom;
pub mod limits;
pub mod opf;
pub mod toc;
pub mod xhtml;

use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

use sepia_core::{
    BookError, BookFile, BookMetadata, BookSource, ChapterDoc, ResolvedHref, ResourceData,
    SpineItem, TocItem,
};

pub use limits::ResourceLimits;

use archive::EpubArchive;
use css_cache::StylesheetCache;
use limits::resolve_relative_href;
use opf::{parse_container_xml, parse_opf};
use toc::{fallback_toc_from_spine, parse_epub3_nav, parse_ncx};
use xhtml::{extract_cover_image_from_xhtml, parse_xhtml_chapter_with_css_cache};

/// Lazy, on-demand EPUB 2/3 book source backed by a bounded ZIP archive.
/// Opening only reads `META-INF/container.xml`, the OPF package, and the TOC (plus optional cover wrapper)
/// without decompressing any body chapters.
pub struct EpubBook {
    archive: EpubArchive,
    css_cache: StylesheetCache,
    background_ceiling: u64,
    metadata: BookMetadata,
    media_by_href: HashMap<String, String>,
    spine: Vec<SpineItem>,
    spine_by_href: HashMap<String, usize>,
    nav_href: Option<String>,
    ncx_href: Option<String>,
    toc: OnceLock<Vec<TocItem>>,
}

impl EpubBook {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, BookError> {
        Self::from_file(BookFile::open(path)?)
    }

    pub fn from_file(file: BookFile) -> Result<Self, BookError> {
        Self::from_archive(EpubArchive::from_file(file, ResourceLimits::default())?)
    }

    /// Imports and thumbnails need the package and cover but not navigation.
    /// Reading through this object still loads the full TOC on first use.
    pub fn for_shelf(file: BookFile) -> Result<Self, BookError> {
        Self::read_package(EpubArchive::from_file(file, ResourceLimits::default())?)
    }

    pub fn open_with_limits(
        path: impl AsRef<Path>,
        limits: ResourceLimits,
    ) -> Result<Self, BookError> {
        let archive = EpubArchive::open_file(path.as_ref(), limits)?;
        Self::from_archive(archive)
    }

    pub fn from_bytes(bytes: Vec<u8>, limits: ResourceLimits) -> Result<Self, BookError> {
        let archive = EpubArchive::open_bytes(bytes, limits)?;
        Self::from_archive(archive)
    }

    pub fn limits(&self) -> ResourceLimits {
        self.archive.limits()
    }

    pub fn total_decompressed_bytes(&self) -> u64 {
        self.archive.total_decompressed_bytes()
    }

    fn from_archive(archive: EpubArchive) -> Result<Self, BookError> {
        let book = Self::read_package(archive)?;
        // Reserve the navigation reads before any speculative chapter loads.
        book.toc();
        Ok(book)
    }

    fn read_package(archive: EpubArchive) -> Result<Self, BookError> {
        let limits = archive.limits();

        let container_bytes = archive.read_xhtml("META-INF/container.xml")?;
        let container_xml = String::from_utf8_lossy(&container_bytes);
        let opf_path = parse_container_xml(&container_xml)?;

        let opf_bytes = archive.read_xhtml(&opf_path)?;
        let opf_xml = String::from_utf8_lossy(&opf_bytes);
        let mut parsed = parse_opf(&opf_path, &opf_xml, &archive)?;

        if parsed.spine.is_empty() {
            return Err(BookError::ParseError(
                "OPF spine contains no readable chapters".into(),
            ));
        }

        // If cover is an XHTML wrapper page (common in EPUB 2), extract its inner image/SVG bitmap.
        if parsed.metadata.cover_resource.is_none()
            && let Some(cover_doc_href) = parsed.cover_doc_href.as_deref()
            && let Ok(cover_html) = archive.read_xhtml(cover_doc_href)
            && let Some(img_href) =
                extract_cover_image_from_xhtml(cover_doc_href, &cover_html, limits)
        {
            parsed.metadata.cover_resource = Some(img_href);
        }

        let mut spine_by_href = HashMap::with_capacity(parsed.spine.len() * 2);
        for item in &parsed.spine {
            spine_by_href.insert(item.href.clone(), item.index);
            if item.href.bytes().any(|b| b.is_ascii_uppercase()) {
                spine_by_href
                    .entry(item.href.to_ascii_lowercase())
                    .or_insert(item.index);
            }
        }

        // IDs and properties have served their purpose once the spine and
        // cover are resolved. Keep just the resource types needed at runtime.
        let media_by_href: HashMap<_, _> = parsed
            .manifest
            .into_values()
            .map(|item| (item.href, item.media_type))
            .collect();

        // Scanned chapters can be evicted before the reader reaches them.
        // Reserve a full pass over the spine, including linked stylesheets
        // which may be read once per chapter. Use ZIP metadata only.
        let styles = media_by_href
            .iter()
            .filter(|(_, media_type)| media_type.eq_ignore_ascii_case("text/css"))
            .filter_map(|(href, _)| archive.uncompressed_size(href))
            .fold(0u64, u64::saturating_add);
        let reserve = parsed.spine.iter().fold(0u64, |total, item| {
            total
                .saturating_add(item.uncompressed_bytes)
                .saturating_add(styles)
        });
        let total = limits.max_total_decompressed_bytes;
        let background_ceiling = (total / 2).min(total.saturating_sub(reserve));

        Ok(Self {
            archive,
            css_cache: StylesheetCache::default(),
            background_ceiling,
            metadata: parsed.metadata,
            media_by_href,
            spine: parsed.spine,
            spine_by_href,
            nav_href: parsed.nav_href,
            ncx_href: parsed.ncx_href,
            toc: OnceLock::new(),
        })
    }

    fn read_toc(&self) -> Vec<TocItem> {
        // Prefer EPUB 3 `nav`, fall back to EPUB 2 `toc.ncx`, then spine fallback.
        let mut toc = Vec::new();
        if let Some(nav_href) = self.nav_href.as_deref()
            && let Ok(nav_bytes) = self.archive.read_xhtml(nav_href)
        {
            let nav_html = String::from_utf8_lossy(&nav_bytes);
            if let Ok(items) =
                parse_epub3_nav(&nav_html, nav_href, &self.spine_by_href, self.limits())
            {
                toc = items;
            }
        }
        if toc.is_empty()
            && let Some(ncx_href) = self.ncx_href.as_deref()
            && let Ok(ncx_bytes) = self.archive.read_xhtml(ncx_href)
        {
            let ncx_xml = String::from_utf8_lossy(&ncx_bytes);
            if let Ok(items) = parse_ncx(&ncx_xml, ncx_href, &self.spine_by_href) {
                toc = items;
            }
        }
        if toc.is_empty() {
            toc = fallback_toc_from_spine(&self.spine);
        }

        toc
    }

    fn read_chapter(
        &self,
        spine_idx: usize,
        limits: ResourceLimits,
    ) -> Result<ChapterDoc, BookError> {
        let item = self
            .spine
            .get(spine_idx)
            .ok_or_else(|| BookError::NotFound(format!("spine index {spine_idx}")))?;
        let fallback_title = self
            .toc()
            .iter()
            .find(|t| t.spine_index == Some(spine_idx))
            .map(|t| t.title.as_str())
            .unwrap_or(&self.metadata.title);
        let raw_bytes = self
            .archive
            .read_xhtml_with_budget(&item.href, limits.max_total_decompressed_bytes)?;
        parse_xhtml_chapter_with_css_cache(
            &item.href,
            fallback_title,
            &raw_bytes,
            &self.archive,
            limits,
            Some(&self.css_cache),
        )
    }
}

impl BookSource for EpubBook {
    fn max_image_pixels(&self) -> u64 {
        self.limits().max_image_pixels
    }

    fn metadata(&self) -> &BookMetadata {
        &self.metadata
    }

    fn toc(&self) -> &[TocItem] {
        self.toc.get_or_init(|| self.read_toc())
    }

    fn spine(&self) -> &[SpineItem] {
        &self.spine
    }

    fn load_chapter(&self, spine_idx: usize) -> Result<ChapterDoc, BookError> {
        self.read_chapter(spine_idx, self.limits())
    }

    fn load_background_chapter(&self, index: usize) -> Result<ChapterDoc, BookError> {
        let mut limits = self.limits();
        limits.max_total_decompressed_bytes = self.background_ceiling;
        self.read_chapter(index, limits)
    }

    fn load_footnote(&self, target: &str) -> Result<String, BookError> {
        let (path, id) = target.split_once('#').unwrap_or((target, ""));
        if !matches!(
            self.media_by_href.get(path).map(String::as_str),
            Some("application/xhtml+xml" | "text/html")
        ) {
            return Err(BookError::NotFound(path.to_string()));
        }
        let bytes = self.archive.read_xhtml(path)?;
        xhtml::footnote_text(path, id, &bytes, self.limits())
    }

    fn load_resource(&self, key: &str) -> Result<ResourceData, BookError> {
        let bytes = self.archive.read_resource(key)?;
        let media_type = self.media_by_href.get(key).cloned();
        Ok(ResourceData {
            key: key.to_string(),
            media_type,
            bytes,
        })
    }

    fn resolve_href(&self, from_spine: usize, href: &str) -> Option<ResolvedHref> {
        let base_doc = self
            .spine
            .get(from_spine)
            .map(|s| s.href.as_str())
            .unwrap_or("");
        let (resolved_path, fragment) = resolve_relative_href(base_doc, href).ok()?;
        let spine_index = self
            .spine_by_href
            .get(&resolved_path)
            .or_else(|| self.spine_by_href.get(&resolved_path.to_ascii_lowercase()))
            .copied();
        Some(ResolvedHref {
            spine_href: resolved_path,
            spine_index,
            fragment,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use sepia_core::{
        BlockKind, BlockSpacing, DOCUMENT_MODEL_VERSION, InlineSpan, ResourceLimitKind,
        TEXT_NORMALIZATION_VERSION, TextAlign, VIRTUAL_CHAPTER_CHUNK_BYTES,
    };
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use super::*;
    use crate::xhtml::parse_xhtml_chapter;

    fn build_zip(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut buf);
            let opts = SimpleFileOptions::default();
            for (name, data) in files {
                zw.start_file(*name, opts).unwrap();
                zw.write_all(data).unwrap();
            }
            zw.finish().unwrap();
        }
        buf.into_inner()
    }

    const CONTAINER_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;

    #[test]
    fn shelf_metadata_and_cover_do_not_parse_navigation_until_requested() {
        let opf = br#"<package version="3.0">
          <metadata><title>Title</title></metadata>
          <manifest>
            <item id="cover" href="cover.png" media-type="image/png" properties="cover-image"/>
            <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
            <item id="ch" href="ch.xhtml" media-type="application/xhtml+xml"/>
          </manifest>
          <spine><itemref idref="ch"/></spine>
        </package>"#;
        let nav = br#"<html xmlns:epub="http://www.idpf.org/2007/ops"><body>
            <nav epub:type="toc"><ol><li><a href="ch.xhtml">Chapter</a></li></ol></nav>
        </body></html>"#;
        let bytes = build_zip(&[
            ("META-INF/container.xml", CONTAINER_XML.as_bytes()),
            ("OEBPS/content.opf", opf),
            ("OEBPS/cover.png", b"cover"),
            ("OEBPS/nav.xhtml", nav),
            ("OEBPS/ch.xhtml", b"<p>test</p>"),
        ]);
        let limits = ResourceLimits::default();
        let archive = EpubArchive::open_bytes(bytes.clone(), limits).unwrap();
        let shelf = EpubBook::read_package(archive).unwrap();
        let reader = EpubBook::from_bytes(bytes, limits).unwrap();
        assert_eq!(shelf.metadata(), reader.metadata());
        assert_eq!(shelf.spine(), reader.spine());
        let cover = shelf.metadata().cover_resource.as_deref().unwrap();
        let resource = shelf.load_resource(cover).unwrap();
        assert_eq!(resource.bytes, b"cover");
        assert_eq!(resource.media_type.as_deref(), Some("image/png"));
        let before = shelf.total_decompressed_bytes();
        assert_eq!(
            before + nav.len() as u64,
            reader.total_decompressed_bytes() + 5
        );
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| assert_eq!(shelf.toc(), reader.toc()));
            }
        });
        assert_eq!(shelf.toc()[0].title, "Chapter");
        assert_eq!(shelf.total_decompressed_bytes(), before + nav.len() as u64);
    }

    #[test]
    fn opening_checks_unread_local_headers_and_loading_checks_resource_crc() {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let stored =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        writer.start_file("one", stored).unwrap();
        writer.write_all(b"first").unwrap();
        writer.start_file("two", stored).unwrap();
        writer.write_all(b"second").unwrap();
        let bytes = writer.finish().unwrap().into_inner();
        let mut invalid_header = bytes.clone();
        let second = bytes.windows(4).rposition(|s| s == b"PK\x03\x04").unwrap();
        invalid_header[second] = 0;
        assert!(matches!(
            EpubArchive::open_bytes(invalid_header, ResourceLimits::default()),
            Err(BookError::InvalidArchive(_))
        ));
        let mut invalid_crc = bytes;
        let at = invalid_crc.windows(6).position(|s| s == b"second").unwrap();
        invalid_crc[at] ^= 1;
        let archive = EpubArchive::open_bytes(invalid_crc, ResourceLimits::default()).unwrap();
        assert_eq!(archive.read_resource("one").unwrap(), b"first");
        assert!(archive.read_resource("two").is_err());
    }

    #[test]
    fn external_css_cache_evicts_by_size_and_preserves_styles_on_reload() {
        let css = ".hidden { display: none }";
        let large = css.repeat(64);
        let archive = EpubArchive::open_bytes(
            build_zip(&[
                ("a.css", css.as_bytes()),
                ("b.css", css.as_bytes()),
                ("c.css", css.as_bytes()),
                ("large.css", large.as_bytes()),
            ]),
            ResourceLimits::default(),
        )
        .unwrap();
        let mut sample = css::StyleSheet::default();
        sample.parse_append(css);
        // Room for two small parsed sheets plus their keys, but not three.
        let cache = StylesheetCache::new(sample.approx_bytes() * 5 / 2);
        let load = |path: &str| {
            let html = format!(
                r#"<head><link rel="stylesheet" href="{path}"/></head>
                   <body><p>Visible</p><p class="hidden">Hidden</p></body>"#,
            );
            let before = archive.total_decompressed_bytes();
            let doc = parse_xhtml_chapter_with_css_cache(
                "ch.xhtml",
                "Chapter",
                html.as_bytes(),
                &archive,
                archive.limits(),
                Some(&cache),
            )
            .unwrap();
            assert_eq!(doc.blocks.len(), 1);
            assert_eq!(doc.blocks[0].text, "Visible");
            archive.total_decompressed_bytes() - before
        };

        let read = css.len() as u64;
        assert_eq!(load("a.css"), read);
        assert_eq!(load("b.css"), read);
        assert_eq!(load("a.css"), 0); // Refresh a, making b the eviction candidate.
        assert_eq!(load("c.css"), read);
        assert_eq!(load("large.css"), large.len() as u64);
        assert_eq!(load("large.css"), large.len() as u64);
        assert_eq!(load("a.css"), 0);
        assert_eq!(load("c.css"), 0);
        assert_eq!(load("b.css"), read);
    }

    #[test]
    fn background_css_cannot_spend_the_foreground_reserve() {
        let opf = br#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
          <manifest><item id="ch" href="ch.xhtml" media-type="application/xhtml+xml"/></manifest>
          <spine><itemref idref="ch"/></spine></package>"#;
        let chapter = br#"<html><head><link rel="stylesheet" href="style.css"/></head>
            <body><p>Visible</p><p class="hidden">Hidden</p></body></html>"#;
        let css = format!("{} .hidden {{ display: none }}", " ".repeat(1800));
        let bytes = build_zip(&[
            ("META-INF/container.xml", CONTAINER_XML.as_bytes()),
            ("OEBPS/content.opf", opf),
            ("OEBPS/ch.xhtml", chapter),
            ("OEBPS/style.css", css.as_bytes()),
        ]);
        let book = EpubBook::from_bytes(
            bytes,
            ResourceLimits {
                max_total_decompressed_bytes: 4096,
                ..Default::default()
            },
        )
        .unwrap();
        let opened = book.total_decompressed_bytes();
        assert!(matches!(
            book.load_background_chapter(0),
            Err(BookError::ResourceLimitExceeded {
                kind: ResourceLimitKind::TotalDecompressedBytes,
                ..
            })
        ));
        assert_eq!(
            book.total_decompressed_bytes(),
            opened + chapter.len() as u64
        );
        let doc = book.load_chapter(0).unwrap();
        assert_eq!(doc.blocks.len(), 1);
        assert_eq!(doc.blocks[0].text, "Visible");
    }

    #[test]
    fn opens_epub2_lazily_with_ncx_and_cover_wrapper() {
        let opf = r#"<?xml version="1.0" encoding="UTF-8"?>
<package version="2.0" xmlns="http://www.idpf.org/2007/opf">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>秋夜书话</dc:title>
    <dc:creator>林青</dc:creator>
    <dc:language>zh-CN</dc:language>
    <meta name="cover" content="cover-page"/>
  </metadata>
  <manifest>
    <item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
    <item id="cover-page" href="Text/cover.xhtml" media-type="application/xhtml+xml"/>
    <item id="cover-img" href="Images/cover.png" media-type="image/png"/>
    <item id="ch1" href="Text/ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="Text/ch2.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine toc="ncx">
    <itemref idref="ch1"/>
    <itemref idref="ch2"/>
  </spine>
</package>"#;

        let ncx = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE ncx PUBLIC "-//NISO//DTD ncx 2005-1//EN"
  "http://www.daisy.org/z3986/2005/ncx-2005-1.dtd">
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
  <navMap>
    <navPoint id="np1" playOrder="1">
      <navLabel><text>第一章 初识</text></navLabel>
      <content src="Text/ch1.xhtml"/>
      <navPoint id="np1-1" playOrder="2">
        <navLabel><text>第一节 片段定位</text></navLabel>
        <content src="Text/ch1.xhtml#sec-1"/>
      </navPoint>
    </navPoint>
    <navPoint id="np2" playOrder="3">
      <navLabel><text>第二章 远行</text></navLabel>
      <content src="Text/ch2.xhtml"/>
    </navPoint>
  </navMap>
</ncx>"#;

        let cover_xhtml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
          <svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" viewBox="0 0 100 100">
            <image width="100" height="100" xlink:href="../Images/cover.png"/>
          </svg>
        </body></html>"#;

        let ch1 =
            r#"<html><body><h1>第一章 初识</h1><p id="sec-1">这是第一节内容。</p></body></html>"#;
        let ch2_big = format!(
            "<html><body><p>{}</p></body></html>",
            "第二章大文本。".repeat(2000)
        );

        let bytes = build_zip(&[
            ("META-INF/container.xml", CONTAINER_XML.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/toc.ncx", ncx.as_bytes()),
            ("OEBPS/Text/cover.xhtml", cover_xhtml.as_bytes()),
            ("OEBPS/Images/cover.png", b"\x89PNG\r\n\x1a\n"),
            ("OEBPS/Text/ch1.xhtml", ch1.as_bytes()),
            ("OEBPS/Text/ch2.xhtml", ch2_big.as_bytes()),
        ]);

        let book = EpubBook::from_bytes(bytes, ResourceLimits::default()).expect("open epub2");
        assert_eq!(book.metadata().title, "秋夜书话");
        assert_eq!(book.metadata().authors, vec!["林青"]);
        assert_eq!(book.metadata().epub_version.as_deref(), Some("2.0"));
        assert_eq!(
            book.metadata().cover_resource.as_deref(),
            Some("OEBPS/Images/cover.png")
        );

        // Opening must NOT have decompressed the large ch2 body chapter!
        assert!(book.total_decompressed_bytes() < 4096);
        let weights = book.estimated_chapter_weights();
        assert_eq!(weights.len(), 2);
        assert!(weights[1] > weights[0] * 10);

        // NCX tree and fragment resolved properly.
        assert_eq!(book.toc().len(), 2);
        assert_eq!(book.toc()[0].title, "第一章 初识");
        assert_eq!(book.toc()[0].spine_index, Some(0));
        assert_eq!(book.toc()[0].children[0].fragment.as_deref(), Some("sec-1"));
        assert_eq!(book.toc()[1].spine_index, Some(1));

        // On-demand chapter load & fragment lookup.
        let doc = book.load_chapter(0).expect("load ch1");
        assert_eq!(doc.document_model_version, DOCUMENT_MODEL_VERSION);
        assert_eq!(doc.text_normalization_version, TEXT_NORMALIZATION_VERSION);
        assert_eq!(doc.find_element_id("sec-1"), Some((1, 0)));
    }

    #[test]
    fn ncx_does_not_resolve_external_entities() {
        let xml = r#"<!DOCTYPE ncx [<!ENTITY external SYSTEM "https://example.invalid/title">]>
            <ncx><navMap><navPoint>
              <navLabel><text>&external;</text></navLabel>
            </navPoint></navMap></ncx>"#;
        assert!(matches!(
            parse_ncx(xml, "toc.ncx", &HashMap::new()),
            Err(BookError::ParseError(_))
        ));
    }

    #[test]
    fn rejects_duplicate_zip_names_before_counting_unique_entries() {
        // ZipWriter prevents duplicates. Rename both local and central directory entries.
        let mut bytes = build_zip(&[("one.txt", b"1"), ("two.txt", b"2")]);
        while let Some(pos) = bytes.windows(7).position(|name| name == b"two.txt") {
            bytes[pos..pos + 7].copy_from_slice(b"one.txt");
        }
        let limits = ResourceLimits {
            max_zip_entries: 1,
            ..Default::default()
        };
        assert!(matches!(
            EpubArchive::open_bytes(bytes, limits),
            Err(BookError::InvalidArchive(reason)) if reason.contains("duplicate")
        ));
    }

    #[test]
    fn list_items_keep_nested_lists_and_paragraphs_in_reading_order() {
        let html = br#"<ol>
          <li>Before<ul><li>Nested</li></ul>After<p>First</p><p>Second</p></li>
          <li><p>Next</p><p>Last</p></li>
        </ol>"#;
        let limits = ResourceLimits::default();
        let archive = EpubArchive::open_bytes(build_zip(&[]), limits).unwrap();
        let doc = parse_xhtml_chapter("ch.xhtml", "", html, &archive, limits).unwrap();
        let texts: Vec<_> = doc.blocks.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Before", "Nested", "After", "First", "Second", "Next", "Last"
            ]
        );
        let markers: Vec<_> = doc
            .blocks
            .iter()
            .filter_map(|b| match b.kind {
                BlockKind::ListItem {
                    ordered,
                    index,
                    depth,
                } => Some((b.text.as_str(), ordered, index, depth)),
                _ => None,
            })
            .collect();
        assert_eq!(
            markers,
            [
                ("Before", true, 1, 0),
                ("Nested", false, 1, 1),
                ("Next", true, 2, 0)
            ]
        );
    }

    #[test]
    fn figures_preserve_multiple_images_and_explanatory_text() {
        let html = br#"<figure>
          <img src="a.png" alt="A"><img src="b.png" alt="B"><figcaption>Pair</figcaption>
        </figure>
        <figure>
          Before<img src="c.png" alt="C">After<figcaption>Single</figcaption>
        </figure>
        <figure><figcaption>Leading</figcaption><img src="d.png"></figure>"#;
        let limits = ResourceLimits::default();
        let archive = EpubArchive::open_bytes(build_zip(&[]), limits).unwrap();
        let doc = parse_xhtml_chapter("ch.xhtml", "", html, &archive, limits).unwrap();
        let content: Vec<_> = doc
            .blocks
            .iter()
            .map(|b| match &b.kind {
                BlockKind::Image(image) => image.resource_key.as_str(),
                _ => b.text.as_str(),
            })
            .collect();
        assert_eq!(
            content,
            [
                "a.png", "b.png", "Pair", "Before", "c.png", "After", "Single", "Leading", "d.png"
            ]
        );
    }

    #[test]
    fn nested_lists_flatten_at_the_configured_depth_without_losing_text() {
        let depth = 320;
        let html = format!(
            "<body>{}结尾{}</body>",
            "<ol><li>x".repeat(depth),
            "</li></ol>".repeat(depth)
        );
        // Both lists and list items can fall exactly on the limit.
        for max_dom_depth in [3, 4, ResourceLimits::default().max_dom_depth] {
            let limits = ResourceLimits {
                max_dom_depth,
                ..Default::default()
            };
            let archive = EpubArchive::open_bytes(build_zip(&[]), limits).unwrap();
            let doc = parse_xhtml_chapter("ch.xhtml", "", html.as_bytes(), &archive, limits)
                .expect("flatten nested lists");
            let visible_items = (max_dom_depth - 1) / 2;
            assert_eq!(doc.blocks.len(), visible_items + 1);
            assert!(matches!(
                doc.blocks[0].kind,
                BlockKind::ListItem {
                    ordered: true,
                    index: 1,
                    ..
                }
            ));
            let flat = &doc.blocks[visible_items];
            assert_eq!(flat.kind, BlockKind::Paragraph);
            assert_eq!(
                flat.text,
                format!("{}结尾", "x".repeat(depth - visible_items))
            );
        }
    }

    #[test]
    fn embedded_styles_apply_breaks_once_and_keep_block_and_inline_scales_separate() {
        let html = br#"<head><style><![CDATA[
            .hidden { display: none }
            section { page-break-before: always; text-align: center }
            .large { font-size: 1.5em }
        ]]></style></head><body>
          <style>span { font-size: 80% }</style>
          <section>
            <p class="hidden">invisible</p><p></p>
            <div><p class="large">A<strong>B</strong><span>C</span></p><p>second</p></div>
            <p>third</p>
          </section>
          <section><img src="a.png"><p>after</p></section>
          <div class="large"><p>inherited</p><p class="large">nested</p></div>
        </body>"#;
        let limits = ResourceLimits::default();
        let archive = EpubArchive::open_bytes(build_zip(&[]), limits).unwrap();
        let doc = parse_xhtml_chapter("ch.xhtml", "", html, &archive, limits).unwrap();
        assert_eq!(doc.blocks.len(), 7);
        let first = &doc.blocks[0];
        assert_eq!(first.text, "ABC");
        assert_eq!(first.style.align, TextAlign::Center);
        assert_eq!(first.style.relative_scale, 1.5);
        assert_eq!(first.spans.len(), 2);
        assert!(matches!(&first.spans[0], InlineSpan::Text { style, .. }
            if style.bold && style.scale_pct == 100));
        assert!(matches!(&first.spans[1], InlineSpan::Text { style, .. }
            if style.scale_pct == 80));
        for (i, block) in doc.blocks.iter().enumerate() {
            assert_eq!(block.style.page_break_before, i == 0 || i == 3);
        }
        assert_eq!(doc.blocks[5].style.relative_scale, 1.5);
        assert!(doc.blocks[5].spans.is_empty());
        assert_eq!(doc.blocks[6].style.relative_scale, 2.25);
        assert!(doc.blocks[6].spans.is_empty());
    }

    #[test]
    fn empty_anchor_ids_follow_the_next_visible_block() {
        let html = br#"<body><p>before</p>
          <a id="standalone">  </a>
          <p id="empty">  <span id="inner"></span>  </p>
          <p style="display:none">hidden</p>
          <section id="wrapper"><p id="target">A<a id="inside"></a>B</p></section>
          <a id="media"></a>   <img src="a.png">
        </body>"#;
        let limits = ResourceLimits::default();
        let archive = EpubArchive::open_bytes(build_zip(&[]), limits).unwrap();
        let doc = parse_xhtml_chapter("ch.xhtml", "", html, &archive, limits).unwrap();
        assert_eq!(doc.blocks.len(), 3);
        for id in ["standalone", "empty", "inner", "wrapper", "target"] {
            assert_eq!(doc.find_element_id(id), Some((1, 0)), "{id}");
        }
        assert_eq!(doc.find_element_id("inside"), Some((1, 1)));
        assert_eq!(doc.find_element_id("media"), Some((2, 0)));
    }

    #[test]
    fn opens_epub3_nav_and_maps_css_semantic_subset_while_stripping_colors_and_fonts() {
        let opf = r#"<?xml version="1.0" encoding="UTF-8"?>
<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>EPUB3 Spec Sample</dc:title>
  </metadata>
  <manifest>
    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="cov" href="img/cover.png" media-type="image/png" properties="cover-image"/>
    <item id="css" href="styles/main.css" media-type="text/css"/>
    <item id="ch1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine>
    <itemref idref="ch1"/>
  </spine>
</package>"#;

        let nav = r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
<body><nav epub:type="toc"><ol>
  <li><a href="text/ch1.xhtml#intro">Intro</a>
    <ol><li><a href="text/ch1.xhtml#code-sec">Code</a></li></ol>
  </li>
</ol></nav></body></html>"#;

        let css = r#"
          @import url("https://evil.example/track.css");
          p { color: #ff0000; background-color: yellow; font-family: "Comic Sans MS"; }
          .centered { text-align: center; text-indent: 0; margin-top: 2em; }
          .callout { border-left: 3px solid #999; }
          .hidden { display: none; }
          .emph { font-weight: 700; font-style: italic; text-decoration: underline line-through; }
          .new-page { page-break-before: always; }
        "#;

        let ch1 = r##"<!DOCTYPE html><html><head>
          <link rel="stylesheet" href="../styles/main.css"/>
          <script>alert('xss')</script>
        </head><body>
          <h1 id="intro">Heading One</h1>
          <p class="centered">Centered paragraph with <span class="emph">styled text</span> and <a epub:type="noteref" href="#fn1">[1]</a>.</p>
          <p class="hidden">Should never appear</p>
          <div class="callout"><p>Quoted via border-left.</p></div>
          <ul><li>Item A</li><li>Item B</li></ul>
          <pre id="code-sec"><code>fn main() { println!("hi"); }</code></pre>
          <hr/>
          <table><tr><th>Key</th><th>Val</th></tr><tr><td>A</td><td>1</td></tr></table>
          <figure>
            <svg viewBox="0 0 200 100"><image xlink:href="../img/cover.png" width="200" height="100"/></svg>
            <figcaption>Cover Caption</figcaption>
          </figure>
          <svg viewBox="0 0 50 50"><circle cx="25" cy="25" r="20"/></svg>
          <p class="new-page">Next page text</p>
        </body></html>"##;

        let bytes = build_zip(&[
            ("META-INF/container.xml", CONTAINER_XML.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/nav.xhtml", nav.as_bytes()),
            ("OEBPS/img/cover.png", b"\x89PNG\r\n\x1a\n"),
            ("OEBPS/styles/main.css", css.as_bytes()),
            ("OEBPS/text/ch1.xhtml", ch1.as_bytes()),
        ]);

        let book = EpubBook::from_bytes(bytes, ResourceLimits::default()).expect("open epub3");
        assert_eq!(book.metadata().epub_version.as_deref(), Some("3.0"));
        assert_eq!(
            book.metadata().cover_resource.as_deref(),
            Some("OEBPS/img/cover.png")
        );
        assert_eq!(book.toc()[0].title, "Intro");
        assert_eq!(book.toc()[0].fragment.as_deref(), Some("intro"));
        assert_eq!(
            book.toc()[0].children[0].fragment.as_deref(),
            Some("code-sec")
        );

        let doc = book.load_chapter(0).expect("load ch1");
        // Verify hidden & script stripped.
        assert!(
            !doc.blocks
                .iter()
                .any(|b| b.text.contains("Should never appear"))
        );
        assert!(!doc.blocks.iter().any(|b| b.text.contains("alert")));

        // Verify semantic blocks preserved.
        assert!(matches!(doc.blocks[0].kind, BlockKind::Heading(1)));
        assert_eq!(doc.blocks[1].style.align, TextAlign::Center);
        assert!(!doc.blocks[1].style.first_line_indent);
        assert_eq!(doc.blocks[1].style.margin_top, BlockSpacing::Large);
        assert!(doc.blocks[1].spans.iter().any(|s| matches!(
            s,
            InlineSpan::Text { style, .. } if style.bold && style.italic && style.underline && style.strikethrough
        )));
        assert!(doc.blocks[1].spans.iter().any(|s| matches!(
            s,
            InlineSpan::Link {
                is_footnote_ref: true,
                ..
            }
        )));

        assert!(
            doc.blocks
                .iter()
                .any(|b| matches!(b.kind, BlockKind::BlockQuote))
        );
        assert!(
            doc.blocks
                .iter()
                .any(|b| matches!(b.kind, BlockKind::ListItem { .. }))
        );
        assert!(
            doc.blocks
                .iter()
                .any(|b| matches!(b.kind, BlockKind::CodeBlock))
        );
        assert!(
            doc.blocks
                .iter()
                .any(|b| matches!(b.kind, BlockKind::ThematicBreak))
        );
        assert!(
            doc.blocks
                .iter()
                .any(|b| matches!(b.kind, BlockKind::SimpleTable { ref rows } if rows.len() == 2))
        );

        // `<svg><image>` unwrapped directly to bitmap (`is_svg == false`) with caption!
        assert!(doc.blocks.iter().any(|b| matches!(
            &b.kind,
            BlockKind::Image(img)
                if !img.is_svg
                    && img.resource_key == "OEBPS/img/cover.png"
                    && img.caption.as_deref() == Some("Cover Caption")
        )));
        // Pure vector `<svg>` preserved with `is_svg == true` and `inline_svg`.
        assert!(doc.blocks.iter().any(|b| matches!(
            &b.kind,
            BlockKind::Image(img) if img.is_svg && img.inline_svg.as_deref().is_some_and(|s| s.contains("<circle"))
        )));
        assert!(doc.blocks.last().unwrap().style.page_break_before);
    }

    #[test]
    fn enforces_resource_limits_path_traversal_and_dom_guards() {
        // 1. Path traversal & external URI rejection.
        assert!(matches!(
            resolve_relative_href("OEBPS/Text/ch1.xhtml", "../../../etc/passwd"),
            Err(BookError::PathTraversal(_))
        ));
        assert!(matches!(
            resolve_relative_href("OEBPS/Text/ch1.xhtml", "%2e%2e/%2e%2e/%2e%2e/secret"),
            Err(BookError::PathTraversal(_))
        ));
        assert!(matches!(
            resolve_relative_href("OEBPS/Text/ch1.xhtml", "https://example.com/a.jpg"),
            Err(BookError::ExternalAccessDenied(_))
        ));
        assert!(matches!(
            resolve_relative_href("OEBPS/Text/ch1.xhtml", "file:///etc/passwd"),
            Err(BookError::ExternalAccessDenied(_))
        ));
        assert!(matches!(
            resolve_relative_href("OEBPS/Text/ch1.xhtml", "javascript:alert(1)"),
            Err(BookError::ExternalAccessDenied(_))
        ));

        // 2. ZIP entry limit.
        let tiny_zip = build_zip(&[("a", b"1"), ("b", b"2"), ("c", b"3")]);
        let limits = ResourceLimits {
            max_zip_entries: 2,
            ..Default::default()
        };
        assert!(matches!(
            EpubBook::from_bytes(tiny_zip, limits),
            Err(BookError::ResourceLimitExceeded {
                kind: ResourceLimitKind::ZipEntryCount,
                ..
            })
        ));

        // 3. Exact limit + 1 byte rejection for XHTML & resource & total decompressed budget.
        let opf = r#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
          <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>Lim</dc:title></metadata>
          <manifest>
            <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
            <item id="img1" href="big.bin" media-type="application/octet-stream"/>
          </manifest>
          <spine><itemref idref="ch1"/></spine>
        </package>"#;
        let big_xhtml = format!("<html><body><p>{}</p></body></html>", "x".repeat(2048));
        let big_res = vec![b'R'; 4096];
        let epub_bytes = build_zip(&[
            ("META-INF/container.xml", CONTAINER_XML.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/ch1.xhtml", big_xhtml.as_bytes()),
            ("OEBPS/big.bin", &big_res),
        ]);

        let xhtml_limits = ResourceLimits {
            max_xhtml_bytes: 1024,
            ..Default::default()
        };
        let book = EpubBook::from_bytes(epub_bytes.clone(), xhtml_limits).unwrap();
        assert!(matches!(
            book.load_chapter(0),
            Err(BookError::ResourceLimitExceeded {
                kind: ResourceLimitKind::XhtmlBytes,
                ..
            })
        ));

        let res_limits = ResourceLimits {
            max_resource_bytes: 2048,
            ..Default::default()
        };
        let book = EpubBook::from_bytes(epub_bytes.clone(), res_limits).unwrap();
        assert!(matches!(
            book.load_resource("OEBPS/big.bin"),
            Err(BookError::ResourceLimitExceeded {
                kind: ResourceLimitKind::ResourceBytes,
                ..
            })
        ));

        let total_limits = ResourceLimits {
            max_total_decompressed_bytes: 3500,
            ..Default::default()
        };
        let book = EpubBook::from_bytes(epub_bytes, total_limits).unwrap();
        let _ = book.load_chapter(0).unwrap();
        assert!(matches!(
            book.load_resource("OEBPS/big.bin"),
            Err(BookError::ResourceLimitExceeded {
                kind: ResourceLimitKind::TotalDecompressedBytes,
                ..
            })
        ));

        // 4. Deep DOM > 256 levels does not stack overflow and safely flattens; node limit triggers cleanly.
        let deep_html = format!(
            "<html><body>{}深层文本{}</body></html>",
            "<div>".repeat(320),
            "</div>".repeat(320)
        );
        let deep_epub = build_zip(&[
            ("META-INF/container.xml", CONTAINER_XML.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/ch1.xhtml", deep_html.as_bytes()),
        ]);
        let book = EpubBook::from_bytes(deep_epub.clone(), ResourceLimits::default()).unwrap();
        let doc = book.load_chapter(0).expect("deep DOM safely flattened");
        assert!(doc.blocks.iter().any(|b| b.text.contains("深层文本")));

        let node_limits = ResourceLimits {
            max_dom_nodes: 100,
            ..Default::default()
        };
        let book_limited = EpubBook::from_bytes(deep_epub, node_limits).unwrap();
        assert!(matches!(
            book_limited.load_chapter(0),
            Err(BookError::ResourceLimitExceeded {
                kind: ResourceLimitKind::DomNodeCount,
                ..
            })
        ));
    }

    #[test]
    fn splits_2mib_chapter_and_punctuationless_huge_paragraph() {
        let opf = r#"<package version="3.0" xmlns="http://www.idpf.org/2007/opf">
          <metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>2MiB</dc:title></metadata>
          <manifest><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest>
          <spine><itemref idref="ch1"/></spine>
        </package>"#;

        // 2.1 MiB chapter containing a giant punctuationless paragraph + normal paragraphs.
        let giant_p = "无标点超级长段落测试Abc👨‍👩‍👧‍👦".repeat(60_000); // ~2.2 MiB!
        assert!(giant_p.len() > 2 * 1024 * 1024);
        let ch1 = format!(
            "<html><body><h1>巨章</h1><p id=\"giant\">{giant_p}</p><p id=\"tail\">结尾段落。</p></body></html>"
        );
        let bytes = build_zip(&[
            ("META-INF/container.xml", CONTAINER_XML.as_bytes()),
            ("OEBPS/content.opf", opf.as_bytes()),
            ("OEBPS/ch1.xhtml", ch1.as_bytes()),
        ]);

        let book = EpubBook::from_bytes(bytes, ResourceLimits::default()).unwrap();
        let doc = book.load_chapter(0).expect("parse 2MiB chapter");
        assert!(doc.total_text_bytes() > 2 * 1024 * 1024);
        assert!(doc.virtual_chunks.len() >= 10);
        assert!(
            doc.virtual_chunks
                .iter()
                .all(|c| c.byte_len <= VIRTUAL_CHAPTER_CHUNK_BYTES + 4096)
        );

        // Verify original block_index (1) and base_byte_offset continuity across all sub-chunks.
        let giant_chunks: Vec<_> = doc.blocks.iter().filter(|b| b.block_index == 1).collect();
        assert!(giant_chunks.len() > 500);
        let mut rebuilt = String::new();
        for c in &giant_chunks {
            assert_eq!(c.base_byte_offset as usize, rebuilt.len());
            rebuilt.push_str(&c.text);
        }
        assert_eq!(rebuilt, giant_p);
        assert_eq!(doc.find_element_id("giant"), Some((1, 0)));
        assert_eq!(doc.find_element_id("tail"), Some((2, 0)));
    }

    #[test]
    fn body_css_align_hints_and_indent_rules_match_epub_conventions() {
        let html = r#"<html xmlns:epub="http://www.idpf.org/2007/ops"><head><style>
            body { text-align: justify; text-indent: 2em; }
            h1 + p { text-indent: 0; }
            .center { text-align: center; }
            nav[epub|type~="toc"] ol { text-align: left; }
        </style></head><body>
            <h1>Chapter</h1>
            <p>First paragraph after heading should not indent.</p>
            <p>Second paragraph inherits body justify and indent.</p>
            <p class="center">居中段落不应缩进</p>
            <p>&emsp;&emsp;自带全角缩进的段落</p>
            <p>&nbsp;&nbsp;自带不断行空格缩进</p>
            <div align="right"><p>Legacy right align</p></div>
            <nav epub:type="toc" class="center"><ol><li><a href="ch1.xhtml">Entry</a></li></ol></nav>
        </body></html>"#
            .as_bytes();
        let limits = ResourceLimits::default();
        let archive = EpubArchive::open_bytes(build_zip(&[]), limits).unwrap();
        let doc = parse_xhtml_chapter("ch.xhtml", "", html, &archive, limits).unwrap();

        assert_eq!(doc.blocks.len(), 8);
        // 1: p after h1 -> justify from body, text-indent: 0 from h1 + p
        assert_eq!(doc.blocks[1].style.align, TextAlign::Justify);
        assert!(!doc.blocks[1].style.first_line_indent);
        // 2: second p -> inherits body justify and text-indent: 2em
        assert_eq!(doc.blocks[2].style.align, TextAlign::Justify);
        assert!(doc.blocks[2].style.first_line_indent);
        // 3: centered CJK -> center align, no first-line indent
        assert_eq!(doc.blocks[3].style.align, TextAlign::Center);
        assert!(!doc.blocks[3].style.first_line_indent);
        // 4 & 5: literal &emsp; and &nbsp;&nbsp; -> no double indent
        assert!(!doc.blocks[4].style.first_line_indent);
        assert!(!doc.blocks[5].style.first_line_indent);
        // 6: legacy HTML align="right" -> Right align, no first-line indent
        assert_eq!(doc.blocks[6].style.align, TextAlign::Right);
        assert!(!doc.blocks[6].style.first_line_indent);
        // 7: nav[epub|type~="toc"] ol overrides .center -> Left align on ListItem
        assert!(matches!(
            doc.blocks[7].kind,
            BlockKind::ListItem {
                ordered: true,
                index: 1,
                depth: 0
            }
        ));
        assert_eq!(doc.blocks[7].style.align, TextAlign::Left);
    }

    #[test]
    fn unset_inherits_alignment_and_indent_after_the_cascade() {
        let html = br#"<style>
            html { text-align: justify; text-indent: 2em }
            body, p { text-align: right; text-indent: 0 }
            .reset { text-align: unset; text-indent: unset }
            #explicit { text-align: left; text-indent: 0 }
        </style><body class="reset" align="center">
            <p class="reset" align="right">Class wins</p>
            <p style="text-align: left; text-align: unset; text-indent: 0; text-indent: unset">Inline wins</p>
            <p class="reset" id="explicit">ID wins</p>
            <p class="reset" style="text-align: initial; text-indent: initial">Initial</p>
            <div style="text-align: center"><p class="reset">Centered</p></div>
        </body>"#;
        let limits = ResourceLimits::default();
        let archive = EpubArchive::open_bytes(build_zip(&[]), limits).unwrap();
        let doc = parse_xhtml_chapter("ch.xhtml", "", html, &archive, limits).unwrap();
        let styles: Vec<_> = doc
            .blocks
            .iter()
            .map(|b| (b.style.align, b.style.first_line_indent))
            .collect();
        assert_eq!(
            styles,
            [
                (TextAlign::Justify, true),
                (TextAlign::Justify, true),
                (TextAlign::Left, false),
                (TextAlign::Start, false),
                (TextAlign::Center, false),
            ]
        );
    }

    #[test]
    fn xhtml_self_closing_non_void_tags_do_not_leak_styles_or_pre() {
        let html = br#"<?xml version='1.0' encoding='utf-8'?>
        <html xmlns="http://www.w3.org/1999/xhtml"><head>
          <title/>
          <script src="unused.js"/>
          <style>body { text-align: justify; } h1 { text-align: center; }</style>
        </head><body>
          <div style="text-align:center"/>
          <pre/>
          <h1><a id="ch1"/>Title</h1>
          <ol class="toc">
            <li><i/>First item</li>
            <li>Second item</li>
          </ol>
          <p><span class="empty"/>Body paragraph</p>
          <svg viewBox="0 0 10 10"><defs/><circle cx="5" cy="5" r="4"/></svg>
        </body></html>"#;
        let limits = ResourceLimits::default();
        let archive = EpubArchive::open_bytes(build_zip(&[]), limits).unwrap();
        let doc = parse_xhtml_chapter("ch.xhtml", "Fallback", html, &archive, limits).unwrap();

        assert!(matches!(doc.blocks[0].kind, BlockKind::Heading(1)));
        assert_eq!(doc.blocks[0].text, "Title");
        assert_eq!(doc.blocks[0].style.align, TextAlign::Center);
        assert_eq!(doc.find_element_id("ch1"), Some((0, 0)));

        // `<div style="text-align:center"/>` and `<pre/>` must NOT leak into the list or paragraphs.
        assert!(matches!(
            doc.blocks[1].kind,
            BlockKind::ListItem {
                ordered: true,
                index: 1,
                depth: 0
            }
        ));
        assert_eq!(doc.blocks[1].style.align, TextAlign::Justify);
        assert!(
            doc.blocks[1].spans.is_empty(),
            "`<i/>` must not italicize following text"
        );
        assert_eq!(doc.blocks[2].style.align, TextAlign::Justify);
        assert!(matches!(doc.blocks[3].kind, BlockKind::Paragraph));
        assert_eq!(doc.blocks[3].text, "Body paragraph");
        assert_eq!(doc.blocks[3].style.align, TextAlign::Justify);
        assert!(matches!(
            &doc.blocks[4].kind,
            BlockKind::Image(img) if img.is_svg && img.inline_svg.as_deref().is_some_and(|s| s.contains("<circle"))
        ));
    }
}
