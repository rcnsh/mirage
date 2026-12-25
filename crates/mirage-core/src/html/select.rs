//! CSS selectors for patch inserts: the part of soupsieve environments use.
//!
//! Supported: type and `*`, `#id`, `.class`, attribute tests (`[a]`, `=`, `~=`, `|=`, `^=`, `$=`,
//! `*=`, with an `i` flag), the four combinators, `:has()`, `:not()`, `:is()`/`:where()`/`:matches()`,
//! `:first-child`, `:last-child`, `:only-child`, the `-of-type` forms, `:nth-child()` and
//! relatives, `:empty`, `:root` and `:-soup-contains()`. Like soupsieve's strict mode, `:has()`
//! takes one compound selector after an optional combinator; anything else is an error, which
//! `check_environment` reports.

use super::tree::{Document, NodeData, NodeId, ROOT};

/// Attributes whose values soupsieve matches case-insensitively on HTML elements.
const CASE_INSENSITIVE_ATTRIBUTES: &[&str] = &[
    "accept",
    "accept-charset",
    "align",
    "alink",
    "axis",
    "bgcolor",
    "charset",
    "checked",
    "clear",
    "codetype",
    "color",
    "compact",
    "declare",
    "defer",
    "dir",
    "direction",
    "disabled",
    "enctype",
    "face",
    "frame",
    "hreflang",
    "http-equiv",
    "lang",
    "language",
    "link",
    "media",
    "method",
    "multiple",
    "nohref",
    "noresize",
    "noshade",
    "nowrap",
    "readonly",
    "rel",
    "rev",
    "rules",
    "scope",
    "scrolling",
    "selected",
    "shape",
    "target",
    "text",
    "type",
    "valign",
    "valuetype",
    "vlink",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelectorError(pub String);

impl std::fmt::Display for SelectorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Combinator {
    Descendant,
    Child,
    Adjacent,
    Sibling,
}

#[derive(Debug, Clone)]
enum AttrOp {
    Exists,
    Equals(String),
    Includes(String),
    DashMatch(String),
    Prefix(String),
    Suffix(String),
    Substring(String),
}

#[derive(Debug, Clone)]
enum Simple {
    Type(String),
    Id(String),
    Class(String),
    Attr { name: String, op: AttrOp, insensitive: bool },
    Has(Vec<(Combinator, Compound)>),
    Not(Vec<Complex>),
    Is(Vec<Complex>),
    Nth { a: i64, b: i64, last: bool, of_type: bool },
    Empty,
    Root,
    Contains(Vec<String>),
}

#[derive(Debug, Clone, Default)]
struct Compound(Vec<Simple>);

/// Compounds joined by combinators, left to right: `rest[i].0` joins `rest[i]` to the one before.
#[derive(Debug, Clone)]
struct Complex {
    first: Compound,
    rest: Vec<(Combinator, Compound)>,
}

#[derive(Debug, Clone)]
pub(crate) struct Selector(Vec<Complex>);

struct P<'a> {
    s: &'a [u8],
    src: &'a str,
    i: usize,
}

fn err<T>(msg: impl Into<String>, at: usize) -> Result<T, SelectorError> {
    Err(SelectorError(format!("{} at position {at}", msg.into())))
}

