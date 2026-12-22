use std::cell::RefCell;
use std::collections::HashMap;

use cssparser::{
    AtRuleParser, CowRcStr, DeclarationParser, ParseError, Parser, ParserState,
    QualifiedRuleParser, RuleBodyItemParser, RuleBodyParser, StyleSheetParser, Token,
    parse_important,
};
use sepia_core::{BlockSpacing, TextAlign};

use crate::ResourceLimits;
use crate::dom::{DomTree, NodeId};

/// Curated semantic CSS properties absorbed for reader-controlled typography (§4.2).
/// Hardcoded `color`, `background-color`, `font-family`, absolute body `font-size`,
/// and fixed `line-height` are intentionally stripped.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CssProps {
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<bool>,
    pub strikethrough: Option<bool>,
    pub text_align: Option<TextAlign>,
    pub text_indent: Option<bool>,
    /// Explicit inheritance overrides earlier declarations, unlike an omitted property.
    pub inherit_text_align: bool,
    pub inherit_text_indent: bool,
    pub margin_top: Option<BlockSpacing>,
    pub margin_bottom: Option<BlockSpacing>,
    pub display_none: Option<bool>,
    pub page_break_before: Option<bool>,
    pub has_border_left: Option<bool>,
    /// Significant relative font scale (`0.75..=1.6`); normal body sizes remain `None`.
    pub relative_scale: Option<f32>,
}

