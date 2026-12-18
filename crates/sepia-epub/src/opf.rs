use std::collections::HashMap;

use roxmltree::Document;
use sepia_core::{BookError, BookMetadata, SpineItem};

use crate::archive::EpubArchive;
use crate::limits::{normalize_archive_root_path, resolve_relative_href};

#[derive(Debug, Clone)]
pub struct ManifestItem {
    pub id: String,
    pub href: String,
    pub media_type: String,
    pub properties: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ParsedOpf {
    pub opf_path: String,
    pub metadata: BookMetadata,
    pub manifest: HashMap<String, ManifestItem>,
    pub spine: Vec<SpineItem>,
    pub nav_href: Option<String>,
    pub ncx_href: Option<String>,
    pub cover_image_href: Option<String>,
    pub cover_doc_href: Option<String>,
}

/// Parses `META-INF/container.xml` to locate the package OPF path.
pub fn parse_container_xml(xml: &str) -> Result<String, BookError> {
    let doc = Document::parse(xml)
        .map_err(|e| BookError::ParseError(format!("invalid container.xml: {e}")))?;

    for node in doc.descendants() {
        if node.is_element()
            && node.tag_name().name() == "rootfile"
            && let Some(full_path) = node.attribute("full-path")
        {
            return normalize_archive_root_path(full_path);
        }
    }
    Err(BookError::ParseError(
        "container.xml missing <rootfile full-path=...>".into(),
    ))
}

/// Parses the OPF package document for both EPUB 2 and EPUB 3.
pub fn parse_opf(
    opf_path: &str,
    xml: &str,
    archive: &EpubArchive,
) -> Result<ParsedOpf, BookError> {
    let doc = Document::parse(xml)
        .map_err(|e| BookError::ParseError(format!("invalid OPF ({opf_path}): {e}")))?;

    let package = doc
        .root_element();
    let epub_version = package.attribute("version").map(str::to_string);

    let mut title = String::new();
    let mut authors = Vec::new();
    let mut language = None;
    let mut identifier = None;
    let mut meta_cover_id: Option<String> = None;

    if let Some(meta_node) = package
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "metadata")
    {
        for child in meta_node.children().filter(|n| n.is_element()) {
            let name = child.tag_name().name();
            match name {
                "title" if title.is_empty() => {
                    if let Some(t) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        title = t.to_string();
                    }
                }
                "creator" => {
                    if let Some(a) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        authors.push(a.to_string());
                    }
                }
                "language" if language.is_none() => {
                    if let Some(l) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        language = Some(l.to_string());
                    }
                }
                "identifier" if identifier.is_none() => {
                    if let Some(id) = child.text().map(str::trim).filter(|s| !s.is_empty()) {
                        identifier = Some(id.to_string());
                    }
                }
                "meta"
                    if child
                        .attribute("name")
                        .is_some_and(|n| n.eq_ignore_ascii_case("cover")) =>
                {
                    if let Some(content) = child
                        .attribute("content")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        meta_cover_id = Some(content.to_string());
                    }
                }
                _ => {}
            }
        }
    }

    let mut manifest: HashMap<String, ManifestItem> = HashMap::new();
    let mut nav_href: Option<String> = None;
    let mut ncx_fallback_href: Option<String> = None;
    let mut cover_image_href: Option<String> = None;

    if let Some(manifest_node) = package
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "manifest")
    {
        for item in manifest_node
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "item")
        {
            let Some(id) = item.attribute("id") else {
                continue;
            };
            let Some(raw_href) = item.attribute("href") else {
                continue;
            };
            let media_type = item.attribute("media-type").unwrap_or("").to_string();
            let Ok((href, _)) = resolve_relative_href(opf_path, raw_href) else {
                continue;
            };
            let properties: Vec<String> = item
                .attribute("properties")
                .map(|p| p.split_whitespace().map(str::to_string).collect())
                .unwrap_or_default();

            if nav_href.is_none() && properties.iter().any(|p| p == "nav") {
                nav_href = Some(href.clone());
            }
            if cover_image_href.is_none() && properties.iter().any(|p| p == "cover-image") {
                cover_image_href = Some(href.clone());
            }
            if ncx_fallback_href.is_none()
                && media_type.eq_ignore_ascii_case("application/x-dtbncx+xml")
            {
                ncx_fallback_href = Some(href.clone());
            }

            manifest.insert(
                id.to_string(),
                ManifestItem {
                    id: id.to_string(),
                    href,
                    media_type,
                    properties,
                },
            );
        }
    }

    let mut spine: Vec<SpineItem> = Vec::new();
    let mut non_linear_fallback: Vec<SpineItem> = Vec::new();
    let mut ncx_href: Option<String> = None;

    if let Some(spine_node) = package
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "spine")
    {
        if let Some(toc_id) = spine_node.attribute("toc")
            && let Some(item) = manifest.get(toc_id)
        {
            ncx_href = Some(item.href.clone());
        }

        for itemref in spine_node
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "itemref")
        {
            let Some(idref) = itemref.attribute("idref") else {
                continue;
            };
            let Some(item) = manifest.get(idref) else {
                continue;
            };
            let linear = !itemref
                .attribute("linear")
                .is_some_and(|v| v.eq_ignore_ascii_case("no"));
            let uncompressed_bytes = archive.uncompressed_size(&item.href).unwrap_or(0);
            let entry = SpineItem {
                index: 0,
                idref: idref.to_string(),
                href: item.href.clone(),
                media_type: item.media_type.clone(),
                uncompressed_bytes,
            };
            if linear {
                spine.push(entry);
            } else {
                non_linear_fallback.push(entry);
            }
        }
    }

    if spine.is_empty() {
        spine = non_linear_fallback;
    }
    for (idx, item) in spine.iter_mut().enumerate() {
        item.index = idx;
    }

    if ncx_href.is_none() {
        ncx_href = ncx_fallback_href;
    }

    // Cover resolution for EPUB 2 (`<meta name="cover">` and `<guide type="cover">`).
    let mut cover_doc_href: Option<String> = None;
    if cover_image_href.is_none()
        && let Some(cover_id) = meta_cover_id.as_deref()
    {
        if let Some(item) = manifest.get(cover_id) {
            if is_image_media_type(&item.media_type) {
                cover_image_href = Some(item.href.clone());
            } else if is_xhtml_media_type(&item.media_type) {
                cover_doc_href = Some(item.href.clone());
            }
        } else if let Ok((resolved, _)) = resolve_relative_href(opf_path, cover_id)
            && archive.contains(&resolved)
        {
            cover_image_href = Some(resolved);
        }
    }

    if cover_image_href.is_none()
        && cover_doc_href.is_none()
        && let Some(guide_node) = package
            .children()
            .find(|n| n.is_element() && n.tag_name().name() == "guide")
    {
        for reference in guide_node
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "reference")
        {
            if reference
                .attribute("type")
                .is_some_and(|t| t.eq_ignore_ascii_case("cover"))
                && let Some(raw_href) = reference.attribute("href")
                && let Ok((href, _)) = resolve_relative_href(opf_path, raw_href)
            {
                let is_img = manifest
                    .values()
                    .find(|m| m.href == href)
                    .is_some_and(|m| is_image_media_type(&m.media_type));
                if is_img {
                    cover_image_href = Some(href);
                } else {
                    cover_doc_href = Some(href);
                }
                break;
            }
        }
    }

    if title.is_empty() {
        title = "未命名电子书".to_string();
    }

    let metadata = BookMetadata {
        title,
        authors,
        language,
        identifier,
        cover_resource: cover_image_href.clone(),
        epub_version,
    };

    Ok(ParsedOpf {
        opf_path: opf_path.to_string(),
        metadata,
        manifest,
        spine,
        nav_href,
        ncx_href,
        cover_image_href,
        cover_doc_href,
    })
}

fn is_image_media_type(media_type: &str) -> bool {
    let lower = media_type.to_ascii_lowercase();
    lower.starts_with("image/")
}

fn is_xhtml_media_type(media_type: &str) -> bool {
    let lower = media_type.to_ascii_lowercase();
    lower.contains("xhtml") || lower.contains("html")
}