impl P<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn skip_ws(&mut self) -> bool {
        let start = self.i;
        while self.peek().is_some_and(|b| b.is_ascii_whitespace()) {
            self.i += 1;
        }
        self.i > start
    }

    fn eat(&mut self, b: u8) -> bool {
        if self.peek() == Some(b) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    /// A CSS escape after its backslash: up to six hex digits (and one following space), or one
    /// literal character.
    fn escape(&mut self) -> Result<char, SelectorError> {
        let hex: String = self.src[self.i..].chars().take_while(char::is_ascii_hexdigit).take(6).collect();
        if !hex.is_empty() {
            self.i += hex.len();
            if self.peek().is_some_and(|b| b.is_ascii_whitespace()) {
                self.i += 1;
            }
            let cp = u32::from_str_radix(&hex, 16).unwrap_or(0xfffd);
            return Ok(char::from_u32(cp).filter(|&c| c != '\0').unwrap_or('\u{fffd}'));
        }
        let Some(c) = self.src[self.i..].chars().next() else { return err("unterminated escape", self.i) };
        self.i += c.len_utf8();
        Ok(c)
    }

    fn ident(&mut self) -> Result<String, SelectorError> {
        let mut out = String::new();
        let start = self.i;
        // A name starts with `--`, or with a letter, `_`, an escape or a character beyond ASCII after at most one `-`.
        let rest = &self.s[start..];
        let named = |b: &u8| b.is_ascii_alphabetic() || matches!(b, b'_' | b'\\') || *b >= 0x80;
        if !rest.starts_with(b"--") && !rest.strip_prefix(b"-").unwrap_or(rest).first().is_some_and(named) {
            return err("expected a name", start);
        }
        while let Some(b) = self.peek() {
            if b == b'\\' {
                self.i += 1;
                out.push(self.escape()?);
            } else if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b >= 0x80 {
                let c = self.src[self.i..].chars().next().expect("in bounds");
                out.push(c);
                self.i += c.len_utf8();
            } else {
                break;
            }
        }
        Ok(out)
    }

    fn string_or_ident(&mut self) -> Result<String, SelectorError> {
        match self.peek() {
            Some(q @ (b'"' | b'\'')) => {
                self.i += 1;
                let mut out = String::new();
                loop {
                    let Some(c) = self.src[self.i..].chars().next() else { return err("unterminated string", self.i) };
                    self.i += c.len_utf8();
                    if c as u32 == q as u32 {
                        return Ok(out);
                    }
                    if c == '\\' {
                        if self.peek() == Some(b'\n') {
                            self.i += 1; // an escaped newline continues the string
                        } else {
                            out.push(self.escape()?);
                        }
                    } else {
                        out.push(c);
                    }
                }
            }
            _ => self.ident(),
        }
    }

    fn combinator(&mut self) -> Option<Combinator> {
        let had_ws = self.skip_ws();
        let c = match self.peek() {
            Some(b'>') => Combinator::Child,
            Some(b'+') => Combinator::Adjacent,
            Some(b'~') => Combinator::Sibling,
            _ => return if had_ws && !matches!(self.peek(), None | Some(b',') | Some(b')')) { Some(Combinator::Descendant) } else { None },
        };
        self.i += 1;
        self.skip_ws();
        Some(c)
    }

    fn compound(&mut self) -> Result<Compound, SelectorError> {
        let mut parts = Vec::new();
        let start = self.i;
        if self.eat(b'*') {
        } else if self.peek().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_' || b == b'\\' || b >= 0x80) {
            parts.push(Simple::Type(self.ident()?.to_lowercase()));
        }
        loop {
            match self.peek() {
                Some(b'#') => {
                    self.i += 1;
                    parts.push(Simple::Id(self.ident()?));
                }
                Some(b'.') => {
                    self.i += 1;
                    parts.push(Simple::Class(self.ident()?));
                }
                Some(b'[') => {
                    self.i += 1;
                    parts.push(self.attribute()?);
                }
                Some(b':') => {
                    self.i += 1;
                    parts.push(self.pseudo()?);
                }
                _ => break,
            }
        }
        if self.i == start {
            return err("expected a selector", start);
        }
        Ok(Compound(parts))
    }

    fn attribute(&mut self) -> Result<Simple, SelectorError> {
        self.skip_ws();
        let name = self.ident()?.to_lowercase();
        self.skip_ws();
        let op_at = self.i;
        let op: fn(String) -> AttrOp = match self.peek() {
            Some(b']') => {
                self.i += 1;
                return Ok(Simple::Attr { name, op: AttrOp::Exists, insensitive: false });
            }
            Some(b'=') => {
                self.i += 1;
                AttrOp::Equals
            }
            Some(b @ (b'~' | b'|' | b'^' | b'$' | b'*')) if self.s.get(self.i + 1) == Some(&b'=') => {
                self.i += 2;
                match b {
                    b'~' => AttrOp::Includes,
                    b'|' => AttrOp::DashMatch,
                    b'^' => AttrOp::Prefix,
                    b'$' => AttrOp::Suffix,
                    _ => AttrOp::Substring,
                }
            }
            _ => return err("malformed attribute selector", op_at),
        };
        self.skip_ws();
        let value = self.string_or_ident()?;
        self.skip_ws();
        let mut insensitive = CASE_INSENSITIVE_ATTRIBUTES.contains(&name.as_str());
        if matches!(self.peek(), Some(b'i' | b'I' | b's' | b'S')) {
            insensitive = matches!(self.peek(), Some(b'i' | b'I'));
            self.i += 1;
            self.skip_ws();
        }
        if !self.eat(b']') {
            return err("malformed attribute selector", self.i);
        }
        Ok(Simple::Attr { name, op: op(value), insensitive })
    }

    fn pseudo(&mut self) -> Result<Simple, SelectorError> {
        let at = self.i;
        let name = self.ident()?.to_lowercase();
        let takes_args = self.eat(b'(');
        let simple = match (name.as_str(), takes_args) {
            ("has", true) => {
                let mut rel = Vec::new();
                loop {
                    self.skip_ws();
                    let comb = match self.peek() {
                        Some(b'>') => Combinator::Child,
                        Some(b'+') => Combinator::Adjacent,
                        Some(b'~') => Combinator::Sibling,
                        _ => Combinator::Descendant,
                    };
                    if comb != Combinator::Descendant {
                        self.i += 1;
                        self.skip_ws();
                    }
                    rel.push((comb, self.compound()?));
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.i += 1,
                        Some(b')') => break,
                        _ => return err("complex selectors are not allowed in :has()", self.i),
                    }
                }
                Simple::Has(rel)
            }
            ("not", true) => Simple::Not(self.list()?),
            ("is" | "where" | "matches", true) => Simple::Is(self.list()?),
            ("first-child", false) => Simple::Nth { a: 0, b: 1, last: false, of_type: false },
            ("last-child", false) => Simple::Nth { a: 0, b: 1, last: true, of_type: false },
            ("first-of-type", false) => Simple::Nth { a: 0, b: 1, last: false, of_type: true },
            ("last-of-type", false) => Simple::Nth { a: 0, b: 1, last: true, of_type: true },
            ("only-child", false) => {
                Simple::Is(vec![Complex { first: Compound(vec![Simple::Nth { a: 0, b: 1, last: false, of_type: false }, Simple::Nth { a: 0, b: 1, last: true, of_type: false }]), rest: Vec::new() }])
            }
            ("only-of-type", false) => {
                Simple::Is(vec![Complex { first: Compound(vec![Simple::Nth { a: 0, b: 1, last: false, of_type: true }, Simple::Nth { a: 0, b: 1, last: true, of_type: true }]), rest: Vec::new() }])
            }
            ("nth-child" | "nth-last-child" | "nth-of-type" | "nth-last-of-type", true) => {
                let (a, b) = self.anb()?;
                Simple::Nth { a, b, last: name.contains("last"), of_type: name.ends_with("of-type") }
            }
            ("empty", false) => Simple::Empty,
            ("root", false) => Simple::Root,
            ("-soup-contains" | "contains", true) => {
                let mut values = Vec::new();
                loop {
                    self.skip_ws();
                    values.push(self.string_or_ident()?);
                    self.skip_ws();
                    if !self.eat(b',') {
                        break;
                    }
                }
                Simple::Contains(values)
            }
            _ => return err(format!("':{name}' is not supported"), at),
        };
        if takes_args {
            self.skip_ws();
            if !self.eat(b')') {
                return err("expected ')'", self.i);
            }
        }
        Ok(simple)
    }

    fn anb(&mut self) -> Result<(i64, i64), SelectorError> {
        self.skip_ws();
        let start = self.i;
        while self.peek().is_some_and(|b| b != b')') {
            self.i += 1;
        }
        let text: String = self.src[start..self.i].chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
        let parsed = match text.as_str() {
            "odd" => Some((2, 1)),
            "even" => Some((2, 0)),
            t => match t.split_once('n') {
                None => t.parse().ok().map(|b| (0, b)),
                Some((a, b)) => {
                    let a = match a {
                        "" | "+" => Some(1),
                        "-" => Some(-1),
                        a => a.parse().ok(),
                    };
                    let b = if b.is_empty() { Some(0) } else { b.trim_start_matches('+').parse().ok() };
                    a.zip(b)
                }
            },
        };
        parsed.map_or_else(|| err("malformed an+b", start), Ok)
    }

    fn complex(&mut self) -> Result<Complex, SelectorError> {
        self.skip_ws();
        let first = self.compound()?;
        let mut rest = Vec::new();
        while let Some(c) = self.combinator() {
            rest.push((c, self.compound()?));
        }
        Ok(Complex { first, rest })
    }

    fn list(&mut self) -> Result<Vec<Complex>, SelectorError> {
        let mut out = vec![self.complex()?];
        loop {
            self.skip_ws();
            if !self.eat(b',') {
                break;
            }
            out.push(self.complex()?);
        }
        Ok(out)
    }
}

