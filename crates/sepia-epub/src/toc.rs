use std::collections::HashMap;

use roxmltree::{Document, Node, ParsingOptions};
use sepia_core::{BookError, SpineItem, TocItem};

use crate::dom::{DomTree, NodeId, parse_html};
use crate::limits::{ResourceLimits, resolve_relative_href};

/// Parses an EPUB 2 `toc.ncx` document into a nested `TocItem` tree.
pub fn parse_ncx(
    xml: &str,
    ncx_path: &str,
    spine_map: &HashMap<String, usize>,
) -> Result<Vec<TocItem>, BookError> {
    // EPUB 2 commonly declares the NISO NCX DTD. Never resolve external entities.
    let options = ParsingOptions {
        allow_dtd: true,
        entity_resolver: None,
        ..Default::default()
    };
    let doc = Document::parse_with_options(xml, options)
        .map_err(|e| BookError::ParseError(format!("invalid NCX ({ncx_path}): {e}")))?;

    let Some(nav_map) = doc
        .descendants()
        .find(|n| n.is_element() && n.tag_name().name() == "navMap")
    else {
        return Ok(Vec::new());
    };

    let mut items = Vec::new();
    for child in nav_map
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "navPoint")
    {
        if let Some(item) = parse_ncx_nav_point(child, ncx_path, spine_map, 0) {
            items.push(item);
        }
    }
    Ok(items)
}

fn parse_ncx_nav_point(
    node: Node<'_, '_>,
    ncx_path: &str,
    spine_map: &HashMap<String, usize>,
    depth: usize,
) -> Option<TocItem> {
    if depth > 32 {
        return None;
    }

    let title = node
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "navLabel")
        .and_then(|label| {
            label
                .descendants()
                .find(|n| n.is_element() && n.tag_name().name() == "text")
        })
        .and_then(|t| t.text())
        .map(collapse_whitespace)
        .unwrap_or_default();

    let raw_src = node
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "content")
        .and_then(|c| c.attribute("src"))
        .unwrap_or("");

    let (href, fragment) = if raw_src.is_empty() {
        (String::new(), None)
    } else {
        resolve_relative_href(ncx_path, raw_src).unwrap_or_default()
    };
    let spine_index = lookup_spine(spine_map, &href);

    let mut children = Vec::new();
    for child in node
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "navPoint")
    {
        if let Some(item) = parse_ncx_nav_point(child, ncx_path, spine_map, depth + 1) {
            children.push(item);
        }
    }

    if title.is_empty() && href.is_empty() && children.is_empty() {
        return None;
    }
    let display_title = if title.is_empty() {
        href.rsplit('/').next().unwrap_or("章节").to_string()
    } else {
        title
    };

    Some(TocItem {
        title: display_title,
        href,
        fragment,
        spine_index,
        children,
    })
}

/// Parses an EPUB 3 `nav` XHTML document (`<nav epub:type="toc">` or `role="doc-toc"`).
pub fn parse_epub3_nav(
    html: &str,
    nav_path: &str,
    spine_map: &HashMap<String, usize>,
    limits: ResourceLimits,
) -> Result<Vec<TocItem>, BookError> {
    let dom = parse_html(html, limits, nav_path)?;

    // Prefer `<nav epub:type="toc">` or `<nav role="doc-toc">`; fall back to first `<nav>` with `<ol>`.
    let mut toc_nav: Option<NodeId> = None;
    let mut fallback_nav: Option<NodeId> = None;

    for (id, node) in dom.nodes.iter().enumerate() {
        if node.tag_name() == Some("nav") {
            let is_toc = node.attr_local("type").is_some_and(|v| {
                v.split_whitespace()
                    .any(|tok| tok.eq_ignore_ascii_case("toc"))
            }) || node.attr("role").is_some_and(|v| {
                v.split_whitespace()
                    .any(|tok| tok.eq_ignore_ascii_case("doc-toc"))
            });
            if is_toc {
                toc_nav = Some(id);
                break;
            }
            if fallback_nav.is_none() && find_direct_child_tag(&dom, id, "ol").is_some() {
                fallback_nav = Some(id);
            }
        }
    }

    let Some(nav_id) = toc_nav.or(fallback_nav) else {
        return Ok(Vec::new());
    };
    let Some(ol_id) = find_descendant_tag(&dom, nav_id, "ol", 6) else {
        return Ok(Vec::new());
    };
    Ok(parse_nav_ol(&dom, ol_id, nav_path, spine_map, 0))
}

