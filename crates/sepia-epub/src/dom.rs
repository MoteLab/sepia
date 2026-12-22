use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::rc::Rc;
use std::sync::OnceLock;

use html5ever::interface::{ElemName, ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::{Attribute, LocalName, Namespace, ParseOpts, QualName, parse_document};
use sepia_core::{BookError, ResourceLimitKind};

use crate::limits::ResourceLimits;

pub type NodeId = usize;

#[derive(Debug, Clone)]
pub enum NodeData {
    Document,
    Element {
        name: QualName,
        attrs: Vec<(String, String)>,
        template_contents: Option<NodeId>,
        mathml_annotation_xml_integration_point: bool,
    },
    Text(String),
    Comment,
}

#[derive(Debug, Clone)]
pub struct DomNode {
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub data: NodeData,
}

impl DomNode {
    pub fn tag_name(&self) -> Option<&str> {
        match &self.data {
            NodeData::Element { name, .. } => Some(&name.local),
            _ => None,
        }
    }

    pub fn attr(&self, target: &str) -> Option<&str> {
        match &self.data {
            NodeData::Element { attrs, .. } => attrs
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(target))
                .map(|(_, v)| v.as_str()),
            _ => None,
        }
    }

    pub fn attr_local(&self, local: &str) -> Option<&str> {
        match &self.data {
            NodeData::Element { attrs, .. } => attrs
                .iter()
                .find(|(k, _)| {
                    k.eq_ignore_ascii_case(local)
                        || k.rsplit_once(':')
                            .is_some_and(|(_, tail)| tail.eq_ignore_ascii_case(local))
                })
                .map(|(_, v)| v.as_str()),
            _ => None,
        }
    }

    pub fn classes(&self) -> impl Iterator<Item = &str> {
        self.attr("class")
            .into_iter()
            .flat_map(str::split_whitespace)
    }

    pub fn id(&self) -> Option<&str> {
        self.attr("id").map(str::trim).filter(|s| !s.is_empty())
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct ElementSiblings {
    // Node zero is the document, so element links always have nonzero IDs.
    previous: Option<NonZeroUsize>,
    next: Option<NonZeroUsize>,
}

#[derive(Debug, Clone, Copy, Default)]
struct SameTypeSiblings {
    has_previous: bool,
    has_next: bool,
}

#[derive(Debug)]
pub struct DomTree {
    pub nodes: Vec<DomNode>,
    pub document: NodeId,
    pub limit_exceeded: Option<(ResourceLimitKind, u64, u64)>,
    // Index final child order only if the stylesheet uses the corresponding selectors.
    element_siblings: OnceLock<Vec<ElementSiblings>>,
    same_type_siblings: OnceLock<Vec<SameTypeSiblings>>,
}

impl DomTree {
    pub fn node(&self, id: NodeId) -> &DomNode {
        &self.nodes[id]
    }

    pub fn prev_element_sibling(&self, node_id: NodeId) -> Option<NodeId> {
        self.element_siblings()[node_id]
            .previous
            .map(NonZeroUsize::get)
    }

    pub fn next_element_sibling(&self, node_id: NodeId) -> Option<NodeId> {
        self.element_siblings()[node_id].next.map(NonZeroUsize::get)
    }

    fn element_siblings(&self) -> &[ElementSiblings] {
        self.element_siblings.get_or_init(|| {
            let mut links = vec![ElementSiblings::default(); self.nodes.len()];
            for parent in &self.nodes {
                let mut previous = None;
                for &id in &parent.children {
                    links[id].previous = previous;
                    if self.node(id).tag_name().is_some() {
                        previous = NonZeroUsize::new(id);
                    }
                }
                let mut next = None;
                for &id in parent.children.iter().rev() {
                    links[id].next = next;
                    if self.node(id).tag_name().is_some() {
                        next = NonZeroUsize::new(id);
                    }
                }
            }
            links
        })
    }

    pub fn is_first_of_type(&self, node_id: NodeId) -> bool {
        self.node(node_id).tag_name().is_some() && !self.same_type_siblings()[node_id].has_previous
    }

    pub fn is_last_of_type(&self, node_id: NodeId) -> bool {
        self.node(node_id).tag_name().is_some() && !self.same_type_siblings()[node_id].has_next
    }

    fn same_type_siblings(&self) -> &[SameTypeSiblings] {
        self.same_type_siblings.get_or_init(|| {
            let mut links = vec![SameTypeSiblings::default(); self.nodes.len()];
            let mut last_by_tag = HashMap::new();
            for (parent_id, parent) in self.nodes.iter().enumerate() {
                for &id in &parent.children {
                    let NodeData::Element { name, .. } = &self.node(id).data else {
                        continue;
                    };
                    let tag = name.local.to_ascii_lowercase();
                    if let Some((previous_parent, previous)) =
                        last_by_tag.insert(tag, (parent_id, id))
                        && previous_parent == parent_id
                    {
                        links[previous].has_next = true;
                        links[id].has_previous = true;
                    }
                }
            }
            links
        })
    }

    /// Collects normalized visible text under `root` respecting `max_depth`.
    pub fn collect_text(&self, root: NodeId, max_depth: usize) -> String {
        let mut out = String::new();
        let mut stack = vec![(root, 0usize)];
        while let Some((id, depth)) = stack.pop() {
            let node = &self.nodes[id];
            match &node.data {
                NodeData::Text(s) => out.push_str(s),
                NodeData::Element { name, .. } => {
                    let tag = name.local.as_ref();
                    if matches!(tag, "script" | "style" | "noscript" | "iframe" | "object") {
                        continue;
                    }
                    let next_depth = (depth + 1).min(max_depth);
                    if depth < max_depth {
                        for &child in node.children.iter().rev() {
                            stack.push((child, next_depth));
                        }
                    }
                }
                NodeData::Document => {
                    for &child in node.children.iter().rev() {
                        stack.push((child, depth));
                    }
                }
                NodeData::Comment => {}
            }
        }
        out
    }

    /// Iteratively flattens visible text under `root` without call-stack recursion,
    /// used when DOM nesting exceeds `max_dom_depth`.
    pub fn collect_text_flat(&self, root: NodeId) -> String {
        let mut out = String::new();
        let mut stack = vec![root];
        let mut visited = 0usize;
        let max_visits = self.nodes.len();
        while let Some(id) = stack.pop() {
            if visited >= max_visits {
                break;
            }
            visited += 1;
            let node = &self.nodes[id];
            match &node.data {
                NodeData::Text(s) => out.push_str(s),
                NodeData::Element { name, .. } => {
                    let tag = name.local.as_ref();
                    if matches!(
                        tag,
                        "script" | "style" | "noscript" | "iframe" | "object" | "embed"
                    ) {
                        continue;
                    }
                    for &child in node.children.iter().rev() {
                        stack.push(child);
                    }
                }
                NodeData::Document => {
                    for &child in node.children.iter().rev() {
                        stack.push(child);
                    }
                }
                NodeData::Comment => {}
            }
        }
        out
    }

    /// Serializes an inline `<svg>` subtree back into clean XML (stripping scripts and external refs).
    pub fn serialize_svg(&self, root: NodeId, max_depth: usize) -> String {
        let mut out = String::new();
        self.serialize_svg_node(root, 0, max_depth, &mut out);
        out
    }

    fn serialize_svg_node(&self, id: NodeId, depth: usize, max_depth: usize, out: &mut String) {
        if depth > max_depth {
            return;
        }
        let node = &self.nodes[id];
        match &node.data {
            NodeData::Text(t) => push_xml_escaped(out, t),
            NodeData::Element { name, attrs, .. } => {
                let tag = name.local.as_ref();
                if matches!(
                    tag,
                    "script" | "foreignobject" | "iframe" | "object" | "embed"
                ) {
                    return;
                }
                out.push('<');
                out.push_str(tag);
                let mut has_xmlns = false;
                for (k, v) in attrs {
                    let kl = k.to_ascii_lowercase();
                    if kl.starts_with("on") {
                        continue;
                    }
                    if (kl == "href" || kl.ends_with(":href"))
                        && (v.contains("://")
                            || v.trim_start().to_ascii_lowercase().starts_with("file:")
                            || v.trim_start()
                                .to_ascii_lowercase()
                                .starts_with("javascript:"))
                    {
                        continue;
                    }
                    if kl == "xmlns" {
                        has_xmlns = true;
                    }
                    out.push(' ');
                    out.push_str(k);
                    out.push_str("=\"");
                    push_xml_attr_escaped(out, v);
                    out.push('"');
                }
                if depth == 0 && tag.eq_ignore_ascii_case("svg") && !has_xmlns {
                    out.push_str(" xmlns=\"http://www.w3.org/2000/svg\"");
                }
                if node.children.is_empty() {
                    out.push_str("/>");
                } else {
                    out.push('>');
                    for &child in &node.children {
                        self.serialize_svg_node(child, depth + 1, max_depth, out);
                    }
                    out.push_str("</");
                    out.push_str(tag);
                    out.push('>');
                }
            }
            NodeData::Document | NodeData::Comment => {}
        }
    }
}

fn push_xml_escaped(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
}

fn push_xml_attr_escaped(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ArenaElemName(QualName);

impl ElemName for ArenaElemName {
    fn ns(&self) -> &Namespace {
        &self.0.ns
    }

    fn local_name(&self) -> &LocalName {
        &self.0.local
    }
}

struct ArenaSink {
    nodes: RefCell<Vec<DomNode>>,
    limits: ResourceLimits,
    text_bytes: Cell<usize>,
    limit_exceeded: Rc<Cell<Option<(ResourceLimitKind, u64, u64)>>>,
}

impl ArenaSink {
    fn new(
        limits: ResourceLimits,
        limit_exceeded: Rc<Cell<Option<(ResourceLimitKind, u64, u64)>>>,
    ) -> Self {
        let root = DomNode {
            parent: None,
            children: Vec::new(),
            data: NodeData::Document,
        };
        let mut nodes = Vec::with_capacity(64);
        nodes.push(root);
        Self {
            nodes: RefCell::new(nodes),
            limits,
            text_bytes: Cell::new(0),
            limit_exceeded,
        }
    }

    fn alloc(&self, data: NodeData) -> NodeId {
        let mut nodes = self.nodes.borrow_mut();
        if nodes.len() >= self.limits.max_dom_nodes && self.limit_exceeded.get().is_none() {
            self.limit_exceeded.set(Some((
                ResourceLimitKind::DomNodeCount,
                self.limits.max_dom_nodes as u64,
                nodes.len() as u64 + 1,
            )));
        }
        // Keep issuing distinct handles with valid element names until the current
        // bounded parse chunk ends so html5ever never loses open-element invariants.
        let id = nodes.len();
        nodes.push(DomNode {
            parent: None,
            children: Vec::new(),
            data,
        });
        id
    }

    fn record_text_bytes(&self, add: usize) -> bool {
        let next = self.text_bytes.get().saturating_add(add);
        if next > self.limits.max_dom_text_bytes {
            if self.limit_exceeded.get().is_none() {
                self.limit_exceeded.set(Some((
                    ResourceLimitKind::DomTextBytes,
                    self.limits.max_dom_text_bytes as u64,
                    next as u64,
                )));
            }
            return false;
        }
        self.text_bytes.set(next);
        true
    }

    fn detach(&self, nodes: &mut [DomNode], child: NodeId) {
        if let Some(old_parent) = nodes[child].parent.take() {
            nodes[old_parent].children.retain(|&c| c != child);
        }
    }
}

impl TreeSink for ArenaSink {
    type Handle = NodeId;
    type Output = DomTree;
    type ElemName<'a> = ArenaElemName;

    fn finish(self) -> Self::Output {
        DomTree {
            nodes: self.nodes.into_inner(),
            document: 0,
            limit_exceeded: self.limit_exceeded.get(),
            element_siblings: OnceLock::new(),
            same_type_siblings: OnceLock::new(),
        }
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> Self::Handle {
        0
    }

    fn elem_name<'a>(&'a self, target: &'a Self::Handle) -> Self::ElemName<'a> {
        let nodes = self.nodes.borrow();
        match &nodes[*target].data {
            NodeData::Element { name, .. } => ArenaElemName(name.clone()),
            _ => ArenaElemName(QualName::new(
                None,
                Namespace::from(""),
                LocalName::from(""),
            )),
        }
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<Attribute>,
        flags: ElementFlags,
    ) -> Self::Handle {
        let template_contents = if flags.template {
            Some(self.alloc(NodeData::Document))
        } else {
            None
        };
        let converted_attrs: Vec<(String, String)> = if self.limit_exceeded.get().is_some() {
            Vec::new()
        } else {
            attrs
                .into_iter()
                .map(|a| {
                    let key = match a.name.prefix {
                        Some(prefix) => format!("{}:{}", prefix, a.name.local),
                        None => a.name.local.to_string(),
                    };
                    (key, a.value.to_string())
                })
                .collect()
        };
        self.alloc(NodeData::Element {
            name,
            attrs: converted_attrs,
            template_contents,
            mathml_annotation_xml_integration_point: flags.mathml_annotation_xml_integration_point,
        })
    }

    fn create_comment(&self, _text: StrTendril) -> Self::Handle {
        self.alloc(NodeData::Comment)
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> Self::Handle {
        self.alloc(NodeData::Comment)
    }

    fn append(&self, parent: &Self::Handle, child: NodeOrText<Self::Handle>) {
        if self.limit_exceeded.get().is_some() {
            return;
        }
        match child {
            NodeOrText::AppendText(text) => {
                if !self.record_text_bytes(text.len()) {
                    return;
                }
                let mut nodes = self.nodes.borrow_mut();
                if let Some(&last_id) = nodes[*parent].children.last()
                    && let NodeData::Text(existing) = &mut nodes[last_id].data
                {
                    existing.push_str(&text);
                    return;
                }
                drop(nodes);
                let tid = self.alloc(NodeData::Text(text.to_string()));
                if tid != 0 {
                    let mut nodes = self.nodes.borrow_mut();
                    nodes[tid].parent = Some(*parent);
                    nodes[*parent].children.push(tid);
                }
            }
            NodeOrText::AppendNode(id) => {
                if id == 0 || id == *parent {
                    return;
                }
                let mut nodes = self.nodes.borrow_mut();
                self.detach(&mut nodes, id);
                nodes[id].parent = Some(*parent);
                nodes[*parent].children.push(id);
            }
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &Self::Handle,
        prev_element: &Self::Handle,
        child: NodeOrText<Self::Handle>,
    ) {
        let has_parent = self.nodes.borrow()[*element].parent.is_some();
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        _name: StrTendril,
        _public_id: StrTendril,
        _system_id: StrTendril,
    ) {
    }

    fn get_template_contents(&self, target: &Self::Handle) -> Self::Handle {
        let nodes = self.nodes.borrow();
        if let NodeData::Element {
            template_contents: Some(id),
            ..
        } = &nodes[*target].data
        {
            *id
        } else {
            0
        }
    }

    fn same_node(&self, x: &Self::Handle, y: &Self::Handle) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &Self::Handle, new_node: NodeOrText<Self::Handle>) {
        if self.limit_exceeded.get().is_some() {
            return;
        }
        let parent = {
            let nodes = self.nodes.borrow();
            nodes[*sibling].parent
        };
        let Some(parent_id) = parent else {
            return;
        };
        match new_node {
            NodeOrText::AppendText(text) => {
                if !self.record_text_bytes(text.len()) {
                    return;
                }
                let mut nodes = self.nodes.borrow_mut();
                let pos = nodes[parent_id]
                    .children
                    .iter()
                    .position(|&c| c == *sibling)
                    .unwrap_or(nodes[parent_id].children.len());
                if pos > 0 {
                    let prev_id = nodes[parent_id].children[pos - 1];
                    if let NodeData::Text(existing) = &mut nodes[prev_id].data {
                        existing.push_str(&text);
                        return;
                    }
                }
                drop(nodes);
                let tid = self.alloc(NodeData::Text(text.to_string()));
                if tid != 0 {
                    let mut nodes = self.nodes.borrow_mut();
                    let pos = nodes[parent_id]
                        .children
                        .iter()
                        .position(|&c| c == *sibling)
                        .unwrap_or(nodes[parent_id].children.len());
                    nodes[tid].parent = Some(parent_id);
                    nodes[parent_id].children.insert(pos, tid);
                }
            }
            NodeOrText::AppendNode(id) => {
                if id == 0 || id == parent_id {
                    return;
                }
                let mut nodes = self.nodes.borrow_mut();
                self.detach(&mut nodes, id);
                let pos = nodes[parent_id]
                    .children
                    .iter()
                    .position(|&c| c == *sibling)
                    .unwrap_or(nodes[parent_id].children.len());
                nodes[id].parent = Some(parent_id);
                nodes[parent_id].children.insert(pos, id);
            }
        }
    }

    fn add_attrs_if_missing(&self, target: &Self::Handle, attrs: Vec<Attribute>) {
        if self.limit_exceeded.get().is_some() {
            return;
        }
        let mut nodes = self.nodes.borrow_mut();
        if let NodeData::Element {
            attrs: existing, ..
        } = &mut nodes[*target].data
        {
            for attr in attrs {
                let key = match attr.name.prefix {
                    Some(prefix) => format!("{}:{}", prefix, attr.name.local),
                    None => attr.name.local.to_string(),
                };
                if !existing.iter().any(|(k, _)| k == &key) {
                    existing.push((key, attr.value.to_string()));
                }
            }
        }
    }

    fn remove_from_parent(&self, target: &Self::Handle) {
        let mut nodes = self.nodes.borrow_mut();
        self.detach(&mut nodes, *target);
    }

    fn reparent_children(&self, node: &Self::Handle, new_parent: &Self::Handle) {
        if self.limit_exceeded.get().is_some() || node == new_parent {
            return;
        }
        let mut nodes = self.nodes.borrow_mut();
        let children = std::mem::take(&mut nodes[*node].children);
        for child in children {
            nodes[child].parent = Some(*new_parent);
            nodes[*new_parent].children.push(child);
        }
    }

    fn is_mathml_annotation_xml_integration_point(&self, handle: &Self::Handle) -> bool {
        let nodes = self.nodes.borrow();
        matches!(
            &nodes[*handle].data,
            NodeData::Element {
                mathml_annotation_xml_integration_point: true,
                ..
            }
        )
    }
}

const PARSE_CHUNK_BYTES: usize = 16 * 1024;

/// Fault-tolerant HTML5 parsing into a flat arena DOM with node-count & text-size guards.
pub fn parse_html(
    input: &str,
    limits: ResourceLimits,
    context: &str,
) -> Result<DomTree, BookError> {
    let normalized = expand_xhtml_self_closing(input);
    let input = normalized.as_ref();
    let limit_exceeded = Rc::new(Cell::new(None));
    let sink = ArenaSink::new(limits, Rc::clone(&limit_exceeded));
    let mut parser = parse_document(sink, ParseOpts::default());
    let mut offset = 0usize;
    while offset < input.len() {
        let mut end = (offset + PARSE_CHUNK_BYTES).min(input.len());
        while end < input.len() && !input.is_char_boundary(end) {
            end += 1;
        }
        parser.process(StrTendril::from(&input[offset..end]));
        if let Some((kind, limit, actual)) = limit_exceeded.get() {
            return Err(BookError::ResourceLimitExceeded {
                kind,
                limit,
                actual: Some(actual),
                context: context.to_string(),
            });
        }
        offset = end;
    }
    let tree = parser.finish();
    if let Some((kind, limit, actual)) = tree.limit_exceeded {
        return Err(BookError::ResourceLimitExceeded {
            kind,
            limit,
            actual: Some(actual),
            context: context.to_string(),
        });
    }
    Ok(tree)
}

fn is_html_void_tag(tag: &str) -> bool {
    tag.eq_ignore_ascii_case("area")
        || tag.eq_ignore_ascii_case("base")
        || tag.eq_ignore_ascii_case("basefont")
        || tag.eq_ignore_ascii_case("bgsound")
        || tag.eq_ignore_ascii_case("br")
        || tag.eq_ignore_ascii_case("col")
        || tag.eq_ignore_ascii_case("embed")
        || tag.eq_ignore_ascii_case("frame")
        || tag.eq_ignore_ascii_case("hr")
        || tag.eq_ignore_ascii_case("img")
        || tag.eq_ignore_ascii_case("input")
        || tag.eq_ignore_ascii_case("keygen")
        || tag.eq_ignore_ascii_case("link")
        || tag.eq_ignore_ascii_case("meta")
        || tag.eq_ignore_ascii_case("param")
        || tag.eq_ignore_ascii_case("source")
        || tag.eq_ignore_ascii_case("track")
        || tag.eq_ignore_ascii_case("wbr")
}

/// Expands XML self-closing syntax (`<div .../>`, `<pre/>`, `<a/>`, `<span/>`, `<script/>`)
/// on non-void HTML elements into explicit `<tag ...></tag>` pairs before HTML5 parsing.
///
/// EPUB chapters are authored as XHTML, where `<div style="text-align:center"/>` or `<pre/>`
/// is an empty self-closing element. HTML5 ignores the trailing `/` on non-void elements and
/// would leave them open across the rest of the chapter. Foreign `<svg>`/`<math>` subtrees,
/// comments, CDATA sections, and `<script>`/`<style>` raw bodies are preserved verbatim.
fn expand_xhtml_self_closing(html: &str) -> Cow<'_, str> {
    if !html.contains("/>") {
        return Cow::Borrowed(html);
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum AttrState {
        Space,
        Name,
        AfterName,
        BeforeVal,
        UnquotedVal,
        Quoted(u8),
    }

    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut last_copied = 0usize;
    let mut out: Option<String> = None;
    let mut foreign_depth = 0usize;
    let mut raw_end_tag: Option<&'static str> = None;

    while i < len {
        if let Some(end_tag) = raw_end_tag {
            let Some(rel) = html[i..].find('<') else {
                break;
            };
            i += rel;
            let after_lt = i + 1;
            if after_lt < len && bytes[after_lt] == b'/' {
                let name_start = after_lt + 1;
                let name_end = name_start + end_tag.len();
                if name_end <= len
                    && bytes[name_start..name_end].eq_ignore_ascii_case(end_tag.as_bytes())
                    && (name_end == len
                        || matches!(bytes[name_end], b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n'))
                {
                    if let Some(gt_rel) = html[name_end..].find('>') {
                        i = name_end + gt_rel + 1;
                        raw_end_tag = None;
                        continue;
                    }
                    break;
                }
            }
            i += 1;
            continue;
        }

        let Some(rel) = html[i..].find('<') else {
            break;
        };
        i += rel;

        if i + 4 <= len && &bytes[i..i + 4] == b"<!--" {
            if let Some(end_rel) = html[i + 4..].find("-->") {
                i = i + 4 + end_rel + 3;
                continue;
            }
            break;
        }
        if i + 9 <= len && bytes[i..i + 9].eq_ignore_ascii_case(b"<![CDATA[") {
            if let Some(end_rel) = html[i + 9..].find("]]>") {
                i = i + 9 + end_rel + 3;
                continue;
            }
            break;
        }
        if i + 1 < len && matches!(bytes[i + 1], b'!' | b'?') {
            if let Some(gt_rel) = html[i + 2..].find('>') {
                i = i + 2 + gt_rel + 1;
                continue;
            }
            break;
        }

        if i + 2 < len && bytes[i + 1] == b'/' && bytes[i + 2].is_ascii_alphabetic() {
            let name_start = i + 2;
            let mut j = name_start + 1;
            while j < len
                && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'-' | b':' | b'_'))
            {
                j += 1;
            }
            let tag = &html[name_start..j];
            if tag.eq_ignore_ascii_case("svg") || tag.eq_ignore_ascii_case("math") {
                foreign_depth = foreign_depth.saturating_sub(1);
            }
            if let Some(gt_rel) = html[j..].find('>') {
                i = j + gt_rel + 1;
                continue;
            }
            break;
        }

        if i + 1 >= len || !bytes[i + 1].is_ascii_alphabetic() {
            i += 1;
            continue;
        }

        let name_start = i + 1;
        let mut j = name_start + 1;
        while j < len
            && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'-' | b':' | b'_'))
        {
            j += 1;
        }
        let name_end = j;
        let tag = &html[name_start..name_end];

        let mut state = AttrState::Space;
        let mut self_close_slash: Option<usize> = None;
        let mut gt_pos: Option<usize> = None;
        while j < len {
            let b = bytes[j];
            match state {
                AttrState::Quoted(q) => {
                    if b == q {
                        state = AttrState::Space;
                    }
                }
                _ => {
                    if b == b'>' {
                        gt_pos = Some(j);
                        break;
                    }
                    if b == b'/' && j + 1 < len && bytes[j + 1] == b'>' {
                        if state != AttrState::UnquotedVal {
                            self_close_slash = Some(j);
                        }
                        gt_pos = Some(j + 1);
                        break;
                    }
                    state = match state {
                        AttrState::Space => {
                            if b.is_ascii_whitespace() || b == b'/' {
                                AttrState::Space
                            } else if b == b'"' || b == b'\'' {
                                AttrState::Quoted(b)
                            } else if b == b'=' {
                                AttrState::BeforeVal
                            } else {
                                AttrState::Name
                            }
                        }
                        AttrState::Name => {
                            if b.is_ascii_whitespace() {
                                AttrState::AfterName
                            } else if b == b'=' {
                                AttrState::BeforeVal
                            } else if b == b'"' || b == b'\'' {
                                AttrState::Quoted(b)
                            } else {
                                AttrState::Name
                            }
                        }
                        AttrState::AfterName => {
                            if b.is_ascii_whitespace() {
                                AttrState::AfterName
                            } else if b == b'=' {
                                AttrState::BeforeVal
                            } else if b == b'"' || b == b'\'' {
                                AttrState::Quoted(b)
                            } else {
                                AttrState::Name
                            }
                        }
                        AttrState::BeforeVal => {
                            if b.is_ascii_whitespace() {
                                AttrState::BeforeVal
                            } else if b == b'"' || b == b'\'' {
                                AttrState::Quoted(b)
                            } else {
                                AttrState::UnquotedVal
                            }
                        }
                        AttrState::UnquotedVal => {
                            if b.is_ascii_whitespace() {
                                AttrState::Space
                            } else {
                                AttrState::UnquotedVal
                            }
                        }
                        AttrState::Quoted(_) => unreachable!(),
                    };
                }
            }
            j += 1;
        }

        let Some(gt) = gt_pos else {
            break;
        };

        let is_foreign = tag.eq_ignore_ascii_case("svg") || tag.eq_ignore_ascii_case("math");
        if let Some(slash) = self_close_slash {
            if foreign_depth == 0 && !is_foreign && !is_html_void_tag(tag) {
                let buf = out.get_or_insert_with(|| String::with_capacity(len + 64));
                buf.push_str(&html[last_copied..slash]);
                buf.push_str("></");
                buf.push_str(tag);
                buf.push('>');
                last_copied = gt + 1;
            }
        } else if is_foreign {
            foreign_depth += 1;
        } else if foreign_depth == 0 {
            if tag.eq_ignore_ascii_case("script") {
                raw_end_tag = Some("script");
            } else if tag.eq_ignore_ascii_case("style") {
                raw_end_tag = Some("style");
            }
        }

        i = gt + 1;
    }

    match out {
        Some(mut buf) => {
            buf.push_str(&html[last_copied..]);
            Cow::Owned(buf)
        }
        None => Cow::Borrowed(html),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sibling_queries_follow_final_child_order_and_ignore_non_elements() {
        // HTML5 moves the misplaced second paragraph before the table.
        let tree = parse_html(
            "<section><p id=first>One</p>text<!--gap--><hr>\
             <table><p id=second>Two</p></table></section>\
             <section><p id=single>Three</p></section>",
            ResourceLimits::default(),
            "sibling test",
        )
        .unwrap();
        let by_id = |id| tree.nodes.iter().position(|n| n.id() == Some(id)).unwrap();
        let first = by_id("first");
        let second = by_id("second");
        let single = by_id("single");
        let section = tree.node(first).parent.unwrap();
        let &[_, text, comment, hr, _, table] = tree.node(section).children.as_slice() else {
            panic!("expected the second paragraph before the table");
        };
        assert_eq!(tree.prev_element_sibling(first), None);
        assert_eq!(tree.next_element_sibling(first), Some(hr));
        assert_eq!(tree.prev_element_sibling(hr), Some(first));
        for id in [text, comment] {
            assert_eq!(tree.prev_element_sibling(id), Some(first));
            assert_eq!(tree.next_element_sibling(id), Some(hr));
            assert!(!tree.is_first_of_type(id));
            assert!(!tree.is_last_of_type(id));
        }
        assert_eq!(tree.prev_element_sibling(table), Some(second));
        assert_eq!(tree.next_element_sibling(second), Some(table));
        assert_eq!(tree.next_element_sibling(table), None);
        assert!(tree.is_first_of_type(first));
        assert!(!tree.is_last_of_type(first));
        assert!(!tree.is_first_of_type(second));
        assert!(tree.is_last_of_type(second));
        assert!(tree.is_first_of_type(single));
        assert!(tree.is_last_of_type(single));
    }

    #[test]
    fn expands_xhtml_self_closing_without_panicking_on_multibyte_utf8() {
        let src = r#"<div style="text-align:center"/><pre/><p>a < »中文« <i/>text</p><a href=https://example.com/>ok</a><svg><defs/><path d="M0 0"/></svg><script>var s = "<div/>";</script>"#;
        let expanded = expand_xhtml_self_closing(src);
        assert!(expanded.contains(r#"<div style="text-align:center"></div>"#));
        assert!(expanded.contains("<pre></pre>"));
        assert!(expanded.contains("<i></i>text"));
        assert!(expanded.contains("<a href=https://example.com/>ok</a>"));
        assert!(expanded.contains(r#"<svg><defs/><path d="M0 0"/></svg>"#));
        assert!(expanded.contains(r#"<script>var s = "<div/>";</script>"#));
    }
}