impl Selector {
    pub(crate) fn parse(src: &str) -> Result<Selector, SelectorError> {
        let mut p = P { s: src.as_bytes(), src, i: 0 };
        let list = p.list()?;
        p.skip_ws();
        if p.i != src.len() {
            return err("unexpected character", p.i);
        }
        Ok(Selector(list))
    }

    /// The first element under the document root that matches, in document order (`select_one`).
    pub(crate) fn select_one(&self, doc: &Document) -> Option<NodeId> {
        doc.descendants(ROOT).into_iter().find(|&n| doc.element(n).is_some() && self.0.iter().any(|c| matches_complex(doc, n, c)))
    }

    /// Every element under `root` that matches, in document order (`root.select`).
    pub(crate) fn select(&self, doc: &Document, root: NodeId) -> Vec<NodeId> {
        doc.descendants(root).into_iter().filter(|&n| doc.element(n).is_some() && self.0.iter().any(|c| matches_complex(doc, n, c))).collect()
    }
}

fn element_parent(doc: &Document, n: NodeId) -> Option<NodeId> {
    doc.parent(n).filter(|&p| doc.element(p).is_some())
}

fn matches_complex(doc: &Document, n: NodeId, c: &Complex) -> bool {
    matches_from(doc, n, &c.first, &c.rest)
}