impl CssProps {
    pub fn apply_from(&mut self, other: &CssProps) {
        if other.bold.is_some() {
            self.bold = other.bold;
        }
        if other.italic.is_some() {
            self.italic = other.italic;
        }
        if other.underline.is_some() {
            self.underline = other.underline;
        }
        if other.strikethrough.is_some() {
            self.strikethrough = other.strikethrough;
        }
        if other.text_align.is_some() || other.inherit_text_align {
            self.text_align = other.text_align;
            self.inherit_text_align = other.inherit_text_align;
        }
        if other.text_indent.is_some() || other.inherit_text_indent {
            self.text_indent = other.text_indent;
            self.inherit_text_indent = other.inherit_text_indent;
        }
        if other.margin_top.is_some() {
            self.margin_top = other.margin_top;
        }
        if other.margin_bottom.is_some() {
            self.margin_bottom = other.margin_bottom;
        }
        if other.display_none.is_some() {
            self.display_none = other.display_none;
        }
        if other.page_break_before.is_some() {
            self.page_break_before = other.page_break_before;
        }
        if other.has_border_left.is_some() {
            self.has_border_left = other.has_border_left;
        }
        if other.relative_scale.is_some() {
            self.relative_scale = other.relative_scale;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AttrMatch {
    Exists,
    Exact,
    Includes,
    DashMatch,
    Prefix,
    Suffix,
    Substring,
}

#[derive(Debug, Clone)]
struct AttrSelector {
    name: String,
    local_only: bool,
    matcher: AttrMatch,
    value: String,
    case_insensitive: bool,
}

impl AttrSelector {
    fn matches(&self, node: &crate::dom::DomNode) -> bool {
        let actual = if self.local_only {
            node.attr_local(&self.name)
        } else {
            node.attr(&self.name)
        };
        let Some(actual) = actual else {
            return false;
        };
        if self.matcher == AttrMatch::Exists {
            return true;
        }
        let matches_str = |haystack: &str, needle: &str| match self.matcher {
            AttrMatch::Exists => true,
            AttrMatch::Exact => haystack == needle,
            AttrMatch::Includes => {
                !needle.is_empty() && haystack.split_whitespace().any(|w| w == needle)
            }
            AttrMatch::DashMatch => {
                haystack == needle
                    || haystack
                        .strip_prefix(needle)
                        .is_some_and(|rest| rest.starts_with('-'))
            }
            AttrMatch::Prefix => !needle.is_empty() && haystack.starts_with(needle),
            AttrMatch::Suffix => !needle.is_empty() && haystack.ends_with(needle),
            AttrMatch::Substring => !needle.is_empty() && haystack.contains(needle),
        };
        if self.case_insensitive {
            let a = actual.to_ascii_lowercase();
            let v = self.value.to_ascii_lowercase();
            matches_str(&a, &v)
        } else {
            matches_str(actual, &self.value)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PseudoClass {
    FirstChild,
    LastChild,
    OnlyChild,
    FirstOfType,
    LastOfType,
    OnlyOfType,
    Link,
}

impl PseudoClass {
    fn matches(self, dom: &DomTree, node_id: NodeId) -> bool {
        match self {
            Self::FirstChild => dom.prev_element_sibling(node_id).is_none(),
            Self::LastChild => dom.next_element_sibling(node_id).is_none(),
            Self::OnlyChild => {
                dom.prev_element_sibling(node_id).is_none()
                    && dom.next_element_sibling(node_id).is_none()
            }
            Self::FirstOfType => dom.is_first_of_type(node_id),
            Self::LastOfType => dom.is_last_of_type(node_id),
            Self::OnlyOfType => dom.is_first_of_type(node_id) && dom.is_last_of_type(node_id),
            Self::Link => {
                let node = dom.node(node_id);
                node.tag_name()
                    .is_some_and(|t| t.eq_ignore_ascii_case("a") || t.eq_ignore_ascii_case("area"))
                    && node.attr("href").is_some()
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
struct CompoundSelector {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<AttrSelector>,
    pseudos: Vec<PseudoClass>,
    universal: bool,
}

impl CompoundSelector {
    fn is_empty(&self) -> bool {
        self.tag.is_none()
            && self.id.is_none()
            && self.classes.is_empty()
            && self.attrs.is_empty()
            && self.pseudos.is_empty()
            && !self.universal
    }

    fn matches(&self, dom: &DomTree, node_id: NodeId) -> bool {
        let node = dom.node(node_id);
        let Some(tag_name) = node.tag_name() else {
            return false;
        };
        if let Some(req_tag) = &self.tag
            && !tag_name.eq_ignore_ascii_case(req_tag)
        {
            return false;
        }
        if let Some(req_id) = &self.id
            && node.id() != Some(req_id.as_str())
        {
            return false;
        }
        for cls in &self.classes {
            if !node.classes().any(|c| c == cls) {
                return false;
            }
        }
        for attr in &self.attrs {
            if !attr.matches(node) {
                return false;
            }
        }
        for &pseudo in &self.pseudos {
            if !pseudo.matches(dom, node_id) {
                return false;
            }
        }
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Combinator {
    Descendant,
    Child,
    AdjacentSibling,
    GeneralSibling,
}

#[derive(Debug, Clone)]
struct ComplexSelector {
    /// Stored left-to-right; `combinators[i]` connects `parts[i]` to `parts[i + 1]`.
    parts: Vec<CompoundSelector>,
    combinators: Vec<Combinator>,
    specificity: (u32, u32, u32),
}

/// A selector's position in the ordered list of stylesheets for this chapter.
type SelectorId = (usize, usize);

// Bound memory independently of the product of selectors and parent nodes.
const MAX_SIBLING_SEARCHES: usize = 4096;

#[derive(Clone, Copy)]
struct SiblingMatch {
    before: NodeId,
    found: Option<(NodeId, usize)>,
}

/// A shared stylesheet can be used by many chapters. Only cache matches within one DOM.
pub(crate) struct Cascade<'a> {
    sheets: &'a [&'a StyleSheet],
    dom: &'a DomTree,
    // Last search for each selector, general sibling combinator and parent.
    siblings: RefCell<HashMap<(SelectorId, usize, NodeId), SiblingMatch>>,
}

impl ComplexSelector {
    fn matches(&self, cascade: &Cascade<'_>, selector: SelectorId, node_id: NodeId) -> bool {
        let Some(last) = self.parts.len().checked_sub(1) else {
            return false;
        };
        let Some((mut anchor, mut first)) = self.match_chain(cascade, selector, node_id, last)
        else {
            return false;
        };

        // A different ancestor can have different siblings. Check all sibling and child
        // constraints before accepting it. The next descendant gap can then only look higher.
        let dom = cascade.dom;
        let max_ancestors = ResourceLimits::default().max_dom_depth + 1; // Include <html> above <body>.
        while first > 0 {
            let matched = std::iter::successors(dom.node(anchor).parent, |&id| dom.node(id).parent)
                .take(max_ancestors)
                .find_map(|id| self.match_chain(cascade, selector, id, first - 1));
            let Some(next) = matched else {
                return false;
            };
            (anchor, first) = next;
        }
        true
    }

    /// Match everything up to the next descendant gap without recursive backtracking.
    fn match_chain(
        &self,
        cascade: &Cascade<'_>,
        selector: SelectorId,
        id: NodeId,
        index: usize,
    ) -> Option<(NodeId, usize)> {
        let (mut anchor, mut first) = self.match_direct_chain(cascade.dom, id, index)?;
        while first > 0 && self.combinators[first - 1] == Combinator::GeneralSibling {
            // Siblings share all ancestors. The nearest matching direct chain also
            // keeps every earlier candidate available for the remaining `~` combinators.
            (anchor, first) = self.match_previous_sibling(cascade, selector, anchor, first - 1)?;
        }
        Some((anchor, first))
    }

    fn match_previous_sibling(
        &self,
        cascade: &Cascade<'_>,
        selector: SelectorId,
        anchor: NodeId,
        index: usize,
    ) -> Option<(NodeId, usize)> {
        let dom = cascade.dom;
        let key = (selector, index, dom.node(anchor).parent?);
        let mut cache = cascade.siblings.borrow_mut();
        let previous = cache.get(&key).copied();
        // While walking in document order, only check siblings since the last search.
        // For out-of-order queries, reuse a hit or miss only on reaching that exact node.
        let mut before = anchor;
        let found = loop {
            if let Some(cached) = previous
                && before == cached.before
            {
                break cached.found;
            }
            let Some(id) = dom.prev_element_sibling(before) else {
                break None;
            };
            if let Some(hit) = self.match_direct_chain(dom, id, index) {
                break Some(hit);
            }
            before = id;
        };
        if previous.is_none() && cache.len() >= MAX_SIBLING_SEARCHES {
            cache.clear();
        }
        cache.insert(
            key,
            SiblingMatch {
                before: anchor,
                found,
            },
        );
        found
    }

    /// Match the entire deterministic run joined by `>` and `+` before searching across ` ` or `~`.
    fn match_direct_chain(
        &self,
        dom: &DomTree,
        mut id: NodeId,
        mut index: usize,
    ) -> Option<(NodeId, usize)> {
        while self.parts[index].matches(dom, id) {
            if index == 0 {
                return Some((id, 0));
            }
            match self.combinators[index - 1] {
                Combinator::Child => {
                    id = dom.node(id).parent?;
                    index -= 1;
                }
                Combinator::AdjacentSibling => {
                    id = dom.prev_element_sibling(id)?;
                    index -= 1;
                }
                Combinator::Descendant | Combinator::GeneralSibling => {
                    return Some((id, index));
                }
            }
        }
        None
    }
}

#[derive(Debug, Clone)]
struct CssRule {
    selectors: Vec<ComplexSelector>,
    props: CssProps,
    order: usize,
}

#[derive(Debug, Clone)]
struct IndexedSelector {
    selector: ComplexSelector,
    props: CssProps,
    order: usize,
}

type MatchedRule<'a> = ((u32, u32, u32), (usize, usize), &'a CssProps);

#[derive(Debug, Default)]
pub struct StyleSheet {
    selectors: Vec<IndexedSelector>,
    by_id: HashMap<String, Vec<usize>>,
    by_class: HashMap<String, Vec<usize>>,
    by_tag: HashMap<String, Vec<usize>>,
    universal: Vec<usize>,
    next_order: usize,
}

impl StyleSheet {
    /// Estimated resident size, including the allocations owned by selector
    /// parts and the separate keys and match lists in each lookup table.
    pub(crate) fn approx_bytes(&self) -> usize {
        let mut bytes = size_of::<Self>()
            + self.selectors.capacity() * size_of::<IndexedSelector>()
            + self.universal.capacity() * size_of::<usize>();
        for entry in &self.selectors {
            let selector = &entry.selector;
            bytes += selector.parts.capacity() * size_of::<CompoundSelector>()
                + selector.combinators.capacity() * size_of::<Combinator>();
            for part in &selector.parts {
                bytes += part.tag.as_ref().map_or(0, String::capacity)
                    + part.id.as_ref().map_or(0, String::capacity)
                    + part.classes.capacity() * size_of::<String>()
                    + part.classes.iter().map(String::capacity).sum::<usize>()
                    + part.attrs.capacity() * size_of::<AttrSelector>()
                    + part
                        .attrs
                        .iter()
                        .map(|a| a.name.capacity() + a.value.capacity())
                        .sum::<usize>()
                    + part.pseudos.capacity() * size_of::<PseudoClass>();
            }
        }
        for index in [&self.by_id, &self.by_class, &self.by_tag] {
            bytes += index.capacity() * size_of::<(String, Vec<usize>)>();
            for (key, bucket) in index {
                bytes += key.capacity() + bucket.capacity() * size_of::<usize>();
            }
        }
        bytes
    }

    pub fn is_empty(&self) -> bool {
        self.selectors.is_empty()
    }

    pub fn parse_append(&mut self, css: &str) {
        let mut parser = Parser::new(css);
        let mut rule_parser = TopLevelParser {
            next_order: self.next_order,
        };
        for item in StyleSheetParser::new(&mut parser, &mut rule_parser) {
            if let Ok(rule) = item
                && !rule.selectors.is_empty()
                && rule.props != CssProps::default()
            {
                for sel in rule.selectors {
                    let Some(last) = sel.parts.last() else {
                        continue;
                    };
                    let idx = self.selectors.len();
                    if let Some(id) = &last.id {
                        self.by_id.entry(id.clone()).or_default().push(idx);
                    } else if let Some(cls) = last.classes.first() {
                        self.by_class.entry(cls.clone()).or_default().push(idx);
                    } else if let Some(tag) = &last.tag {
                        self.by_tag.entry(tag.clone()).or_default().push(idx);
                    } else {
                        self.universal.push(idx);
                    }
                    self.selectors.push(IndexedSelector {
                        selector: sel,
                        props: rule.props,
                        order: rule.order,
                    });
                }
            }
        }
        self.next_order = rule_parser.next_order;
    }

    /// Avoid allocating an overflow list when at most one selector matches.
    fn collect_matches<'a>(
        &'a self,
        cascade: &Cascade<'_>,
        node_id: NodeId,
        sheet_rank: usize,
        first: &mut Option<MatchedRule<'a>>,
        overflow: &mut Vec<MatchedRule<'a>>,
    ) {
        if self.selectors.is_empty() {
            return;
        }
        let node = cascade.dom.node(node_id);
        let Some(tag_name) = node.tag_name() else {
            return;
        };

        let mut check_bucket = |bucket: &[usize]| {
            for &idx in bucket {
                let entry = &self.selectors[idx];
                if entry.selector.matches(cascade, (sheet_rank, idx), node_id) {
                    let hit = (
                        entry.selector.specificity,
                        (sheet_rank, entry.order),
                        &entry.props,
                    );
                    if overflow.is_empty() {
                        if let Some(prev) = first.take() {
                            overflow.push(prev);
                            overflow.push(hit);
                        } else {
                            *first = Some(hit);
                        }
                    } else {
                        overflow.push(hit);
                    }
                }
            }
        };

        if !self.by_id.is_empty()
            && let Some(id) = node.id()
            && let Some(bucket) = self.by_id.get(id)
        {
            check_bucket(bucket);
        }
        if !self.by_class.is_empty() {
            for cls in node.classes() {
                if let Some(bucket) = self.by_class.get(cls) {
                    check_bucket(bucket);
                }
            }
        }
        if !self.by_tag.is_empty() {
            if let Some(bucket) = self.by_tag.get(tag_name) {
                check_bucket(bucket);
            } else if tag_name.bytes().any(|b| b.is_ascii_uppercase())
                && let Some(bucket) = self.by_tag.get(&tag_name.to_ascii_lowercase())
            {
                check_bucket(bucket);
            }
        }
        if !self.universal.is_empty() {
            check_bucket(&self.universal);
        }
    }

    /// Computes matched CSS properties for `node_id` from all stylesheet rules plus inline `style`.
    pub fn compute_node_props(&self, dom: &DomTree, node_id: NodeId) -> CssProps {
        Cascade::new(&[self], dom).compute_node_props(node_id)
    }
}

impl<'a> Cascade<'a> {
    pub(crate) fn new(sheets: &'a [&'a StyleSheet], dom: &'a DomTree) -> Self {
        Self {
            sheets,
            dom,
            siblings: RefCell::default(),
        }
    }

    /// Computes matched CSS properties across an ordered cascade of stylesheets plus inline `style`.
    pub(crate) fn compute_node_props(&self, node_id: NodeId) -> CssProps {
        let mut first = None;
        let mut overflow = Vec::new();
        for (rank, sheet) in self.sheets.iter().enumerate() {
            sheet.collect_matches(self, node_id, rank, &mut first, &mut overflow);
        }

        let mut props = if !overflow.is_empty() {
            overflow.sort_unstable_by_key(|(spec, order, _)| (*spec, *order));
            let mut props = CssProps::default();
            for (_, _, rule_props) in overflow {
                props.apply_from(rule_props);
            }
            props
        } else if let Some((_, _, rule_props)) = first {
            *rule_props
        } else {
            CssProps::default()
        };

        if let Some(inline) = self.dom.node(node_id).attr("style")
            && !inline.trim().is_empty()
        {
            let inline_props = parse_inline_style(inline);
            props.apply_from(&inline_props);
        }

        props
    }
}

pub fn parse_inline_style(style_attr: &str) -> CssProps {
    let mut parser = Parser::new(style_attr);
    parse_declaration_block(&mut parser)
}

struct TopLevelParser {
    next_order: usize,
}

impl<'i> AtRuleParser<'i> for TopLevelParser {
    type Prelude = ();
    type AtRule = CssRule;
    type Error = ();
    // Rejects all at-rules (`@import`, `@font-face`, `@page`, etc.) — prevents external loads.
}

impl<'i> QualifiedRuleParser<'i> for TopLevelParser {
    type Prelude = Vec<ComplexSelector>;
    type QualifiedRule = CssRule;
    type Error = ();

    fn parse_prelude(
        &mut self,
        input: &mut Parser<'i>,
    ) -> Result<Self::Prelude, ParseError<Self::Error>> {
        let selectors = parse_selector_list(input);
        if selectors.is_empty() {
            return Err(ParseError::custom(()));
        }
        Ok(selectors)
    }

    fn parse_block(
        &mut self,
        prelude: Self::Prelude,
        _start: &ParserState,
        input: &mut Parser<'i>,
    ) -> Result<Self::QualifiedRule, ParseError<Self::Error>> {
        let props = parse_declaration_block(input);
        let order = self.next_order;
        self.next_order += 1;
        Ok(CssRule {
            selectors: prelude,
            props,
            order,
        })
    }
}

fn parse_selector_list(input: &mut Parser<'_>) -> Vec<ComplexSelector> {
    let mut list = Vec::new();
    let mut parts: Vec<CompoundSelector> = Vec::new();
    let mut combinators: Vec<Combinator> = Vec::new();
    let mut cur = CompoundSelector::default();
    let mut pending_comb: Option<Combinator> = None;
    let mut invalid = false;

    let flush_selector = |list: &mut Vec<ComplexSelector>,
                          parts: &mut Vec<CompoundSelector>,
                          combinators: &mut Vec<Combinator>,
                          cur: &mut CompoundSelector,
                          pending_comb: &mut Option<Combinator>,
                          invalid: &mut bool| {
        if !cur.is_empty() {
            parts.push(std::mem::take(cur));
        } else if matches!(
            *pending_comb,
            Some(Combinator::Child | Combinator::AdjacentSibling | Combinator::GeneralSibling)
        ) {
            *invalid = true;
        }
        *pending_comb = None;
        if !*invalid && !parts.is_empty() && combinators.len() + 1 == parts.len() {
            let mut ids = 0u32;
            let mut classes = 0u32;
            let mut tags = 0u32;
            for p in parts.iter() {
                if p.id.is_some() {
                    ids += 1;
                }
                classes += (p.classes.len() + p.attrs.len() + p.pseudos.len()) as u32;
                if p.tag.is_some() {
                    tags += 1;
                }
            }
            list.push(ComplexSelector {
                parts: std::mem::take(parts),
                combinators: std::mem::take(combinators),
                specificity: (ids, classes, tags),
            });
        } else {
            parts.clear();
            combinators.clear();
        }
        *invalid = false;
    };

    while let Ok(tok) = input.next_including_whitespace_and_comments().cloned() {
        match tok {
            Token::Comment(_) => {}
            Token::WhiteSpace(_) => {
                if !cur.is_empty() && pending_comb.is_none() {
                    pending_comb = Some(Combinator::Descendant);
                }
            }
            Token::Comma => {
                flush_selector(
                    &mut list,
                    &mut parts,
                    &mut combinators,
                    &mut cur,
                    &mut pending_comb,
                    &mut invalid,
                );
            }
            Token::Delim(c @ ('>' | '+' | '~')) if !invalid => {
                if !cur.is_empty() {
                    parts.push(std::mem::take(&mut cur));
                }
                if parts.is_empty()
                    || matches!(
                        pending_comb,
                        Some(
                            Combinator::Child
                                | Combinator::AdjacentSibling
                                | Combinator::GeneralSibling
                        )
                    )
                {
                    invalid = true;
                } else {
                    pending_comb = Some(match c {
                        '>' => Combinator::Child,
                        '+' => Combinator::AdjacentSibling,
                        _ => Combinator::GeneralSibling,
                    });
                }
            }
            Token::Delim('*') if !invalid => {
                if !commit_pending_combinator(
                    &mut parts,
                    &mut combinators,
                    &mut cur,
                    &mut pending_comb,
                ) {
                    invalid = true;
                    continue;
                }
                cur.universal = true;
            }
            Token::Ident(name) if !invalid => {
                if !commit_pending_combinator(
                    &mut parts,
                    &mut combinators,
                    &mut cur,
                    &mut pending_comb,
                ) {
                    invalid = true;
                    continue;
                }
                cur.tag = Some(name.to_ascii_lowercase());
            }
            Token::IDHash(id) | Token::Hash(id) if !invalid => {
                if !commit_pending_combinator(
                    &mut parts,
                    &mut combinators,
                    &mut cur,
                    &mut pending_comb,
                ) {
                    invalid = true;
                    continue;
                }
                cur.id = Some(id.to_string());
            }
            Token::Delim('.') if !invalid => {
                if !commit_pending_combinator(
                    &mut parts,
                    &mut combinators,
                    &mut cur,
                    &mut pending_comb,
                ) {
                    invalid = true;
                    continue;
                }
                if let Ok(Token::Ident(cls)) =
                    input.next_including_whitespace_and_comments().cloned()
                {
                    cur.classes.push(cls.to_string());
                } else {
                    invalid = true;
                }
            }
            Token::SquareBracketBlock if !invalid => {
                if !commit_pending_combinator(
                    &mut parts,
                    &mut combinators,
                    &mut cur,
                    &mut pending_comb,
                ) {
                    invalid = true;
                    continue;
                }
                match input.parse_nested_block(parse_attr_selector) {
                    Ok(attr) => cur.attrs.push(attr),
                    Err(_) => invalid = true,
                }
            }
            Token::Colon if !invalid => {
                if !commit_pending_combinator(
                    &mut parts,
                    &mut combinators,
                    &mut cur,
                    &mut pending_comb,
                ) {
                    invalid = true;
                    continue;
                }
                if let Ok(Token::Ident(name)) =
                    input.next_including_whitespace_and_comments().cloned()
                {
                    match name.to_ascii_lowercase().as_str() {
                        "first-child" => cur.pseudos.push(PseudoClass::FirstChild),
                        "last-child" => cur.pseudos.push(PseudoClass::LastChild),
                        "only-child" => cur.pseudos.push(PseudoClass::OnlyChild),
                        "first-of-type" => cur.pseudos.push(PseudoClass::FirstOfType),
                        "last-of-type" => cur.pseudos.push(PseudoClass::LastOfType),
                        "only-of-type" => cur.pseudos.push(PseudoClass::OnlyOfType),
                        "link" | "visited" | "any-link" => cur.pseudos.push(PseudoClass::Link),
                        _ => invalid = true,
                    }
                } else {
                    // Reject `::pseudo-element`, functional pseudo-classes, and malformed `:` cleanly.
                    invalid = true;
                }
            }
            _ => {
                invalid = true;
            }
        }
    }

    flush_selector(
        &mut list,
        &mut parts,
        &mut combinators,
        &mut cur,
        &mut pending_comb,
        &mut invalid,
    );
    list
}

fn parse_attr_selector(input: &mut Parser<'_>) -> Result<AttrSelector, ParseError<()>> {
    let mut local_only = false;
    let name = match input.next().cloned() {
        Ok(Token::Delim('*')) => {
            input.expect_delim('|')?;
            local_only = true;
            input.expect_ident()?.to_ascii_lowercase()
        }
        Ok(Token::Delim('|')) => input.expect_ident()?.to_ascii_lowercase(),
        Ok(Token::Ident(first)) => {
            if input.try_parse(|i| i.expect_delim('|')).is_ok() {
                local_only = true;
                input.expect_ident()?.to_ascii_lowercase()
            } else {
                first.to_ascii_lowercase()
            }
        }
        _ => return Err(ParseError::custom(())),
    };

    if input.is_exhausted() {
        return Ok(AttrSelector {
            name,
            local_only,
            matcher: AttrMatch::Exists,
            value: String::new(),
            case_insensitive: false,
        });
    }

    let matcher = match input.next().cloned() {
        Ok(Token::Delim('=')) => AttrMatch::Exact,
        Ok(Token::IncludeMatch) => AttrMatch::Includes,
        Ok(Token::DashMatch) => AttrMatch::DashMatch,
        Ok(Token::PrefixMatch) => AttrMatch::Prefix,
        Ok(Token::SuffixMatch) => AttrMatch::Suffix,
        Ok(Token::SubstringMatch) => AttrMatch::Substring,
        _ => return Err(ParseError::custom(())),
    };

    let value = match input.next().cloned() {
        Ok(Token::QuotedString(s)) | Ok(Token::Ident(s)) => s.to_string(),
        _ => return Err(ParseError::custom(())),
    };

    let mut case_insensitive = false;
    if !input.is_exhausted() {
        match input.next().cloned() {
            Ok(Token::Ident(flag)) if flag.eq_ignore_ascii_case("i") => {
                case_insensitive = true;
            }
            Ok(Token::Ident(flag)) if flag.eq_ignore_ascii_case("s") => {}
            _ => return Err(ParseError::custom(())),
        }
    }
    if !input.is_exhausted() {
        return Err(ParseError::custom(()));
    }

    Ok(AttrSelector {
        name,
        local_only,
        matcher,
        value,
        case_insensitive,
    })
}

fn commit_pending_combinator(
    parts: &mut Vec<CompoundSelector>,
    combinators: &mut Vec<Combinator>,
    cur: &mut CompoundSelector,
    pending_comb: &mut Option<Combinator>,
) -> bool {
    if let Some(comb) = pending_comb.take() {
        if !cur.is_empty() {
            parts.push(std::mem::take(cur));
        }
        if parts.is_empty() {
            return false;
        }
        combinators.push(comb);
    }
    true
}

struct DeclItemParser;

impl<'i> AtRuleParser<'i> for DeclItemParser {
    type Prelude = ();
    type AtRule = CssProps;
    type Error = ();
}

impl<'i> QualifiedRuleParser<'i> for DeclItemParser {
    type Prelude = ();
    type QualifiedRule = CssProps;
    type Error = ();
}

impl<'i> RuleBodyItemParser<'i, CssProps, ()> for DeclItemParser {
    fn parse_declarations(&self) -> bool {
        true
    }

    fn parse_qualified(&self) -> bool {
        false
    }
}

impl<'i> DeclarationParser<'i> for DeclItemParser {
    type Declaration = CssProps;
    type Error = ();

    fn parse_value(
        &mut self,
        name: CowRcStr<'i>,
        input: &mut Parser<'i>,
        _declaration_start: &ParserState,
    ) -> Result<Self::Declaration, ParseError<Self::Error>> {
        let prop = name.to_ascii_lowercase();
        let mut out = CssProps::default();

        match prop.as_str() {
            // Explicitly stripped properties (hardcoded colors, fonts, fixed line-height):
            "color" | "background" | "background-color" | "font-family" | "line-height" => {
                consume_rest(input);
                return Ok(out);
            }
            "font-weight" => {
                if let Ok(tok) = input.next().cloned() {
                    match tok {
                        Token::Ident(ref s) => {
                            let low = s.to_ascii_lowercase();
                            if low == "bold" || low == "bolder" {
                                out.bold = Some(true);
                            } else if low == "normal" || low == "lighter" {
                                out.bold = Some(false);
                            }
                        }
                        Token::Number { value, .. } => {
                            out.bold = Some(value >= 600.0);
                        }
                        _ => {}
                    }
                }
            }
            "font-style" => {
                if let Ok(Token::Ident(s)) = input.next().cloned() {
                    let low = s.to_ascii_lowercase();
                    if low == "italic" || low == "oblique" {
                        out.italic = Some(true);
                    } else if low == "normal" {
                        out.italic = Some(false);
                    }
                }
            }
            "text-decoration" | "text-decoration-line" => {
                while let Ok(tok) = input.next().cloned() {
                    if let Token::Ident(s) = tok {
                        match s.to_ascii_lowercase().as_str() {
                            "underline" => out.underline = Some(true),
                            "line-through" => out.strikethrough = Some(true),
                            "none" => {
                                out.underline = Some(false);
                                out.strikethrough = Some(false);
                            }
                            _ => {}
                        }
                    }
                }
            }
            "text-align" => {
                if let Ok(Token::Ident(s)) = input.next().cloned() {
                    out.text_align = match s.to_ascii_lowercase().as_str() {
                        "center" => Some(TextAlign::Center),
                        "right" => Some(TextAlign::Right),
                        "end" => Some(TextAlign::End),
                        "justify" => Some(TextAlign::Justify),
                        "left" => Some(TextAlign::Left),
                        "start" | "initial" => Some(TextAlign::Start),
                        "unset" | "inherit" => {
                            out.inherit_text_align = true;
                            None
                        }
                        _ => None,
                    };
                }
            }
            "text-indent" => {
                if let Some(em) = parse_length_em(input) {
                    out.text_indent = Some(em > 0.25);
                } else if let Ok(Token::Ident(s)) = input.next().cloned() {
                    match s.to_ascii_lowercase().as_str() {
                        "initial" => out.text_indent = Some(false),
                        "unset" | "inherit" => out.inherit_text_indent = true,
                        _ => {}
                    }
                }
            }
            "margin-top" => {
                if let Some(em) = parse_length_em(input) {
                    out.margin_top = Some(classify_spacing(em));
                }
            }
            "margin-bottom" => {
                if let Some(em) = parse_length_em(input) {
                    out.margin_bottom = Some(classify_spacing(em));
                }
            }
            "margin" => {
                let mut vals = Vec::new();
                while vals.len() < 4 {
                    if input.try_parse(parse_important).is_ok() {
                        break;
                    }
                    if let Some(em) = parse_length_em(input) {
                        vals.push(em);
                    } else if input.try_parse(|i| i.expect_ident_matching("auto")).is_ok() {
                        vals.push(0.0);
                    } else {
                        break;
                    }
                }
                match vals.as_slice() {
                    [all] => {
                        let s = classify_spacing(*all);
                        out.margin_top = Some(s);
                        out.margin_bottom = Some(s);
                    }
                    [tb, _] => {
                        let s = classify_spacing(*tb);
                        out.margin_top = Some(s);
                        out.margin_bottom = Some(s);
                    }
                    [t, _, b] | [t, _, b, _] => {
                        out.margin_top = Some(classify_spacing(*t));
                        out.margin_bottom = Some(classify_spacing(*b));
                    }
                    _ => {}
                }
            }
            "display" => {
                if let Ok(Token::Ident(s)) = input.next().cloned() {
                    if s.eq_ignore_ascii_case("none") {
                        out.display_none = Some(true);
                    } else {
                        out.display_none = Some(false);
                    }
                }
            }
            "page-break-before" | "break-before" => {
                if let Ok(Token::Ident(s)) = input.next().cloned() {
                    let low = s.to_ascii_lowercase();
                    if matches!(low.as_str(), "always" | "page" | "right" | "left") {
                        out.page_break_before = Some(true);
                    } else if low == "auto" || low == "avoid" {
                        out.page_break_before = Some(false);
                    }
                }
            }
            "border-left" | "border-left-width" => {
                let mut saw_none_or_zero = false;
                let mut saw_positive = false;
                while let Ok(tok) = input.next().cloned() {
                    match tok {
                        Token::Ident(s) => {
                            let low = s.to_ascii_lowercase();
                            if low == "none" || low == "hidden" {
                                saw_none_or_zero = true;
                            } else if matches!(
                                low.as_str(),
                                "solid"
                                    | "dashed"
                                    | "dotted"
                                    | "double"
                                    | "thin"
                                    | "medium"
                                    | "thick"
                            ) {
                                saw_positive = true;
                            }
                        }
                        Token::Dimension { value, .. } | Token::Number { value, .. } => {
                            if value > 0.0 {
                                saw_positive = true;
                            } else {
                                saw_none_or_zero = true;
                            }
                        }
                        _ => {}
                    }
                }
                if saw_positive && !saw_none_or_zero {
                    out.has_border_left = Some(true);
                } else if saw_none_or_zero {
                    out.has_border_left = Some(false);
                }
            }
            "font-size" => {
                // Only preserve SIGNIFICANT relative size differences; strip normal/absolute overrides.
                if let Ok(tok) = input.next().cloned() {
                    let rel = match tok {
                        Token::Dimension { value, unit, .. } => {
                            let u = unit.to_ascii_lowercase();
                            if u == "em" || u == "rem" {
                                Some(value)
                            } else {
                                None // strip absolute px/pt/cm
                            }
                        }
                        Token::Percentage { unit_value, .. } => Some(unit_value),
                        Token::Ident(s) => match s.to_ascii_lowercase().as_str() {
                            "xx-small" | "x-small" | "small" | "smaller" => Some(0.85),
                            "large" | "larger" => Some(1.25),
                            "x-large" => Some(1.4),
                            "xx-large" => Some(1.6),
                            _ => None,
                        },
                        _ => None,
                    };
                    if let Some(scale) = rel
                        && (scale <= 0.88 || scale >= 1.2)
                    {
                        out.relative_scale = Some(scale.clamp(0.75, 1.65));
                    }
                }
            }
            _ => {}
        }

        consume_rest(input);
        Ok(out)
    }
}

fn parse_declaration_block(input: &mut Parser<'_>) -> CssProps {
    let mut props = CssProps::default();
    let mut decl_parser = DeclItemParser;
    for d in RuleBodyParser::new(input, &mut decl_parser).flatten() {
        props.apply_from(&d);
    }
    props
}

fn parse_length_em(input: &mut Parser<'_>) -> Option<f32> {
    let state = input.state();
    match input.next().cloned() {
        Ok(Token::Number { value: 0.0, .. }) => Some(0.0),
        Ok(Token::Dimension { value, unit, .. }) => {
            let em = match unit.to_ascii_lowercase().as_str() {
                "em" | "rem" => value,
                "px" => value / 16.0,
                "pt" => value / 12.0,
                "ex" | "ch" => value * 0.5,
                _ => value / 16.0,
            };
            Some(em)
        }
        Ok(Token::Percentage { unit_value, .. }) => Some(unit_value * 10.0),
        _ => {
            input.reset(&state);
            None
        }
    }
}

fn classify_spacing(em: f32) -> BlockSpacing {
    if em <= 0.05 {
        BlockSpacing::None
    } else if em >= 1.35 {
        BlockSpacing::Large
    } else {
        BlockSpacing::Normal
    }
}

fn consume_rest(input: &mut Parser<'_>) {
    while input.next().is_ok() {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::parse_html;

    #[test]
    fn sibling_matches_observe_new_candidates_and_stay_local_to_each_stylesheet() {
        let dom = parse_html(
            "<p>A</p><p>B</p><h1>Heading</h1><p>C</p><p>D</p><p>E</p>",
            ResourceLimits::default(),
            "selector test",
        )
        .unwrap();
        let paragraphs: Vec<_> = dom
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.tag_name() == Some("p"))
            .map(|(id, _)| id)
            .collect();
        let mut first = StyleSheet::default();
        first
            .parse_append("h1 ~ p { font-weight: bold } h1 ~ p ~ p { text-decoration: underline }");
        let mut second = StyleSheet::default();
        second.parse_append("h2 ~ p { display: none }");
        let sheets = [&first, &second];
        let cascade = Cascade::new(&sheets, &dom);

        // Revisit a paragraph before the heading after caching a successful match.
        for i in [0, 1, 2, 3, 4, 1, 4] {
            let props = cascade.compute_node_props(paragraphs[i]);
            assert_eq!(props.bold, (i >= 2).then_some(true));
            assert_eq!(props.underline, (i >= 3).then_some(true));
            assert_eq!(props.display_none, None);
        }
    }

    #[test]
    fn descendant_matching_retries_ancestors_with_unsatisfied_sibling_selectors() {
        let dom = parse_html(
            "<h1>Heading</h1><hr><section><section><div><p>Text</p></div></section></section>",
            ResourceLimits::default(),
            "selector test",
        )
        .unwrap();
        let p = dom
            .nodes
            .iter()
            .position(|n| n.tag_name() == Some("p"))
            .unwrap();
        let mut sheet = StyleSheet::default();
        sheet.parse_append(
            "h1 ~ section p { font-weight: bold }
             body > h1 + hr ~ section > section p { font-style: italic }
             h1 + section p { display: none }
             h1 ~ section > div p { text-decoration: underline }",
        );
        let props = sheet.compute_node_props(&dom, p);
        assert_eq!(props.bold, Some(true));
        assert_eq!(props.italic, Some(true));
        assert_eq!(props.display_none, None);
        assert_eq!(props.underline, None);
    }

    #[test]
    fn descendant_matching_retries_only_incomplete_child_chains() {
        let dom = parse_html(
            "<section><div><div><div><p>Text</p></div></div></div></section>",
            ResourceLimits::default(),
            "selector test",
        )
        .unwrap();
        let p = dom
            .nodes
            .iter()
            .position(|n| n.tag_name() == Some("p"))
            .unwrap();
        let mut sheet = StyleSheet::default();
        sheet.parse_append(
            "body section > div p { font-weight: bold }
             section > div > p { font-style: italic }
             .missing div div p { display: none }",
        );
        let props = sheet.compute_node_props(&dom, p);
        assert_eq!(props.bold, Some(true));
        assert_eq!(props.italic, None);
        assert_eq!(props.display_none, None);
    }

    #[test]
    fn matches_attribute_sibling_and_structural_pseudo_selectors() {
        let dom = parse_html(
            r#"<nav epub:type="toc frontmatter"><ol type="1"><li><a href="c1.xhtml">Ch 1</a></li></ol></nav>
               <section><h1>Title</h1><p id="p1">First</p><p id="p2">Second</p><p id="p3">Third</p></section>"#,
            ResourceLimits::default(),
            "selector test",
        )
        .unwrap();
        let node_by =
            |pred: &dyn Fn(&crate::dom::DomNode) -> bool| dom.nodes.iter().position(pred).unwrap();
        let ol = node_by(&|n| n.tag_name() == Some("ol"));
        let p1 = node_by(&|n| n.id() == Some("p1"));
        let p2 = node_by(&|n| n.id() == Some("p2"));
        let p3 = node_by(&|n| n.id() == Some("p3"));
        let link = node_by(&|n| n.tag_name() == Some("a"));

        let mut sheet = StyleSheet::default();
        sheet.parse_append(
            r#"
            nav[epub|type~="toc"] ol[type="1"] { text-align: left; }
            p { text-indent: 2em; }
            h1 + p { text-indent: 0; }
            p:first-of-type { font-weight: bold; }
            h1 ~ p:last-child { text-align: initial; text-indent: initial; }
            a:link { font-style: italic; }
            p::first-letter { font-size: 2em; }
            > p { display: none; }
            "#,
        );

        assert_eq!(
            sheet.compute_node_props(&dom, ol).text_align,
            Some(TextAlign::Left)
        );
        let p1_props = sheet.compute_node_props(&dom, p1);
        assert_eq!(p1_props.text_indent, Some(false));
        assert_eq!(p1_props.bold, Some(true));
        assert_eq!(
            p1_props.relative_scale, None,
            "p::first-letter must not apply to whole <p>"
        );
        assert_eq!(
            p1_props.display_none, None,
            "leading combinator must be rejected"
        );

        let p2_props = sheet.compute_node_props(&dom, p2);
        assert_eq!(p2_props.text_indent, Some(true));
        assert_eq!(p2_props.bold, None);

        let p3_props = sheet.compute_node_props(&dom, p3);
        assert_eq!(p3_props.text_align, Some(TextAlign::Start));
        assert_eq!(p3_props.text_indent, Some(false));

        assert_eq!(sheet.compute_node_props(&dom, link).italic, Some(true));
    }
}