fn parse_nav_ol(
    dom: &DomTree,
    ol_id: NodeId,
    nav_path: &str,
    spine_map: &HashMap<String, usize>,
    depth: usize,
) -> Vec<TocItem> {
    if depth > 32 {
        return Vec::new();
    }
    let mut items = Vec::new();
    for &child_id in &dom.node(ol_id).children {
        if dom.node(child_id).tag_name() != Some("li") {
            continue;
        }
        if let Some(item) = parse_nav_li(dom, child_id, nav_path, spine_map, depth) {
            items.push(item);
        }
    }
    items
}

fn parse_nav_li(
    dom: &DomTree,
    li_id: NodeId,
    nav_path: &str,
    spine_map: &HashMap<String, usize>,
    depth: usize,
) -> Option<TocItem> {
    let mut title = String::new();
    let mut href = String::new();
    let mut fragment = None;
    let mut children = Vec::new();

    for &child_id in &dom.node(li_id).children {
        let child = dom.node(child_id);
        match child.tag_name() {
            Some("a") if title.is_empty() && href.is_empty() => {
                title = collapse_whitespace(&dom.collect_text(child_id, 16));
                if let Some(raw_href) = child.attr("href")
                    && let Ok((resolved_href, frag)) = resolve_relative_href(nav_path, raw_href)
                {
                    href = resolved_href;
                    fragment = frag;
                }
            }
            Some("span") if title.is_empty() => {
                title = collapse_whitespace(&dom.collect_text(child_id, 16));
            }
            Some("ol") => {
                children.extend(parse_nav_ol(dom, child_id, nav_path, spine_map, depth + 1));
            }
            _ => {}
        }
    }

    if title.is_empty() && href.is_empty() && children.is_empty() {
        return None;
    }

    let spine_index = lookup_spine(spine_map, &href);
    let display_title = if title.is_empty() {
        href.rsplit('/').next().unwrap_or("章节").to_string()
    } else {
        title
    };

    Some(TocItem {
        title: display_title,
        href,
        fragment,
        spine_index,
        children,
    })
}

/// Builds a fallback flat TOC from spine entries when neither NCX nor NAV is available.
pub fn fallback_toc_from_spine(spine: &[SpineItem]) -> Vec<TocItem> {
    spine
        .iter()
        .map(|s| TocItem {
            title: format!("第 {} 章", s.index + 1),
            href: s.href.clone(),
            fragment: None,
            spine_index: Some(s.index),
            children: Vec::new(),
        })
        .collect()
}

fn lookup_spine(spine_map: &HashMap<String, usize>, href: &str) -> Option<usize> {
    if href.is_empty() {
        return None;
    }
    spine_map
        .get(href)
        .or_else(|| spine_map.get(&href.to_ascii_lowercase()))
        .copied()
}

fn find_direct_child_tag(dom: &DomTree, parent: NodeId, tag: &str) -> Option<NodeId> {
    dom.node(parent)
        .children
        .iter()
        .copied()
        .find(|&id| dom.node(id).tag_name() == Some(tag))
}

fn find_descendant_tag(dom: &DomTree, root: NodeId, tag: &str, max_depth: usize) -> Option<NodeId> {
    let mut stack = vec![(root, 0usize)];
    while let Some((id, depth)) = stack.pop() {
        if id != root && dom.node(id).tag_name() == Some(tag) {
            return Some(id);
        }
        if depth < max_depth {
            for &c in dom.node(id).children.iter().rev() {
                stack.push((c, depth + 1));
            }
        }
    }
    None
}

fn collapse_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = true;
    for ch in s.chars() {
        if ch.is_whitespace() && ch != '\u{3000}' {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out.trim().to_string()
}