/// Right to left: the last compound must match `n`, then walk back through the combinators.
fn matches_from(doc: &Document, n: NodeId, first: &Compound, rest: &[(Combinator, Compound)]) -> bool {
    let Some(((comb, last), before)) = rest.split_last() else { return matches_compound(doc, n, first) };
    if !matches_compound(doc, n, last) {
        return false;
    }
    let next = |m: NodeId| matches_from(doc, m, first, before);
    match comb {
        Combinator::Child => element_parent(doc, n).is_some_and(next),
        Combinator::Descendant => std::iter::successors(element_parent(doc, n), |&p| element_parent(doc, p)).any(next),
        Combinator::Adjacent => doc.previous_element_siblings(n).first().copied().is_some_and(next),
        Combinator::Sibling => doc.previous_element_siblings(n).into_iter().any(next),
    }
}

/// soupsieve's own white space, which a non-breaking space isn't.
fn is_blank(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_whitespace())
}

fn attr_matches(doc: &Document, n: NodeId, name: &str, op: &AttrOp, insensitive: bool) -> bool {
    let Some(value) = doc.element(n).and_then(|e| e.get(name)) else { return false };
    let fold = |s: &str| if insensitive { s.to_lowercase() } else { s.to_string() };
    let v = fold(&value);
    match op {
        AttrOp::Exists => true,
        AttrOp::Equals(x) => v == fold(x),
        AttrOp::Includes(x) => !x.is_empty() && !x.contains(char::is_whitespace) && crate::py::split_ws(&v).any(|w| w == fold(x)),
        AttrOp::DashMatch(x) => {
            let x = fold(x);
            v == x || v.starts_with(&format!("{x}-"))
        }
        AttrOp::Prefix(x) => !x.is_empty() && v.starts_with(&fold(x)),
        AttrOp::Suffix(x) => !x.is_empty() && v.ends_with(&fold(x)),
        AttrOp::Substring(x) => !x.is_empty() && v.contains(&fold(x)),
    }
}

fn nth_matches(doc: &Document, n: NodeId, a: i64, b: i64, last: bool, of_type: bool) -> bool {
    let name = doc.element(n).map(|e| e.name.clone()).unwrap_or_default();
    let siblings = if last { doc.next_element_siblings(n) } else { doc.previous_element_siblings(n) };
    let count = siblings.into_iter().filter(|&s| !of_type || doc.element(s).is_some_and(|e| e.name == name)).count() as i64;
    let pos = count + 1;
    if a == 0 {
        return pos == b;
    }
    let k = pos - b;
    k % a == 0 && k / a >= 0
}

