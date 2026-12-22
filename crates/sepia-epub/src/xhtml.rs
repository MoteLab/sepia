use std::borrow::Cow;
use std::sync::Arc;

use sepia_core::{
    BlockKind, BlockSpacing, BlockStyle, BookError, ChapterDoc, ImageBlockData, InlineSpan,
    InlineStyle, ResourceLimitKind, TextAlign, TextBlock, has_cjk,
};

use crate::archive::EpubArchive;
use crate::css::{CssProps, StyleSheet, compute_cascade};
use crate::css_cache::StylesheetCache;
use crate::dom::{DomNode, DomTree, NodeData, NodeId, parse_html};
use crate::limits::{ResourceLimits, resolve_relative_href};

/// Converts an XHTML/HTML chapter byte slice into a normalized `ChapterDoc` IR.
/// Applies linked & inline CSS semantic whitelist, enforces DOM depth/node/text limits,
/// strips scripts & external URIs, extracts `<svg><image>` bitmaps, and splits ultra-long
/// paragraphs/chapters while preserving `block_index` and `base_byte_offset`.
pub fn parse_xhtml_chapter(
    spine_href: &str,
    fallback_title: &str,
    html_bytes: &[u8],
    archive: &EpubArchive,
    limits: ResourceLimits,
) -> Result<ChapterDoc, BookError> {
    parse_xhtml_chapter_with_css_cache(
        spine_href,
        fallback_title,
        html_bytes,
        archive,
        limits,
        None,
    )
}

pub(crate) fn parse_xhtml_chapter_with_css_cache(
    spine_href: &str,
    fallback_title: &str,
    html_bytes: &[u8],
    archive: &EpubArchive,
    limits: ResourceLimits,
    css_cache: Option<&StylesheetCache>,
) -> Result<ChapterDoc, BookError> {
    let html = decode_utf8_with_bom(html_bytes);
    let dom = parse_html(&html, limits, spine_href)?;

    enum SheetLayer {
        Shared(Arc<StyleSheet>),
        Inline(StyleSheet),
    }

    let mut layers: Vec<SheetLayer> = Vec::new();
    let mut doc_title = String::new();
    let mut body_id: Option<NodeId> = None;

    // Collect `<title>`, `<link rel="stylesheet">`, `<style>`, and locate `<body>`.
    let mut scan = vec![(dom.document, 0usize)];
    while let Some((id, depth)) = scan.pop() {
        let node = dom.node(id);
        match &node.data {
            NodeData::Element { name, .. } => {
                let tag = name.local.as_ref();
                match tag {
                    "title" if body_id.is_none() && doc_title.is_empty() => {
                        doc_title = collapse_inline_ws(&dom.collect_text(id, 16))
                            .trim()
                            .to_string();
                        continue;
                    }
                    "link" if body_id.is_none() => {
                        let is_css = node.attr("rel").is_some_and(|r| {
                            r.split_whitespace()
                                .any(|t| t.eq_ignore_ascii_case("stylesheet"))
                        });
                        if is_css
                            && let Some(raw_href) = node.attr("href")
                            && let Ok((css_path, _)) = resolve_relative_href(spine_href, raw_href)
                        {
                            if let Some(sheet) = css_cache.and_then(|cache| cache.get(&css_path)) {
                                if !sheet.is_empty() {
                                    layers.push(SheetLayer::Shared(sheet));
                                }
                                continue;
                            }
                            // Missing CSS is optional. A budget-limited preview must
                            // never cache an unstyled version of a readable chapter.
                            let css_bytes = match archive.read_resource_with_budget(
                                &css_path,
                                limits.max_total_decompressed_bytes,
                            ) {
                                Ok(bytes) => bytes,
                                Err(
                                    e @ BookError::ResourceLimitExceeded {
                                        kind: ResourceLimitKind::TotalDecompressedBytes,
                                        ..
                                    },
                                ) if limits.max_total_decompressed_bytes
                                    < archive.limits().max_total_decompressed_bytes =>
                                {
                                    return Err(e);
                                }
                                Err(_) => continue,
                            };
                            let css_text = decode_utf8_with_bom(&css_bytes);
                            let mut parsed = StyleSheet::default();
                            parsed.parse_append(&css_text);
                            let shared = Arc::new(parsed);
                            let shared = match css_cache {
                                Some(cache) => cache.insert(css_path, shared),
                                None => shared,
                            };
                            if !shared.is_empty() {
                                layers.push(SheetLayer::Shared(shared));
                            }
                        }
                        continue;
                    }
                    "style" => {
                        // HTML5 parses style contents as raw text. Visible text collection
                        // deliberately skips style nodes, including in flattened subtrees.
                        let text: String = node
                            .children
                            .iter()
                            .filter_map(|&child| match &dom.node(child).data {
                                NodeData::Text(css) => Some(css.as_str()),
                                _ => None,
                            })
                            .collect();
                        let css = text.trim();
                        let css = css
                            .strip_prefix("<![CDATA[")
                            .and_then(|s| s.strip_suffix("]]>"))
                            .unwrap_or(css);
                        if let Some(SheetLayer::Inline(inline)) = layers.last_mut() {
                            inline.parse_append(css);
                        } else {
                            let mut inline = StyleSheet::default();
                            inline.parse_append(css);
                            if !inline.is_empty() {
                                layers.push(SheetLayer::Inline(inline));
                            }
                        }
                        continue;
                    }
                    "body" if body_id.is_none() => {
                        body_id = Some(id);
                    }
                    "script" | "noscript" | "iframe" | "object" | "embed" | "applet" | "svg" => {
                        continue;
                    }
                    _ => {}
                }
                if depth < limits.max_dom_depth {
                    for &c in node.children.iter().rev() {
                        scan.push((c, depth + 1));
                    }
                }
            }
            NodeData::Document => {
                for &c in node.children.iter().rev() {
                    scan.push((c, depth));
                }
            }
            _ => {}
        }
    }

    let sheets: Vec<&StyleSheet> = layers
        .iter()
        .map(|layer| match layer {
            SheetLayer::Shared(s) => s.as_ref(),
            SheetLayer::Inline(s) => s,
        })
        .collect();

    let root = body_id.unwrap_or(dom.document);
    let mut initial_ctx = InheritedContext::default();
    if let Some(body) = body_id {
        if let Some(parent) = dom.node(body).parent
            && dom.node(parent).tag_name().is_some()
        {
            apply_inherited_node_style(&mut initial_ctx, &sheets, &dom, parent);
        }
        apply_inherited_node_style(&mut initial_ctx, &sheets, &dom, body);
    }
    let mut converter = ChapterConverter {
        dom: &dom,
        sheets: &sheets,
        spine_href,
        // A caller can tighten the nesting limit, but cannot grow the thread stack.
        max_depth: limits
            .max_dom_depth
            .min(ResourceLimits::default().max_dom_depth),
        blocks: Vec::new(),
        pending_anchors: Vec::new(),
    };
    converter.walk_container(root, initial_ctx);

    let title = if !doc_title.is_empty() {
        doc_title
    } else if let Some(first_heading) = converter
        .blocks
        .iter()
        .find(|b| matches!(b.kind, BlockKind::Heading(_)))
    {
        first_heading.text.clone()
    } else {
        fallback_title.to_string()
    };

    Ok(ChapterDoc::new(spine_href, title, converter.blocks))
}

