//! Beautiful Soup's tree, and its `html.parser` tree builder.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use super::entities;
use super::parser::Sink;

pub(crate) type NodeId = usize;

/// The root's id in every [`Document`].
pub(crate) const ROOT: NodeId = 0;

/// Tags Beautiful Soup closes as soon as they open.
pub(crate) const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "command", "embed", "frame", "hr", "image", "img", "input", "isindex", "keygen", "link", "menuitem", "meta", "nextid", "param", "source",
    "spacer", "track", "wbr",
];

const PRESERVE_WHITESPACE: &[&str] = &["pre", "textarea"];

/// Tags whose text Beautiful Soup stores as a special string type, which `get_text()` skips.
const STRING_CONTAINERS: &[&str] = &["rt", "rp", "style", "script", "template"];

/// One attribute value. Multi-valued attributes (`class`, `rel`, ...) are split on whitespace, and
/// a `<meta>` charset is rewritten to `utf-8` on output, as Beautiful Soup does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AttrValue {
    Text(String),
    List(Vec<String>),
    Charset(String),
    ContentCharset(String),
}

impl AttrValue {
    /// The value as Python code reading `tag.get(name)` would see it (a list joined by spaces).
    pub(crate) fn as_text(&self) -> String {
        match self {
            AttrValue::Text(s) | AttrValue::Charset(s) | AttrValue::ContentCharset(s) => s.clone(),
            AttrValue::List(v) => v.join(" "),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Element {
    pub name: String,
    pub attrs: Vec<(String, AttrValue)>,
}

impl Element {
    pub(crate) fn attr(&self, name: &str) -> Option<&AttrValue> {
        self.attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v)
    }

    /// `tag.get(name)` as a string.
    pub(crate) fn get(&self, name: &str) -> Option<String> {
        self.attr(name).map(AttrValue::as_text)
    }

    pub(crate) fn set(&mut self, name: &str, value: String) {
        match self.attrs.iter_mut().find(|(k, _)| k == name) {
            Some((_, v)) => *v = AttrValue::Text(value),
            None => self.attrs.push((name.to_string(), AttrValue::Text(value))),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum NodeData {
    Document,
    Element(Element),
    /// Plain text (Beautiful Soup's `NavigableString` and its script/style containers).
    Text(String),
    Comment(String),
    Doctype(String),
    CData(String),
    Pi(String),
    Declaration(String),
}

#[derive(Debug, Clone)]
pub(crate) struct Node {
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub data: NodeData,
    /// Where the node last sat in its parent's children: a hint that makes sibling lookups O(1)
    /// until the tree changes, then heals on the next lookup.
    index: Cell<usize>,
}

/// A parsed page. Nodes live in an arena; detached nodes stay in it but are unreachable.
#[derive(Debug, Clone)]
pub(crate) struct Document {
    nodes: Vec<Node>,
    /// Text nodes under `<rt>`, `<rp>`, `<style>`, `<script>` or `<template>`.
    contained_text: HashSet<NodeId>,
}

impl Document {
    pub(crate) fn new() -> Self {
        Document { nodes: vec![Node { parent: None, children: Vec::new(), data: NodeData::Document, index: Cell::new(0) }], contained_text: HashSet::new() }
    }

    pub(crate) fn data(&self, id: NodeId) -> &NodeData {
        &self.nodes[id].data
    }

    pub(crate) fn element(&self, id: NodeId) -> Option<&Element> {
        match &self.nodes[id].data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }

    pub(crate) fn element_mut(&mut self, id: NodeId) -> Option<&mut Element> {
        match &mut self.nodes[id].data {
            NodeData::Element(e) => Some(e),
            _ => None,
        }
    }

    /// The tag name, or `None` for anything that isn't an element. The root is `[document]`.
    pub(crate) fn name(&self, id: NodeId) -> Option<&str> {
        match &self.nodes[id].data {
            NodeData::Element(e) => Some(&e.name),
            NodeData::Document => Some("[document]"),
            _ => None,
        }
    }

    pub(crate) fn children(&self, id: NodeId) -> &[NodeId] {
        &self.nodes[id].children
    }

    pub(crate) fn parent(&self, id: NodeId) -> Option<NodeId> {
        self.nodes[id].parent
    }

    fn index_in_parent(&self, id: NodeId) -> Option<(NodeId, usize)> {
        let node = &self.nodes[id];
        let parent = node.parent?;
        let kids = &self.nodes[parent].children;
        let hint = node.index.get();
        if kids.get(hint) == Some(&id) {
            return Some((parent, hint));
        }
        let i = kids.iter().position(|&c| c == id)?;
        node.index.set(i);
        Some((parent, i))
    }

    /// Whether any element comes before `id` among its siblings.
    pub(crate) fn has_previous_element_sibling(&self, id: NodeId) -> bool {
        self.index_in_parent(id).is_some_and(|(p, i)| self.nodes[p].children[..i].iter().any(|&c| self.element(c).is_some()))
    }

    pub(crate) fn previous_sibling(&self, id: NodeId) -> Option<NodeId> {
        let (p, i) = self.index_in_parent(id)?;
        if i == 0 { None } else { Some(self.nodes[p].children[i - 1]) }
    }

    pub(crate) fn next_sibling(&self, id: NodeId) -> Option<NodeId> {
        let (p, i) = self.index_in_parent(id)?;
        self.nodes[p].children.get(i + 1).copied()
    }

    /// Element siblings before `id`, nearest first.
    pub(crate) fn previous_element_siblings(&self, id: NodeId) -> Vec<NodeId> {
        let Some((p, i)) = self.index_in_parent(id) else { return Vec::new() };
        self.nodes[p].children[..i].iter().rev().copied().filter(|&c| self.element(c).is_some()).collect()
    }

    /// Element siblings after `id`, nearest first.
    pub(crate) fn next_element_siblings(&self, id: NodeId) -> Vec<NodeId> {
        let Some((p, i)) = self.index_in_parent(id) else { return Vec::new() };
        self.nodes[p].children[i + 1..].iter().copied().filter(|&c| self.element(c).is_some()).collect()
    }

    /// Every node under `id` in document order, `id` excluded.
    pub(crate) fn descendants(&self, id: NodeId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack: Vec<NodeId> = self.nodes[id].children.iter().rev().copied().collect();
        while let Some(n) = stack.pop() {
            out.push(n);
            stack.extend(self.nodes[n].children.iter().rev().copied());
        }
        out
    }

    /// Element descendants of `id` named `name`, in document order (`find_all(name)`).
    pub(crate) fn find_all(&self, id: NodeId, names: &[&str]) -> Vec<NodeId> {
        self.descendants(id).into_iter().filter(|&n| self.element(n).is_some_and(|e| names.contains(&e.name.as_str()))).collect()
    }

    pub(crate) fn find(&self, id: NodeId, name: &str) -> Option<NodeId> {
        self.descendants(id).into_iter().find(|&n| self.element(n).is_some_and(|e| e.name == name))
    }

    pub(crate) fn ancestors(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(self.nodes[id].parent, |&p| self.nodes[p].parent)
    }

    fn push(&mut self, parent: NodeId, data: NodeData) -> NodeId {
        let id = self.nodes.len();
        let index = Cell::new(self.nodes[parent].children.len());
        self.nodes.push(Node { parent: Some(parent), children: Vec::new(), data, index });
        self.nodes[parent].children.push(id);
        id
    }

    /// Take `id` out of the tree (`extract()` / `decompose()`).
    pub(crate) fn detach(&mut self, id: NodeId) {
        if let Some((p, i)) = self.index_in_parent(id) {
            self.nodes[p].children.remove(i);
        }
        self.nodes[id].parent = None;
    }

    /// Copy `other`'s top-level nodes (and everything under them) into `parent` at `index`, as
    /// inserting a parsed `BeautifulSoup` fragment does.
    pub(crate) fn insert_document(&mut self, parent: NodeId, index: usize, other: &Document) {
        let mut ids = Vec::new();
        for &child in other.children(ROOT) {
            ids.push(self.copy_from(other, child, parent));
        }
        let kids = &mut self.nodes[parent].children;
        // copy_from appended the new nodes at the end; move them to `index`.
        let added: Vec<NodeId> = kids.split_off(kids.len() - ids.len());
        let tail = kids.split_off(index.min(kids.len()));
        kids.extend(added);
        kids.extend(tail);
    }

    fn copy_from(&mut self, other: &Document, node: NodeId, parent: NodeId) -> NodeId {
        let id = self.push(parent, other.nodes[node].data.clone());
        if other.contained_text.contains(&node) {
            self.contained_text.insert(id);
        }
        for &child in &other.nodes[node].children {
            self.copy_from(other, child, id);
        }
        id
    }

    /// Insert `other`'s contents just before `target`.
    pub(crate) fn insert_before(&mut self, target: NodeId, other: &Document) {
        if let Some((p, i)) = self.index_in_parent(target) {
            self.insert_document(p, i, other);
        }
    }

    /// Insert `other`'s contents just after `target`.
    pub(crate) fn insert_after(&mut self, target: NodeId, other: &Document) {
        if let Some((p, i)) = self.index_in_parent(target) {
            self.insert_document(p, i + 1, other);
        }
    }

    /// The text of every string under `id`, as `get_text()` collects it (ruby and script text excluded).
    pub(crate) fn strings(&self, id: NodeId) -> Vec<&str> {
        self.descendants(id)
            .into_iter()
            .filter(|n| !self.contained_text.contains(n))
            .filter_map(|n| match &self.nodes[n].data {
                NodeData::Text(s) | NodeData::CData(s) => Some(s.as_str()),
                _ => None,
            })
            .collect()
    }
}

/// Builds a [`Document`] from tokenizer events, as `bs4.BeautifulSoup` with
/// `BeautifulSoupHTMLParser` does.
pub(crate) struct Builder {
    doc: Document,
    stack: Vec<NodeId>,
    open: HashMap<String, usize>,
    preserve_whitespace: Vec<NodeId>,
    string_containers: Vec<NodeId>,
    current_data: Vec<String>,
    already_closed_empty: Vec<String>,
}

#[derive(Clone, Copy)]
enum StringKind {
    Text,
    Comment,
    Doctype,
    CData,
    Pi,
    Declaration,
}

impl Builder {
    pub(crate) fn new() -> Self {
        Builder {
            doc: Document::new(),
            stack: vec![ROOT],
            open: HashMap::new(),
            preserve_whitespace: Vec::new(),
            string_containers: Vec::new(),
            current_data: Vec::new(),
            already_closed_empty: Vec::new(),
        }
    }

    pub(crate) fn finish(mut self) -> Document {
        self.end_data(StringKind::Text);
        while self.stack.len() > 1 {
            self.pop_tag();
        }
        self.doc
    }

    fn current(&self) -> NodeId {
        *self.stack.last().expect("the root is never popped")
    }

    fn end_data(&mut self, kind: StringKind) {
        if self.current_data.is_empty() {
            return;
        }
        let mut data = self.current_data.concat();
        self.current_data.clear();
        if self.preserve_whitespace.is_empty() && data.chars().all(|c| matches!(c, ' ' | '\n' | '\t' | '\x0c' | '\r')) {
            data = if data.contains('\n') { "\n".into() } else { " ".into() };
        }
        let node = match kind {
            StringKind::Text => NodeData::Text(data),
            StringKind::Comment => NodeData::Comment(data),
            StringKind::Doctype => NodeData::Doctype(data),
            StringKind::CData => NodeData::CData(data),
            StringKind::Pi => NodeData::Pi(data),
            StringKind::Declaration => NodeData::Declaration(data),
        };
        let contained = matches!(node, NodeData::Text(_)) && !self.string_containers.is_empty();
        let parent = self.current();
        let id = self.doc.push(parent, node);
        if contained {
            self.doc.contained_text.insert(id);
        }
    }

    fn pop_tag(&mut self) {
        if self.stack.len() <= 1 {
            return;
        }
        let tag = self.stack.pop().expect("checked above");
        if let Some(name) = self.doc.element(tag).map(|e| e.name.clone())
            && let Some(n) = self.open.get_mut(&name)
        {
            *n = n.saturating_sub(1);
        }
        if self.preserve_whitespace.last() == Some(&tag) {
            self.preserve_whitespace.pop();
        }
        if self.string_containers.last() == Some(&tag) {
            self.string_containers.pop();
        }
    }

    fn pop_to_tag(&mut self, name: &str) {
        for i in (1..self.stack.len()).rev() {
            if self.open.get(name).copied().unwrap_or(0) == 0 {
                break;
            }
            let is_match = self.doc.element(self.stack[i]).is_some_and(|e| e.name == name);
            self.pop_tag();
            if is_match {
                break;
            }
        }
    }

    fn soup_start_tag(&mut self, name: &str, attrs: Vec<(String, Option<String>)>) -> NodeId {
        self.end_data(StringKind::Text);
        let mut values: Vec<(String, String)> = Vec::new();
        for (k, v) in attrs {
            let v = v.unwrap_or_default();
            match values.iter_mut().find(|(key, _)| *key == k) {
                Some((_, existing)) => *existing = v,
                None => values.push((k, v)),
            }
        }
        let mut element = Element {
            name: name.to_string(),
            attrs: values
                .into_iter()
                .map(|(k, v)| {
                    let value = attr_value(name, &k, v);
                    (k, value)
                })
                .collect(),
        };
        set_up_substitutions(&mut element);
        let parent = self.current();
        let id = self.doc.push(parent, NodeData::Element(element));
        self.stack.push(id);
        *self.open.entry(name.to_string()).or_default() += 1;
        if PRESERVE_WHITESPACE.contains(&name) {
            self.preserve_whitespace.push(id);
        }
        if STRING_CONTAINERS.contains(&name) {
            self.string_containers.push(id);
        }
        id
    }

    fn soup_end_tag(&mut self, name: &str) {
        self.end_data(StringKind::Text);
        self.pop_to_tag(name);
    }

    fn start_tag_inner(&mut self, name: &str, attrs: Vec<(String, Option<String>)>, handle_empty_element: bool) {
        self.soup_start_tag(name, attrs);
        if handle_empty_element && VOID_ELEMENTS.contains(&name) {
            self.end_tag_inner(name, false);
            self.already_closed_empty.push(name.to_string());
        }
    }

    fn end_tag_inner(&mut self, name: &str, check_already_closed: bool) {
        if check_already_closed && let Some(i) = self.already_closed_empty.iter().position(|t| t == name) {
            self.already_closed_empty.remove(i);
        } else {
            self.soup_end_tag(name);
        }
    }

    fn string(&mut self, data: &str, kind: StringKind) {
        self.end_data(StringKind::Text);
        self.current_data.push(data.to_string());
        self.end_data(kind);
    }
}

fn attr_value(tag: &str, attr: &str, value: String) -> AttrValue {
    let universal = matches!(attr, "class" | "accesskey" | "dropzone");
    let specific = match tag {
        "a" | "link" => matches!(attr, "rel" | "rev"),
        "td" | "th" => attr == "headers",
        "form" => attr == "accept-charset",
        "object" => attr == "archive",
        "area" => attr == "rel",
        "icon" => attr == "sizes",
        "iframe" => attr == "sandbox",
        "output" => attr == "for",
        _ => false,
    };
    if universal || specific { AttrValue::List(crate::py::split_ws(&value).map(str::to_string).collect()) } else { AttrValue::Text(value) }
}

fn set_up_substitutions(element: &mut Element) {
    if element.name != "meta" {
        return;
    }
    let http_equiv_is_content_type = element.attr("http-equiv").is_some_and(|v| match v {
        AttrValue::List(items) => items.iter().any(|x| x.to_lowercase() == "content-type"),
        other => other.as_text().to_lowercase() == "content-type",
    });
    for (k, v) in element.attrs.iter_mut() {
        if k == "charset" {
            *v = AttrValue::Charset(v.as_text());
            return;
        }
    }
    if http_equiv_is_content_type {
        for (k, v) in element.attrs.iter_mut() {
            if k == "content" {
                *v = AttrValue::ContentCharset(v.as_text());
            }
        }
    }
}

/// `UnicodeDammit.numeric_character_reference`.
fn numeric_reference(n: u64) -> String {
    const REPLACEMENT: &str = "\u{fffd}";
    if n == 0 || n > 0x10ffff || (0xd800..=0xdfff).contains(&n) {
        return REPLACEMENT.into();
    }
    let n = n as u32;
    if (0x80..=0x9f).contains(&n)
        && let Some((_, c)) = entities::WINDOWS_1252.iter().find(|(k, _)| *k == n)
    {
        return c.to_string();
    }
    char::from_u32(n).map_or_else(|| REPLACEMENT.into(), |c| c.to_string())
}

/// Beautiful Soup's name-to-character table: HTML5 names without their `;`, first spelling wins.
fn entity(name: &str) -> Option<&'static str> {
    let with = format!("{name};");
    // The sorted table puts "amp" before "amp;", and both decode the same, so either lookup is
    // what Beautiful Soup's first-wins build would have kept.
    entities::HTML5.binary_search_by(|(k, _)| (*k).cmp(name)).or_else(|_| entities::HTML5.binary_search_by(|(k, _)| (*k).cmp(with.as_str()))).ok().map(|i| entities::HTML5[i].1)
}

/// `html.entities.html5[name]`, `name` including any `;`.
pub(crate) fn html5_entity(name: &str) -> Option<&'static str> {
    entities::HTML5.binary_search_by(|(k, _)| (*k).cmp(name)).ok().map(|i| entities::HTML5[i].1)
}

impl Sink for Builder {
    fn start_tag(&mut self, name: &str, attrs: Vec<(String, Option<String>)>) {
        self.start_tag_inner(name, attrs, true);
    }

    fn start_end_tag(&mut self, name: &str, attrs: Vec<(String, Option<String>)>) {
        self.start_tag_inner(name, attrs, false);
        self.end_tag_inner(name, false);
    }

    fn end_tag(&mut self, name: &str) {
        self.end_tag_inner(name, true);
    }

    fn data(&mut self, data: &str) {
        self.current_data.push(data.to_string());
    }

    fn charref(&mut self, name: &str) {
        let (digits, radix) = match name.strip_prefix(['x', 'X']) {
            Some(hex) => (hex, 16),
            None => (name, 10),
        };
        let valid = |c: char| if radix == 16 { c.is_ascii_hexdigit() } else { c.is_ascii_digit() };
        // A reference that runs into other text keeps its leading number and gives the rest
        // back as text (up to the first newline, as Beautiful Soup's regex does).
        let (number, extra) = if !digits.is_empty() && digits.chars().all(valid) {
            (Some(digits), "")
        } else {
            let lead = digits.find(|c: char| !(if radix == 16 { c.is_ascii_digit() || ('a'..='f').contains(&c) } else { c.is_ascii_digit() })).unwrap_or(digits.len());
            if lead == 0 {
                (None, digits)
            } else {
                let rest = &digits[lead..];
                (Some(&digits[..lead]), rest.split('\n').next().unwrap_or(""))
            }
        };
        match number {
            Some(num) => {
                let n = u64::from_str_radix(num, radix).unwrap_or(u64::MAX);
                let c = numeric_reference(n);
                self.data(&c);
                self.data(extra);
            }
            None => {
                self.data("");
                self.data(extra);
            }
        }
    }

    fn entityref(&mut self, name: &str) {
        match entity(name) {
            Some(c) => self.data(c),
            None => self.data(&format!("&{name}")),
        }
    }

    fn comment(&mut self, data: &str) {
        self.string(data, StringKind::Comment);
    }

    fn decl(&mut self, decl: &str) {
        let rest: String = decl.chars().skip("DOCTYPE ".len()).collect();
        self.string(&rest, StringKind::Doctype);
    }

    fn unknown_decl(&mut self, data: &str) {
        if data.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("CDATA[")) {
            self.string(&data[6..], StringKind::CData);
        } else {
            self.string(data, StringKind::Declaration);
        }
    }

    fn pi(&mut self, data: &str) {
        self.string(data, StringKind::Pi);
    }
}
