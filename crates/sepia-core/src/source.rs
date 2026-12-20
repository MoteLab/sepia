use std::fmt;
use std::sync::Arc;

use crate::ChapterDoc;

/// Maximum pixels allowed when decoding a single image (32 million pixels, per §4.2).
pub const MAX_IMAGE_PIXELS: u64 = 32_000_000;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BookMetadata {
    pub title: String,
    pub authors: Vec<String>,
    pub language: Option<String>,
    pub identifier: Option<String>,
    /// Normalized internal archive path to cover image (raster or SVG), if present.
    pub cover_resource: Option<String>,
    pub epub_version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpineItem {
    pub index: usize,
    pub idref: String,
    /// Normalized internal archive path (e.g. `OEBPS/Text/ch01.xhtml`).
    pub href: String,
    pub media_type: String,
    /// Uncompressed size in bytes from ZIP central directory (zero-decompression weight).
    pub uncompressed_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TocItem {
    pub title: String,
    /// Normalized internal archive path without `#fragment`.
    pub href: String,
    pub fragment: Option<String>,
    pub spine_index: Option<usize>,
    pub children: Vec<TocItem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedHref {
    pub spine_href: String,
    pub spine_index: Option<usize>,
    pub fragment: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResourceData {
    pub key: String,
    pub media_type: Option<String>,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceLimitKind {
    ZipEntryCount,
    XhtmlBytes,
    ResourceBytes,
    TotalDecompressedBytes,
    ImagePixels,
    DomDepth,
    DomNodeCount,
    DomTextBytes,
}

#[derive(Debug)]
pub enum BookError {
    Io(std::io::Error),
    InvalidArchive(String),
    UnsupportedFormat(String),
    NotFound(String),
    ParseError(String),
    PathTraversal(String),
    ExternalAccessDenied(String),
    ResourceLimitExceeded {
        kind: ResourceLimitKind,
        limit: u64,
        actual: Option<u64>,
        context: String,
    },
}

impl fmt::Display for BookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BookError::Io(e) => write!(f, "I/O error: {e}"),
            BookError::InvalidArchive(msg) => write!(f, "Invalid archive: {msg}"),
            BookError::UnsupportedFormat(msg) => write!(f, "Unsupported format: {msg}"),
            BookError::NotFound(msg) => write!(f, "Resource not found: {msg}"),
            BookError::ParseError(msg) => write!(f, "Parse error: {msg}"),
            BookError::PathTraversal(path) => write!(f, "Path traversal blocked: {path}"),
            BookError::ExternalAccessDenied(uri) => {
                write!(f, "External/network/script URI blocked: {uri}")
            }
            BookError::ResourceLimitExceeded {
                kind,
                limit,
                actual,
                context,
            } => match actual {
                Some(v) => write!(
                    f,
                    "Resource limit exceeded ({kind:?}): {v} > {limit} ({context})"
                ),
                None => write!(
                    f,
                    "Resource limit exceeded ({kind:?}): > {limit} ({context})"
                ),
            },
        }
    }
}

impl std::error::Error for BookError {}

impl From<std::io::Error> for BookError {
    fn from(value: std::io::Error) -> Self {
        BookError::Io(value)
    }
}

/// Format-agnostic book abstraction (v1 implements EPUB 2/3 in `sepia-epub`).
pub trait BookSource: Send + Sync {
    fn metadata(&self) -> &BookMetadata;
    fn toc(&self) -> &[TocItem];
    fn spine(&self) -> &[SpineItem];

    /// Per-image decode budget for illustrations and cover thumbnails.
    fn max_image_pixels(&self) -> u64 {
        MAX_IMAGE_PIXELS
    }

    /// Speculation should leave enough session budget for explicit navigation.
    fn load_background_chapter(&self, index: usize) -> Result<ChapterDoc, BookError> {
        self.load_chapter(index)
    }

    /// Zero-decompression estimated chapter weights (uncompressed XHTML sizes from ZIP directory).
    fn estimated_chapter_weights(&self) -> Vec<u64> {
        self.spine()
            .iter()
            .map(|s| s.uncompressed_bytes.max(1))
            .collect()
    }

    fn load_chapter(&self, spine_idx: usize) -> Result<ChapterDoc, BookError>;
    /// Read a normalized internal noteref target, including files outside the spine.
    fn load_footnote(&self, target: &str) -> Result<String, BookError> {
        Err(BookError::NotFound(target.to_owned()))
    }

    fn load_resource(&self, key: &str) -> Result<ResourceData, BookError>;
    fn resolve_href(&self, from_spine: usize, href: &str) -> Option<ResolvedHref>;

    fn spine_index_for_href(&self, spine_href: &str) -> Option<usize> {
        self.spine().iter().position(|item| item.href == spine_href)
    }
}

/// Simple in-memory plain-text adapter so v0.0 sample fixtures share the exact same `BookSource` path.
pub struct PlainTextBook {
    metadata: BookMetadata,
    spine: Vec<SpineItem>,
    toc: Vec<TocItem>,
    chapters: Vec<Arc<ChapterDoc>>,
}

impl PlainTextBook {
    pub fn single_chapter(
        title: impl Into<String>,
        file_name: impl Into<String>,
        raw: &str,
    ) -> Self {
        let title = title.into();
        let href = file_name.into();
        let doc = Arc::new(ChapterDoc::from_plain_text(&href, &title, raw));
        let bytes = raw.len() as u64;
        Self {
            metadata: BookMetadata {
                title: title.clone(),
                ..Default::default()
            },
            spine: vec![SpineItem {
                index: 0,
                idref: "ch0".into(),
                href: href.clone(),
                media_type: "text/plain".into(),
                uncompressed_bytes: bytes,
            }],
            toc: vec![TocItem {
                title,
                href,
                fragment: None,
                spine_index: Some(0),
                children: Vec::new(),
            }],
            chapters: vec![doc],
        }
    }
}

impl BookSource for PlainTextBook {
    fn metadata(&self) -> &BookMetadata {
        &self.metadata
    }

    fn toc(&self) -> &[TocItem] {
        &self.toc
    }

    fn spine(&self) -> &[SpineItem] {
        &self.spine
    }

    fn load_chapter(&self, spine_idx: usize) -> Result<ChapterDoc, BookError> {
        self.chapters
            .get(spine_idx)
            .map(|c| (**c).clone())
            .ok_or_else(|| BookError::NotFound(format!("spine index {spine_idx}")))
    }

    fn load_resource(&self, key: &str) -> Result<ResourceData, BookError> {
        Err(BookError::NotFound(key.to_string()))
    }

    fn resolve_href(&self, _from_spine: usize, href: &str) -> Option<ResolvedHref> {
        let (path, frag) = match href.split_once('#') {
            Some((p, f)) => (p, (!f.is_empty()).then(|| f.to_string())),
            None => (href, None),
        };
        let idx = self.spine.iter().position(|s| s.href == path)?;
        Some(ResolvedHref {
            spine_href: self.spine[idx].href.clone(),
            spine_index: Some(idx),
            fragment: frag,
        })
    }
}