/// Extracts the first cover image resource (from `<img>` or `<svg><image>`) in an XHTML cover page.
pub fn extract_cover_image_from_xhtml(
    doc_path: &str,
    html_bytes: &[u8],
    limits: ResourceLimits,
) -> Option<String> {
    let html = decode_utf8_with_bom(html_bytes);
    let dom = parse_html(&html, limits, doc_path).ok()?;
    let mut stack = vec![(dom.document, 0usize)];
    while let Some((id, depth)) = stack.pop() {
        let node = dom.node(id);
        if let Some(tag) = node.tag_name() {
            if tag.eq_ignore_ascii_case("img") {
                if let Some(src) = node.attr("src")
                    && let Ok((resolved, _)) = resolve_relative_href(doc_path, src)
                {
                    return Some(resolved);
                }
            } else if tag.eq_ignore_ascii_case("image") {
                if let Some(href) = node.attr_local("href")
                    && let Ok((resolved, _)) = resolve_relative_href(doc_path, href)
                {
                    return Some(resolved);
                }
            } else if tag.eq_ignore_ascii_case("script") {
                continue;
            }
        }
        if depth < limits.max_dom_depth {
            for &c in node.children.iter().rev() {
                stack.push((c, depth + 1));
            }
        }
    }
    None
}

#[derive(Debug, Clone, Copy, Default)]
struct InheritedContext {
    depth: usize,
    in_blockquote: bool,
    rtl: bool,
    list_depth: u8,
    ordered_list: bool,
    inline_style: InlineStyle,
    text_align: Option<TextAlign>,
    text_indent: Option<bool>,
    relative_scale: Option<f32>,
}

struct ChapterConverter<'a> {
    dom: &'a DomTree,
    sheets: &'a [&'a StyleSheet],
    spine_href: &'a str,
    max_depth: usize,
    blocks: Vec<TextBlock>,
    pending_anchors: Vec<(String, u32)>,
}

impl<'a> ChapterConverter<'a> {
    fn walk_container(&mut self, container_id: NodeId, ctx: InheritedContext) {
        if ctx.depth >= self.max_depth {
            self.flatten_block(container_id, ctx);
        } else {
            self.walk_children(&self.dom.node(container_id).children, ctx);
        }
    }

    fn walk_children(&mut self, children: &[NodeId], ctx: InheritedContext) {
        let mut pending_inline: Vec<(NodeId, Option<CssProps>)> = Vec::new();
        let mut ordered_counter: u32 = 0;

        for &child_id in children {
            let child = self.dom.node(child_id);
            match &child.data {
                NodeData::Comment => continue,
                NodeData::Text(t) => {
                    if !t.trim().is_empty() || !pending_inline.is_empty() {
                        pending_inline.push((child_id, None));
                    }
                }
                NodeData::Element { name, .. } => {
                    let tag = name.local.as_ref();
                    if is_ignored_tag(tag) {
                        continue;
                    }
                    if tag == "li" {
                        ordered_counter += 1;
                    }
                    let css = compute_cascade(self.sheets, self.dom, child_id);
                    if css.display_none == Some(true) {
                        continue;
                    }

                    if is_block_tag(tag)
                        || matches!(tag, "img" | "svg")
                        || css.has_border_left == Some(true)
                    {
                        if !pending_inline.is_empty() {
                            self.flush_inline_group(&pending_inline, ctx);
                            pending_inline.clear();
                        }
                        let start = self.blocks.len();
                        self.handle_block_element(child_id, tag, css, ctx, ordered_counter);

                        self.apply_block_metadata(
                            start,
                            child.id(),
                            css.page_break_before == Some(true),
                        );
                    } else {
                        pending_inline.push((child_id, Some(css)));
                    }
                }
                NodeData::Document => {}
            }
        }

        if !pending_inline.is_empty() {
            self.flush_inline_group(&pending_inline, ctx);
        }
    }