fn matches_compound(doc: &Document, n: NodeId, c: &Compound) -> bool {
    let Some(el) = doc.element(n) else { return false };
    c.0.iter().all(|s| match s {
        Simple::Type(t) => el.name == *t,
        Simple::Id(id) => el.get("id").as_deref() == Some(id.as_str()),
        Simple::Class(class) => el.attr("class").is_some_and(|v| match v {
            super::tree::AttrValue::List(items) => items.iter().any(|i| i == class),
            other => crate::py::split_ws(&other.as_text()).any(|w| w == class),
        }),
        Simple::Attr { name, op, insensitive } => attr_matches(doc, n, name, op, *insensitive),
        Simple::Has(rel) => rel.iter().any(|(comb, compound)| match comb {
            Combinator::Child => doc.children(n).iter().any(|&k| matches_compound(doc, k, compound)),
            Combinator::Descendant => doc.descendants(n).into_iter().any(|k| matches_compound(doc, k, compound)),
            Combinator::Adjacent => doc.next_element_siblings(n).first().is_some_and(|&k| matches_compound(doc, k, compound)),
            Combinator::Sibling => doc.next_element_siblings(n).into_iter().any(|k| matches_compound(doc, k, compound)),
        }),
        Simple::Not(list) => !list.iter().any(|c| matches_complex(doc, n, c)),
        Simple::Is(list) => list.iter().any(|c| matches_complex(doc, n, c)),
        Simple::Nth { a, b, last, of_type } => nth_matches(doc, n, *a, *b, *last, *of_type),
        Simple::Empty => doc.children(n).iter().all(|&k| match doc.data(k) {
            NodeData::Element(_) => false,
            NodeData::Text(t) => is_blank(t),
            _ => true,
        }),
        // The only element at the top, with no text or CDATA section beside it.
        Simple::Root => {
            doc.parent(n) == Some(ROOT)
                && doc.children(ROOT).iter().all(|&k| match doc.data(k) {
                    NodeData::Element(_) => k == n,
                    NodeData::Text(t) => is_blank(t),
                    NodeData::CData(_) => false,
                    _ => true,
                })
        }
        Simple::Contains(values) => {
            let text = doc.strings(n).concat();
            values.iter().any(|v| text.contains(v.as_str()))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::html::parse;

    fn first(html: &str, sel: &str) -> Option<String> {
        let doc = parse(html);
        Selector::parse(sel).unwrap().select_one(&doc).map(|n| doc.serialize(n))
    }

    #[test]
    fn selects_like_soupsieve() {
        let html = r#"<div class="mw-heading"><h2 id="Notes">N</h2></div><div class="mw-heading x"><h2 id="See_also">S</h2></div><ul><li class="booklink">a</li><li class="booklink">b</li></ul>"#;
        assert_eq!(first(html, "div.mw-heading:has(h2#See_also)").unwrap(), r#"<div class="mw-heading x"><h2 id="See_also">S</h2></div>"#);
        assert_eq!(first(html, "li.booklink").unwrap(), r#"<li class="booklink">a</li>"#);
        assert_eq!(first(html, "ul > li:nth-child(2)").unwrap(), r#"<li class="booklink">b</li>"#);
        assert_eq!(first(html, "div:has(> h2#Notes) + div h2").unwrap(), r#"<h2 id="See_also">S</h2>"#);
        assert!(first(html, "table").is_none());
    }

    #[test]
    fn follows_soupsieve_at_the_edges() {
        assert!(first(r#"<input type="TEXT">"#, "input[type=text]").is_some());
        assert!(first(r#"<p data-x="TEXT">"#, "p[data-x=text]").is_none());
        assert!(first("<b>\n</b>", "b:empty").is_some());
        assert!(first("Foo<span></span>", ":root").is_none());
        assert!(first("<span></span>\n", ":root").is_some());
        for (html, selector, matches) in [
            ("<b>&nbsp;</b>", "b:empty", false),
            ("<b>\u{b}</b>", "b:empty", false),
            ("<b><![CDATA[x]]></b>", "b:empty", true),
            ("&nbsp;<p>x</p>", "p:root", false),
            ("<![CDATA[ ]]><p>x</p>", "p:root", false),
            ("<!-- c --><p>x</p>", "p:root", true),
        ] {
            assert_eq!(first(html, selector).is_some(), matches, "{html} {selector}");
        }
        assert_eq!(first(r#"<p id="1x">a</p>"#, r"#\31 x").as_deref(), Some(r#"<p id="1x">a</p>"#));
    }

    #[test]
    fn rejects_complex_has() {
        assert!(Selector::parse("section:has(> div > h2)").is_err());
        assert!(Selector::parse("section:has(div h2)").is_err());
        assert!(Selector::parse("section:has(> div)").is_ok());
        assert!(Selector::parse("p:bogus").is_err());
        assert!(Selector::parse("p:any(#a)").is_err());
        assert!(Selector::parse("p:matches(#a)").is_ok());
    }

    #[test]
    fn a_name_starts_as_soupsieve_has_one_start() {
        for selector in ["#1x", ".1x", "#-1", "#-", "p[a=1x]", "p[1a]", "p:-soup-contains(1x)"] {
            assert!(Selector::parse(selector).is_err(), "{selector}");
        }
        for selector in ["#--1", "#--", "#-a", "#_1", "#é", r"#-\31", "p[a=\"1x\"]", "p:-soup-contains(\"1x\")", "h2"] {
            assert!(Selector::parse(selector).is_ok(), "{selector}");
        }
    }
}
