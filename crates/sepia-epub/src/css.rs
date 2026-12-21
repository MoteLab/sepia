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
        if other.text_align.is_some() {
            self.text_align = other.text_align;
        }
        if other.text_indent.is_some() {
            self.text_indent = other.text_indent;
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

#[derive(Debug, Clone, Default)]
struct CompoundSelector {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    universal: bool,
}

impl CompoundSelector {
    fn is_empty(&self) -> bool {
        self.tag.is_none() && self.id.is_none() && self.classes.is_empty() && !self.universal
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
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Combinator {
    Descendant,
    Child,
}

#[derive(Debug, Clone)]
struct ComplexSelector {
    /// Stored left-to-right; `combinators[i]` connects `parts[i]` to `parts[i + 1]`.
    parts: Vec<CompoundSelector>,
    combinators: Vec<Combinator>,
    specificity: (u32, u32, u32),
}

impl ComplexSelector {
    fn matches(&self, dom: &DomTree, node_id: NodeId) -> bool {
        let Some(last) = self.parts.len().checked_sub(1) else {
            return false;
        };
        let Some((mut top, mut first)) = self.match_child_chain(dom, node_id, last) else {
            return false;
        };

        // The nearest complete child chain leaves every higher ancestor available
        // for the remaining selector, so each (node, part) is checked at most once.
        let max_ancestors = ResourceLimits::default().max_dom_depth + 1; // Include <html> above <body>.
        while first > 0 {
            let mut ancestors =
                std::iter::successors(dom.node(top).parent, |&id| dom.node(id).parent)
                    .take(max_ancestors);
            let Some(matched) = ancestors.find_map(|id| self.match_child_chain(dom, id, first - 1))
            else {
                return false;
            };
            (top, first) = matched;
        }
        true
    }

    /// Match the entire run joined by `>` before searching across a descendant gap.
    fn match_child_chain(
        &self,
        dom: &DomTree,
        mut id: NodeId,
        mut index: usize,
    ) -> Option<(NodeId, usize)> {
        while self.parts[index].matches(dom, id) {
            if index == 0 || self.combinators[index - 1] == Combinator::Descendant {
                return Some((id, index));
            }
            id = dom.node(id).parent?;
            index -= 1;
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

pub(crate) type MatchedRule<'a> = ((u32, u32, u32), (usize, usize), &'a CssProps);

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
                    + part.classes.iter().map(String::capacity).sum::<usize>();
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

    /// Collects matching rules from this sheet into `(first, overflow)` with zero heap
    /// allocation when 0 or 1 selectors match.
    pub(crate) fn collect_matches<'a>(
        &'a self,
        dom: &DomTree,
        node_id: NodeId,
        sheet_rank: usize,
        first: &mut Option<MatchedRule<'a>>,
        overflow: &mut Vec<MatchedRule<'a>>,
    ) {
        if self.selectors.is_empty() {
            return;
        }
        let node = dom.node(node_id);
        let Some(tag_name) = node.tag_name() else {
            return;
        };

        let mut check_bucket = |bucket: &[usize]| {
            for &idx in bucket {
                let entry = &self.selectors[idx];
                if entry.selector.matches(dom, node_id) {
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
        compute_cascade(&[self], dom, node_id)
    }
}

/// Computes matched CSS properties across an ordered cascade of stylesheets plus inline `style`.
pub(crate) fn compute_cascade(sheets: &[&StyleSheet], dom: &DomTree, node_id: NodeId) -> CssProps {
    let mut first = None;
    let mut overflow = Vec::new();
    for (rank, sheet) in sheets.iter().enumerate() {
        sheet.collect_matches(dom, node_id, rank, &mut first, &mut overflow);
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

    if let Some(inline) = dom.node(node_id).attr("style")
        && !inline.trim().is_empty()
    {
        let inline_props = parse_inline_style(inline);
        props.apply_from(&inline_props);
    }

    props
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
    let mut pending_ws = false;
    let mut pending_child = false;
    let mut invalid = false;

    let flush_selector = |list: &mut Vec<ComplexSelector>,
                          parts: &mut Vec<CompoundSelector>,
                          combinators: &mut Vec<Combinator>,
                          cur: &mut CompoundSelector,
                          invalid: &mut bool| {
        if !cur.is_empty() {
            parts.push(std::mem::take(cur));
        }
        if !*invalid && !parts.is_empty() && combinators.len() + 1 == parts.len() {
            let mut ids = 0u32;
            let mut classes = 0u32;
            let mut tags = 0u32;
            for p in parts.iter() {
                if p.id.is_some() {
                    ids += 1;
                }
                classes += p.classes.len() as u32;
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
                if !cur.is_empty() {
                    pending_ws = true;
                }
            }
            Token::Comma => {
                flush_selector(
                    &mut list,
                    &mut parts,
                    &mut combinators,
                    &mut cur,
                    &mut invalid,
                );
                pending_ws = false;
                pending_child = false;
            }
            Token::Delim('>') => {
                if !cur.is_empty() {
                    parts.push(std::mem::take(&mut cur));
                }
                pending_child = true;
                pending_ws = false;
            }
            Token::Delim('+') | Token::Delim('~') | Token::Colon => {
                // Skip unsupported sibling/pseudo selectors cleanly without poisoning sibling comma rules.
                invalid = true;
            }
            Token::Delim('*') if !invalid => {
                commit_pending_combinator(
                    &mut parts,
                    &mut combinators,
                    &mut cur,
                    &mut pending_ws,
                    &mut pending_child,
                );
                cur.universal = true;
            }
            Token::Ident(name) if !invalid => {
                commit_pending_combinator(
                    &mut parts,
                    &mut combinators,
                    &mut cur,
                    &mut pending_ws,
                    &mut pending_child,
                );
                cur.tag = Some(name.to_ascii_lowercase());
            }
            Token::IDHash(id) | Token::Hash(id) if !invalid => {
                commit_pending_combinator(
                    &mut parts,
                    &mut combinators,
                    &mut cur,
                    &mut pending_ws,
                    &mut pending_child,
                );
                cur.id = Some(id.to_string());
            }
            Token::Delim('.') if !invalid => {
                commit_pending_combinator(
                    &mut parts,
                    &mut combinators,
                    &mut cur,
                    &mut pending_ws,
                    &mut pending_child,
                );
                if let Ok(Token::Ident(cls)) =
                    input.next_including_whitespace_and_comments().cloned()
                {
                    cur.classes.push(cls.to_string());
                } else {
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
        &mut invalid,
    );
    list
}

fn commit_pending_combinator(
    parts: &mut Vec<CompoundSelector>,
    combinators: &mut Vec<Combinator>,
    cur: &mut CompoundSelector,
    pending_ws: &mut bool,
    pending_child: &mut bool,
) {
    if *pending_child {
        if !cur.is_empty() {
            parts.push(std::mem::take(cur));
        }
        if !parts.is_empty() {
            combinators.push(Combinator::Child);
        }
        *pending_child = false;
        *pending_ws = false;
    } else if *pending_ws {
        if !cur.is_empty() {
            parts.push(std::mem::take(cur));
        }
        if !parts.is_empty() {
            combinators.push(Combinator::Descendant);
        }
        *pending_ws = false;
    }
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
                        "right" | "end" => Some(TextAlign::End),
                        "justify" => Some(TextAlign::Justify),
                        "left" | "start" => Some(TextAlign::Start),
                        _ => None,
                    };
                }
            }
            "text-indent" => {
                if let Some(em) = parse_length_em(input) {
                    out.text_indent = Some(em > 0.25);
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
}