    // A container's break and id belong to its first emitted block.
    fn apply_block_metadata(&mut self, start: usize, id: Option<&str>, page_break: bool) {
        let Some(first) = self.blocks.get_mut(start) else {
            if let Some(id) = id {
                self.pending_anchors.push((id.to_string(), 0));
            }
            return;
        };
        first.style.page_break_before |= page_break;
        if let Some(id) = id {
            if first.element_id.is_none() {
                first.element_id = Some(id.to_string());
            } else if first.element_id.as_deref() != Some(id) {
                first.anchor_ids.push((id.to_string(), 0));
            }
        }
    }

    fn handle_block_element(
        &mut self,
        node_id: NodeId,
        tag: &str,
        css: CssProps,
        parent_ctx: InheritedContext,
        item_index: u32,
    ) {
        let mut ctx = parent_ctx;
        ctx.depth += 1;
        if ctx.depth >= self.max_depth {
            self.flatten_block(node_id, ctx);
            return;
        }
        if let Some(rtl) = html_dir_rtl(self.dom.node(node_id)) {
            ctx.rtl = rtl;
        }
        if let Some(a) = css
            .text_align
            .or_else(|| html_align_attr(self.dom.node(node_id)))
        {
            ctx.text_align = Some(a);
        }
        if let Some(ind) = css.text_indent {
            ctx.text_indent = Some(ind);
        }
        apply_text_emphasis(&mut ctx.inline_style, &css);
        if let Some(scale) = css.relative_scale {
            ctx.relative_scale = Some((ctx.relative_scale.unwrap_or(1.0) * scale).min(f32::MAX));
        }

        match tag {
            "img" | "svg" => self.handle_media_element(node_id, tag, None, css),
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = tag.as_bytes()[1].saturating_sub(b'0').clamp(1, 6);
                if self.has_block_children(node_id) {
                    // Malformed HTML (e.g. unclosed `<h1>` wrapping subsequent blocks):
                    // emit leading inline content as the heading, then recover remaining blocks normally.
                    let children = self.dom.node(node_id).children.clone();
                    let split = children
                        .iter()
                        .position(|&c| {
                            self.dom
                                .node(c)
                                .tag_name()
                                .is_some_and(|t| is_block_tag(t) || t == "img" || t == "svg")
                        })
                        .unwrap_or(children.len());
                    self.emit_inline_nodes(&children[..split], BlockKind::Heading(level), css, ctx);
                    let rest_ctx = InheritedContext {
                        depth: ctx.depth,
                        ..parent_ctx
                    };
                    self.walk_children(&children[split..], rest_ctx);
                } else {
                    self.emit_inline_block(node_id, BlockKind::Heading(level), css, ctx);
                }
            }
            "hr" => {
                self.push_block(TextBlock::plain(
                    self.blocks.len() as u32,
                    BlockKind::ThematicBreak,
                    String::new(),
                    BlockStyle::default(),
                ));
            }
            "pre" => {
                let raw = self.collect_pre_text(node_id, 0);
                let trimmed = raw.trim_matches('\n').to_string();
                if !trimmed.is_empty() {
                    let style = BlockStyle {
                        first_line_indent: false,
                        relative_scale: ctx.relative_scale.unwrap_or(1.0),
                        ..Default::default()
                    };
                    self.push_block(TextBlock::plain(
                        self.blocks.len() as u32,
                        BlockKind::CodeBlock,
                        trimmed,
                        style,
                    ));
                }
            }
            "blockquote" => {
                let mut qctx = ctx;
                qctx.in_blockquote = true;
                if self.has_block_children(node_id) {
                    self.walk_container(node_id, qctx);
                } else {
                    self.emit_inline_block(node_id, BlockKind::BlockQuote, css, qctx);
                }
            }
            "ul" | "ol" => {
                ctx.ordered_list = tag == "ol";
                ctx.list_depth = ctx.list_depth.saturating_add(1).min(6);
                self.walk_container(node_id, ctx);
            }
            "li" => {
                self.handle_list_item(node_id, item_index, ctx, css);
            }
            "figure" => {
                self.handle_figure(node_id, css, ctx);
            }
            "table" => {
                self.handle_table(node_id, css, ctx);
            }
            "p" => {
                if self.contains_only_single_media(node_id)
                    && let Some((media_id, media_tag)) = self.find_single_media(node_id)
                {
                    self.handle_media_element(media_id, media_tag, None, css);
                    return;
                }
                let kind = if ctx.in_blockquote || css.has_border_left == Some(true) {
                    BlockKind::BlockQuote
                } else {
                    BlockKind::Paragraph
                };
                self.emit_inline_block(node_id, kind, css, ctx);
            }
            _ => {
                // `div`, `section`, `article`, `main`, `header`, `footer`, `aside`, `dt`, `dd`, etc.
                if css.has_border_left == Some(true) {
                    ctx.in_blockquote = true;
                }
                if self.has_block_children(node_id) {
                    self.walk_container(node_id, ctx);
                } else {
                    let kind = if ctx.in_blockquote {
                        BlockKind::BlockQuote
                    } else {
                        BlockKind::Paragraph
                    };
                    self.emit_inline_block(node_id, kind, css, ctx);
                }
            }
        }
    }

    fn handle_list_item(
        &mut self,
        li_id: NodeId,
        index: u32,
        ctx: InheritedContext,
        css: CssProps,
    ) {
        let children = &self.dom.node(li_id).children;
        let split = children
            .iter()
            .position(|&id| self.dom.node(id).tag_name().is_some_and(is_block_tag))
            .unwrap_or(children.len());
        let start = self.blocks.len();
        if split > 0 {
            self.emit_inline_nodes(&children[..split], BlockKind::Paragraph, css, ctx);
        }
        self.walk_children(&children[split..], ctx);

        // Keep the marker on the leading paragraph only, never on a nested list.
        if let Some(first) = self.blocks.get_mut(start)
            && first.kind == BlockKind::Paragraph
        {
            first.kind = BlockKind::ListItem {
                ordered: ctx.ordered_list,
                index,
                depth: ctx.list_depth.saturating_sub(1),
            };
            first.style.first_line_indent = false;
        }
    }

    fn handle_figure(&mut self, figure_id: NodeId, css: CssProps, ctx: InheritedContext) {
        let mut media: Option<(NodeId, &'static str)> = None;
        let mut caption: Option<String> = None;

        // Layout places an attached caption below its image. Keep leading captions in order.
        for &id in &self.dom.node(figure_id).children {
            let node = self.dom.node(id);
            match node.tag_name() {
                Some("img") if media.is_none() => media = Some((id, "img")),
                Some("svg") if media.is_none() => media = Some((id, "svg")),
                Some("figcaption") if media.is_some() && caption.is_none() => {
                    if node
                        .children
                        .iter()
                        .any(|&c| self.dom.node(c).tag_name().is_some())
                    {
                        return self.walk_container(figure_id, ctx);
                    }
                    let text = collapse_inline_ws(&self.dom.collect_text(id, 16));
                    if !text.trim().is_empty() {
                        caption = Some(text.trim().to_string());
                    }
                }
                None if matches!(&node.data, NodeData::Comment) => {}
                None if matches!(&node.data, NodeData::Text(t) if t.trim().is_empty()) => {}
                _ => return self.walk_container(figure_id, ctx),
            }
        }

        if let Some((media_id, tag)) = media {
            self.handle_media_element(media_id, tag, caption, css);
        } else {
            self.walk_container(figure_id, ctx);
        }
    }

    fn handle_table(&mut self, table_id: NodeId, css: CssProps, ctx: InheritedContext) {
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut stack = vec![(table_id, 0usize)];
        while let Some((id, d)) = stack.pop() {
            if self.dom.node(id).tag_name() == Some("tr") {
                let mut cells = Vec::new();
                for &c in &self.dom.node(id).children {
                    if matches!(self.dom.node(c).tag_name(), Some("td" | "th")) {
                        let text = collapse_inline_ws(&self.dom.collect_text(c, 16))
                            .trim()
                            .to_string();
                        cells.push(text);
                    }
                }
                if cells.iter().any(|c| !c.is_empty()) {
                    rows.push(cells);
                }
                continue;
            }
            if d < 12 {
                for &c in self.dom.node(id).children.iter().rev() {
                    stack.push((c, d + 1));
                }
            }
        }

        if rows.is_empty() {
            return;
        }
        let plain = rows
            .iter()
            .map(|r| r.join(" | "))
            .collect::<Vec<_>>()
            .join("\n");
        let style = BlockStyle {
            align: css
                .text_align
                .or(ctx.text_align)
                .unwrap_or(TextAlign::Start),
            first_line_indent: false,
            margin_top: css.margin_top.unwrap_or(BlockSpacing::Normal),
            margin_bottom: css.margin_bottom.unwrap_or(BlockSpacing::Normal),
            page_break_before: false,
            relative_scale: 0.92,
        };
        self.push_block(TextBlock::plain(
            self.blocks.len() as u32,
            BlockKind::SimpleTable { rows },
            plain,
            style,
        ));
    }

    fn handle_media_element(
        &mut self,
        node_id: NodeId,
        tag: &str,
        caption: Option<String>,
        css: CssProps,
    ) {
        let node = self.dom.node(node_id);
        let data = if tag == "img" {
            let Some(raw_src) = node.attr("src") else {
                return;
            };
            let Ok((resolved, _)) = resolve_relative_href(self.spine_href, raw_src) else {
                return;
            };
            let is_svg = resolved.to_ascii_lowercase().ends_with(".svg");
            let alt = node.attr("alt").unwrap_or("").trim().to_string();
            ImageBlockData {
                resource_key: resolved,
                alt,
                caption,
                is_svg,
                inline_svg: None,
            }
        } else {
            // `<svg>`: directly extract embedded bitmap `<image>` if it is a bitmap cover wrapper;
            // otherwise preserve sanitized vector `<svg>` XML for on-demand `resvg` rendering.
            if let Some(bitmap_href) = self.try_extract_svg_bitmap_wrapper(node_id) {
                ImageBlockData {
                    resource_key: bitmap_href,
                    alt: node.attr("aria-label").unwrap_or("插图").to_string(),
                    caption,
                    is_svg: false,
                    inline_svg: None,
                }
            } else {
                let svg_xml = self.dom.serialize_svg(node_id, 64);
                ImageBlockData {
                    resource_key: String::new(),
                    alt: node.attr("aria-label").unwrap_or("矢量图").to_string(),
                    caption,
                    is_svg: true,
                    inline_svg: Some(svg_xml),
                }
            }
        };

        let alt_text = data.caption.clone().unwrap_or_else(|| data.alt.clone());
        let style = BlockStyle {
            align: TextAlign::Center,
            first_line_indent: false,
            margin_top: css.margin_top.unwrap_or(BlockSpacing::Normal),
            margin_bottom: css.margin_bottom.unwrap_or(BlockSpacing::Normal),
            page_break_before: false,
            relative_scale: 1.0,
        };
        let mut block = TextBlock::plain(
            self.blocks.len() as u32,
            BlockKind::Image(data),
            alt_text,
            style,
        );
        block.element_id = node.id().map(str::to_string);
        self.push_block(block);
    }

    /// Checks whether an inline `<svg>` simply wraps a raster `<image href="..."/>` without
    /// vector drawing primitives (the standard EPUB cover wrapper pattern).
    fn try_extract_svg_bitmap_wrapper(&self, svg_id: NodeId) -> Option<String> {
        let mut image_href: Option<String> = None;
        let mut has_vector_shapes = false;
        let mut stack = vec![(svg_id, 0usize)];

        while let Some((id, d)) = stack.pop() {
            if id != svg_id
                && let Some(tag) = self.dom.node(id).tag_name()
            {
                let low = tag.to_ascii_lowercase();
                if low == "image" {
                    if let Some(raw_href) = self.dom.node(id).attr_local("href")
                        && let Ok((resolved, _)) = resolve_relative_href(self.spine_href, raw_href)
                    {
                        image_href = Some(resolved);
                    }
                } else if matches!(
                    low.as_str(),
                    "path"
                        | "circle"
                        | "ellipse"
                        | "rect"
                        | "polygon"
                        | "polyline"
                        | "line"
                        | "text"
                ) {
                    has_vector_shapes = true;
                }
            }
            if d < 16 {
                for &c in self.dom.node(id).children.iter().rev() {
                    stack.push((c, d + 1));
                }
            }
        }

        if !has_vector_shapes { image_href } else { None }
    }

    fn flush_inline_group(&mut self, nodes: &[(NodeId, Option<CssProps>)], ctx: InheritedContext) {
        let kind = if ctx.in_blockquote {
            BlockKind::BlockQuote
        } else {
            BlockKind::Paragraph
        };
        self.emit_inline_items(nodes, kind, CssProps::default(), ctx);
    }

    fn emit_inline_block(
        &mut self,
        node_id: NodeId,
        kind: BlockKind,
        css: CssProps,
        ctx: InheritedContext,
    ) {
        self.emit_inline_nodes(&self.dom.node(node_id).children, kind, css, ctx);
    }

    fn emit_inline_nodes(
        &mut self,
        roots: &[NodeId],
        kind: BlockKind,
        css: CssProps,
        ctx: InheritedContext,
    ) {
        let mut builder = InlineBuilder {
            dom: self.dom,
            sheets: self.sheets,
            spine_href: self.spine_href,
            max_depth: self.max_depth,
            text: String::new(),
            spans: Vec::new(),
            anchor_ids: Vec::new(),
            trailing_space: true, // trims leading ASCII whitespace automatically
        };

        for &root in roots {
            builder.visit(root, None, ctx.inline_style, None, ctx.depth + 1);
        }
        self.finish_inline_builder(builder, kind, css, ctx);
    }

    fn emit_inline_items(
        &mut self,
        roots: &[(NodeId, Option<CssProps>)],
        kind: BlockKind,
        css: CssProps,
        ctx: InheritedContext,
    ) {
        let mut builder = InlineBuilder {
            dom: self.dom,
            sheets: self.sheets,
            spine_href: self.spine_href,
            max_depth: self.max_depth,
            text: String::new(),
            spans: Vec::new(),
            anchor_ids: Vec::new(),
            trailing_space: true,
        };

        for &(root, precomputed) in roots {
            builder.visit(root, precomputed, ctx.inline_style, None, ctx.depth + 1);
        }
        self.finish_inline_builder(builder, kind, css, ctx);
    }

    fn finish_inline_builder(
        &mut self,
        mut builder: InlineBuilder<'a>,
        kind: BlockKind,
        css: CssProps,
        ctx: InheritedContext,
    ) {
        builder.trim_trailing_whitespace();

        if builder.text.is_empty() && builder.spans.is_empty() {
            self.pending_anchors.extend(builder.anchor_ids);
            return;
        }

        let align = css
            .text_align
            .or(ctx.text_align)
            .unwrap_or(TextAlign::Start);
        let is_para = matches!(kind, BlockKind::Paragraph);
        let starts_with_indent = starts_with_literal_indent(&builder.text);
        let first_line_indent = if !is_para || align_suppresses_indent(align, ctx.rtl) {
            false
        } else if let Some(ind) = css.text_indent.or(ctx.text_indent) {
            // Avoid double-indenting if the book already put literal indent spaces.
            ind && !starts_with_indent
        } else {
            has_cjk(&builder.text) && !starts_with_indent
        };

        let style = BlockStyle {
            align,
            first_line_indent,
            margin_top: css.margin_top.unwrap_or(BlockSpacing::Normal),
            margin_bottom: css.margin_bottom.unwrap_or(BlockSpacing::Normal),
            page_break_before: false,
            relative_scale: ctx.relative_scale.unwrap_or(1.0),
        };

        self.push_block(TextBlock {
            block_index: self.blocks.len() as u32,
            base_byte_offset: 0,
            kind,
            text: builder.text,
            spans: builder.spans,
            style,
            element_id: None,
            anchor_ids: builder.anchor_ids,
        });
    }

    fn flatten_block(&mut self, node_id: NodeId, ctx: InheritedContext) {
        let flat = collapse_inline_ws(&self.dom.collect_text_flat(node_id));
        let text = flat.trim();
        if text.is_empty() {
            return;
        }
        let align = ctx.text_align.unwrap_or(TextAlign::Start);
        let starts_with_indent = starts_with_literal_indent(text);
        let first_line_indent = !align_suppresses_indent(align, ctx.rtl)
            && if let Some(ind) = ctx.text_indent {
                ind && !starts_with_indent
            } else {
                has_cjk(text) && !starts_with_indent
            };
        let style = BlockStyle {
            align,
            first_line_indent,
            relative_scale: ctx.relative_scale.unwrap_or(1.0),
            ..Default::default()
        };
        self.push_block(TextBlock::plain(
            self.blocks.len() as u32,
            BlockKind::Paragraph,
            text.to_string(),
            style,
        ));
    }

    fn push_block(&mut self, mut block: TextBlock) {
        block.anchor_ids.append(&mut self.pending_anchors);
        self.blocks.push(block);
    }

    fn has_block_children(&self, node_id: NodeId) -> bool {
        self.dom.node(node_id).children.iter().any(|&c| {
            self.dom
                .node(c)
                .tag_name()
                .is_some_and(|t| is_block_tag(t) || t == "img" || t == "svg")
        })
    }

    fn contains_only_single_media(&self, node_id: NodeId) -> bool {
        let mut media_count = 0usize;
        for &c in &self.dom.node(node_id).children {
            match &self.dom.node(c).data {
                NodeData::Text(t) if t.trim().is_empty() => {}
                NodeData::Comment => {}
                NodeData::Element { name, .. } if matches!(name.local.as_ref(), "img" | "svg") => {
                    media_count += 1;
                }
                _ => return false,
            }
        }
        media_count == 1
    }

    fn find_single_media(&self, node_id: NodeId) -> Option<(NodeId, &'static str)> {
        for &c in &self.dom.node(node_id).children {
            match self.dom.node(c).tag_name() {
                Some("img") => return Some((c, "img")),
                Some("svg") => return Some((c, "svg")),
                _ => {}
            }
        }
        None
    }

    fn collect_pre_text(&self, root: NodeId, depth: usize) -> String {
        let mut out = String::new();
        let mut stack = vec![(root, depth)];
        while let Some((id, d)) = stack.pop() {
            match &self.dom.node(id).data {
                NodeData::Text(t) => out.push_str(&t.replace("\r\n", "\n")),
                NodeData::Element { name, .. } => {
                    let tag = name.local.as_ref();
                    if is_ignored_tag(tag) {
                        continue;
                    }
                    if tag == "br" {
                        out.push('\n');
                        continue;
                    }
                    if d < self.max_depth {
                        for &c in self.dom.node(id).children.iter().rev() {
                            stack.push((c, d + 1));
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }
}

struct ActiveLink {
    target: String,
    is_footnote_ref: bool,
}

struct InlineBuilder<'a> {
    dom: &'a DomTree,
    sheets: &'a [&'a StyleSheet],
    spine_href: &'a str,
    max_depth: usize,
    text: String,
    spans: Vec<InlineSpan>,
    anchor_ids: Vec<(String, u32)>,
    trailing_space: bool,
}

impl<'a> InlineBuilder<'a> {
    fn visit(
        &mut self,
        node_id: NodeId,
        precomputed_css: Option<CssProps>,
        parent_style: InlineStyle,
        parent_link: Option<&ActiveLink>,
        depth: usize,
    ) {
        if depth >= self.max_depth {
            let flat = self.dom.collect_text_flat(node_id);
            self.push_text(&flat, parent_style, parent_link);
            return;
        }

        let node = self.dom.node(node_id);
        match &node.data {
            NodeData::Comment | NodeData::Document => {}
            NodeData::Text(raw) => {
                self.push_text(raw, parent_style, parent_link);
            }
            NodeData::Element { name, .. } => {
                let tag = name.local.as_ref();
                if is_ignored_tag(tag) {
                    return;
                }
                let css = precomputed_css
                    .unwrap_or_else(|| compute_cascade(self.sheets, self.dom, node_id));
                if css.display_none == Some(true) {
                    return;
                }

                if let Some(id) = node.id() {
                    self.anchor_ids
                        .push((id.to_string(), self.text.len() as u32));
                }

                if tag == "br" {
                    let pos = self.text.len() as u32;
                    self.text.push('\n');
                    self.spans.push(InlineSpan::LineBreak { byte_offset: pos });
                    self.trailing_space = true;
                    return;
                }

                if tag == "img" {
                    if let Some(src) = node.attr("src")
                        && let Ok((resolved, _)) = resolve_relative_href(self.spine_href, src)
                    {
                        let alt = node.attr("alt").unwrap_or("").trim().to_string();
                        self.spans.push(InlineSpan::InlineImage {
                            resource_key: resolved,
                            alt,
                            byte_offset: self.text.len() as u32,
                        });
                    }
                    return;
                }

                let mut style = parent_style;
                match tag {
                    "strong" | "b" => style.bold = true,
                    "em" | "i" | "cite" | "var" => style.italic = true,
                    "u" | "ins" => style.underline = true,
                    "s" | "del" | "strike" => style.strikethrough = true,
                    "code" | "kbd" | "samp" | "tt" => style.code = true,
                    "sup" => style.superscript = true,
                    "sub" => style.subscript = true,
                    "small" => style.scale_pct = 85,
                    _ => {}
                }
                apply_text_emphasis(&mut style, &css);
                if let Some(rel) = css.relative_scale {
                    style.scale_pct = (rel * 100.0).round().clamp(65.0, 180.0) as u16;
                }

                let local_link = if tag == "a" {
                    node.attr("href").and_then(|raw_href| {
                        let (path, frag) = resolve_relative_href(self.spine_href, raw_href).ok()?;
                        let target = match frag {
                            Some(f) => format!("{path}#{f}"),
                            None => path,
                        };
                        let is_fn_attr = node.attr_local("type").is_some_and(|v| {
                            v.split_whitespace()
                                .any(|t| t.eq_ignore_ascii_case("noteref"))
                        }) || node
                            .attr("role")
                            .is_some_and(|v| v.eq_ignore_ascii_case("doc-noteref"));
                        let link_text = self.dom.collect_text(node_id, 8);
                        let is_footnote_ref = is_fn_attr
                            || looks_like_footnote_label(link_text.trim(), style.superscript);
                        Some(ActiveLink {
                            target,
                            is_footnote_ref,
                        })
                    })
                } else {
                    None
                };

                let active_link = local_link.as_ref().or(parent_link);
                for &child_id in &node.children {
                    self.visit(child_id, None, style, active_link, depth + 1);
                }
            }
        }
    }

    fn push_text(&mut self, raw: &str, style: InlineStyle, link: Option<&ActiveLink>) {
        let start = self.text.len() as u32;
        for ch in raw.chars() {
            if ch.is_ascii_whitespace() {
                if !self.trailing_space {
                    self.text.push(' ');
                    self.trailing_space = true;
                }
            } else {
                self.text.push(ch);
                self.trailing_space = false;
            }
        }
        let end = self.text.len() as u32;
        if end <= start {
            return;
        }

        if let Some(link) = link {
            self.spans.push(InlineSpan::Link {
                target: link.target.clone(),
                is_footnote_ref: link.is_footnote_ref,
                byte_range: start..end,
                style,
            });
        } else if !style.is_plain() {
            if let Some(InlineSpan::Text {
                byte_range: prev_range,
                style: prev_style,
            }) = self.spans.last_mut()
                && *prev_style == style
                && prev_range.end == start
            {
                prev_range.end = end;
                return;
            }
            self.spans.push(InlineSpan::Text {
                byte_range: start..end,
                style,
            });
        }
    }

    fn trim_trailing_whitespace(&mut self) {
        while self.text.ends_with(' ') {
            self.text.pop();
        }
        let max_len = self.text.len() as u32;
        self.spans.retain_mut(|span| match span {
            InlineSpan::Text { byte_range, .. } | InlineSpan::Link { byte_range, .. } => {
                byte_range.end = byte_range.end.min(max_len);
                byte_range.start < byte_range.end
            }
            InlineSpan::InlineImage { byte_offset, .. } | InlineSpan::LineBreak { byte_offset } => {
                *byte_offset = (*byte_offset).min(max_len);
                true
            }
        });
        for (_, off) in &mut self.anchor_ids {
            *off = (*off).min(max_len);
        }
    }
}

fn apply_inherited_node_style(
    ctx: &mut InheritedContext,
    sheets: &[&StyleSheet],
    dom: &DomTree,
    node_id: NodeId,
) {
    let node = dom.node(node_id);
    if let Some(rtl) = html_dir_rtl(node) {
        ctx.rtl = rtl;
    }
    let css = compute_cascade(sheets, dom, node_id);
    if let Some(a) = css.text_align.or_else(|| html_align_attr(node)) {
        ctx.text_align = Some(a);
    }
    if let Some(ind) = css.text_indent {
        ctx.text_indent = Some(ind);
    }
    apply_text_emphasis(&mut ctx.inline_style, &css);
    if let Some(scale) = css.relative_scale {
        ctx.relative_scale = Some((ctx.relative_scale.unwrap_or(1.0) * scale).min(f32::MAX));
    }
}

fn html_dir_rtl(node: &DomNode) -> Option<bool> {
    match node.attr("dir")?.trim().to_ascii_lowercase().as_str() {
        "rtl" => Some(true),
        "ltr" => Some(false),
        _ => None,
    }
}

fn html_align_attr(node: &DomNode) -> Option<TextAlign> {
    let raw = node.attr("align")?.trim();
    match raw.to_ascii_lowercase().as_str() {
        "left" => Some(TextAlign::Left),
        "start" => Some(TextAlign::Start),
        "center" | "middle" => Some(TextAlign::Center),
        "right" => Some(TextAlign::Right),
        "end" => Some(TextAlign::End),
        "justify" => Some(TextAlign::Justify),
        _ => None,
    }
}

fn align_suppresses_indent(align: TextAlign, rtl: bool) -> bool {
    match align {
        TextAlign::Center | TextAlign::End => true,
        TextAlign::Right => !rtl,
        TextAlign::Left => rtl,
        TextAlign::Start | TextAlign::Justify => false,
    }
}

fn starts_with_literal_indent(text: &str) -> bool {
    text.starts_with(['\u{3000}', '\u{2003}', '\u{2002}'])
        || text.starts_with("\u{00A0}\u{00A0}")
        || text.starts_with("\u{00A0} \u{00A0}")
}

fn apply_text_emphasis(style: &mut InlineStyle, css: &CssProps) {
    if let Some(b) = css.bold {
        style.bold = b;
    }
    if let Some(i) = css.italic {
        style.italic = i;
    }
    if let Some(u) = css.underline {
        style.underline = u;
    }
    if let Some(s) = css.strikethrough {
        style.strikethrough = s;
    }
}

/// Read just the referenced subtree, even for hidden notes in a separate
/// manifest document. Never follow backlinks or include executable text.
pub(crate) fn footnote_text(
    path: &str,
    id: &str,
    bytes: &[u8],
    limits: ResourceLimits,
) -> Result<String, BookError> {
    let html = decode_utf8_with_bom(bytes);
    let dom = parse_html(&html, limits, path)?;
    let mut root = dom
        .nodes
        .iter()
        .position(|n| {
            if id.is_empty() {
                n.tag_name() == Some("body")
            } else {
                n.id() == Some(id) || n.attr("name") == Some(id)
            }
        })
        .ok_or_else(|| BookError::NotFound(id.to_owned()))?;
    // Publishers often place the fragment on a small or empty inline marker.
    if matches!(dom.node(root).tag_name(), Some("a" | "span" | "sup")) {
        let mut parent = dom.node(root).parent;
        while let Some(i) = parent {
            let node = dom.node(i);
            if matches!(node.tag_name(), Some("p" | "li" | "aside" | "dd")) {
                root = i;
                break;
            }
            parent = node.parent;
        }
    }
    let mut stack = vec![root];
    let mut text = String::new();
    while let Some(index) = stack.pop() {
        let node = dom.node(index);
        if let NodeData::Text(s) = &node.data {
            text.push_str(s);
        } else if let Some(tag) = node.tag_name() {
            if is_ignored_tag(tag)
                || node
                    .attr_local("type")
                    .is_some_and(|t| t.split_whitespace().any(|v| v == "backlink"))
                || node.attr("role") == Some("doc-backlink")
            {
                continue;
            }
            if matches!(tag, "p" | "div" | "li" | "br") {
                text.push(' ');
            }
            stack.extend(node.children.iter().rev());
        }
    }
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return Err(BookError::NotFound(id.to_owned()));
    }
    Ok(text)
}

fn looks_like_footnote_label(label: &str, is_sup: bool) -> bool {
    if label.is_empty() || label.chars().count() > 8 {
        return false;
    }
    if label.starts_with('[') && label.ends_with(']') {
        return true;
    }
    if label.starts_with('注') || label.starts_with('註') {
        return true;
    }
    if label.chars().all(|c| matches!(c, '①'..='⑳' | '⑴'..='⒇')) {
        return true;
    }
    is_sup
        && label
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '[' | ']' | '(' | ')' | '*'))
}

fn is_ignored_tag(tag: &str) -> bool {
    matches!(
        tag,
        "head"
            | "script"
            | "style"
            | "noscript"
            | "iframe"
            | "object"
            | "embed"
            | "applet"
            | "audio"
            | "video"
            | "canvas"
    )
}

fn is_block_tag(tag: &str) -> bool {
    matches!(
        tag,
        "h1" | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "p"
            | "div"
            | "section"
            | "article"
            | "main"
            | "header"
            | "footer"
            | "aside"
            | "nav"
            | "blockquote"
            | "pre"
            | "ul"
            | "ol"
            | "li"
            | "dl"
            | "dt"
            | "dd"
            | "figure"
            | "figcaption"
            | "hr"
            | "table"
    )
}

fn collapse_inline_ws(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_ws = false;
    for ch in raw.chars() {
        if ch.is_ascii_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out
}

fn decode_utf8_with_bom(bytes: &[u8]) -> Cow<'_, str> {
    let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(stripped)
}
