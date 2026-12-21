//! A port of markdownify 1.2 over the same tree Beautiful Soup builds. With every option default it is what a
//! LangChain agent's `fetch_url` gives its model ([`markdownify_defaults`]). With `heading_style="ATX"`,
//! `bullets="-*+"`, `wrap=True` and escaping off it is the renderer's HTML-to-Markdown step, with the departures
//! native fetch's converter makes from markdownify (each marked where it is made), measured against native's output.

use crate::html::{Document, NodeData, NodeId};
use crate::py;

/// The tags above a node, plus markdownify's `_inline` and `_noformat` markers.
#[derive(Clone, Copy)]
struct Tags<'a> {
    name: &'a str,
    parent: Option<&'a Tags<'a>>,
}

impl Tags<'_> {
    fn has(&self, name: &str) -> bool {
        let mut t = Some(self);
        while let Some(tags) = t {
            if tags.name == name {
                return true;
            }
            t = tags.parent;
        }
        false
    }
}

/// `h<digits>` at the start of a tag name, as markdownify's `re_html_heading.match` reads it.
fn heading_level(name: &str) -> Option<usize> {
    let rest = name.strip_prefix('h')?;
    let digits: String = rest.chars().take_while(|&c| py::decimal(c).is_some()).collect();
    py::decimal_digits(&digits).map(|d| d.parse().unwrap_or(usize::MAX))
}

fn remove_whitespace_inside(doc: &Document, el: Option<NodeId>) -> bool {
    let Some(name) = el.and_then(|e| doc.element(e)).map(|e| e.name.as_str()) else { return false };
    heading_level(name).is_some()
        || matches!(name, "p" | "blockquote" | "article" | "div" | "section" | "ol" | "ul" | "li" | "dl" | "dt" | "dd" | "table" | "thead" | "tbody" | "tfoot" | "tr" | "td" | "th")
}

fn remove_whitespace_outside(doc: &Document, el: Option<NodeId>) -> bool {
    remove_whitespace_inside(doc, el) || el.and_then(|e| doc.element(e)).is_some_and(|e| e.name == "pre")
}

fn text_of(doc: &Document, id: NodeId) -> Option<&str> {
    match doc.data(id) {
        NodeData::Text(s) | NodeData::CData(s) | NodeData::Pi(s) | NodeData::Declaration(s) => Some(s),
        _ => None,
    }
}

fn is_block_content(doc: &Document, id: NodeId) -> bool {
    match doc.data(id) {
        NodeData::Element(_) => true,
        NodeData::Comment(_) | NodeData::Doctype(_) => false,
        _ => text_of(doc, id).is_some_and(|t| !py::strip(t).is_empty()),
    }
}

fn next_block_content_sibling(doc: &Document, mut el: NodeId) -> Option<NodeId> {
    while let Some(n) = doc.next_sibling(el) {
        if is_block_content(doc, n) {
            return Some(n);
        }
        el = n;
    }
    None
}

/// `(leading newlines, content, trailing newlines)`.
fn extract_newlines(s: &str) -> (&str, &str, &str) {
    let lead = s.len() - s.trim_start_matches('\n').len();
    if lead == s.len() {
        return (s, "", "");
    }
    let rest = &s[lead..];
    let content = rest.trim_end_matches('\n');
    (&s[..lead], content, &rest[content.len()..])
}

fn chomp(text: &str) -> (&'static str, &'static str, &str) {
    let prefix = if text.starts_with(' ') { " " } else { "" };
    let suffix = if text.ends_with(' ') { " " } else { "" };
    (prefix, suffix, py::strip(text))
}

/// Run `f` on every line (`re_line_with_content.sub` with a function).
fn map_lines(text: &str, f: impl Fn(&str) -> String) -> String {
    text.split('\n').map(f).collect::<Vec<_>>().join("\n")
}

/// Replace whitespace runs as markdownify does outside `<pre>`: a run with a line break becomes
/// one `\n`, any other run of spaces and tabs one space.
/// markdownify's `wrap=True` (with `wrap_width=None`): every run of tabs, spaces and line breaks as one space.
fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run = false;
    for c in text.chars() {
        if matches!(c, '\t' | ' ' | '\r' | '\n') {
            if !run {
                out.push(' ');
            }
            run = true;
        } else {
            out.push(c);
            run = false;
        }
    }
    out
}

fn normalize_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if matches!(c, '\t' | ' ' | '\r' | '\n') {
            let mut newline = matches!(c, '\r' | '\n');
            while let Some(&n) = chars.peek() {
                if !matches!(n, '\t' | ' ' | '\r' | '\n') {
                    break;
                }
                newline |= matches!(n, '\r' | '\n');
                chars.next();
            }
            out.push(if newline { '\n' } else { ' ' });
        } else {
            out.push(c);
        }
    }
    out
}

fn escape(text: &str) -> String {
    text.replace('*', r"\*").replace('_', r"\_")
}

struct Converter<'d> {
    doc: &'d Document,
    /// `heading_style="ATX"` and `bullets="-*+"`, else markdownify's defaults (`UNDERLINED`, `*+-`).
    atx: bool,
}

/// Convert a whole parsed document to Markdown, as `markdownify(html, heading_style="ATX", bullets="-*+")`.
pub(crate) fn markdownify(doc: &Document) -> String {
    Converter { doc, atx: true }.process_tag(crate::html::ROOT, None)
}

/// `markdownify.markdownify(html)`, every option default.
pub fn markdownify_defaults(html: &str) -> String {
    let doc = crate::html::parse(html);
    Converter { doc: &doc, atx: false }.process_tag(crate::html::ROOT, None)
}

impl Converter<'_> {
    fn name(&self, id: NodeId) -> &str {
        self.doc.name(id).unwrap_or("")
    }

    fn can_ignore(&self, el: NodeId, remove_inside: bool) -> bool {
        let doc = self.doc;
        match doc.data(el) {
            NodeData::Element(_) => false,
            NodeData::Comment(_) | NodeData::Doctype(_) | NodeData::Document => true,
            _ => {
                let text = text_of(doc, el).unwrap_or("");
                // Native fetch's converter counts a non-breaking space as text.
                let blank = if self.atx { py::strip_chars(text, " \t\r\n").is_empty() } else { py::strip(text).is_empty() };
                if !blank {
                    return false;
                }
                let prev = doc.previous_sibling(el);
                let next = doc.next_sibling(el);
                if remove_inside && (prev.is_none() || next.is_none()) {
                    return true;
                }
                remove_whitespace_outside(doc, prev) || remove_whitespace_outside(doc, next)
            }
        }
    }

    fn process_element(&self, el: NodeId, tags: &Tags) -> String {
        match self.doc.data(el) {
            NodeData::Element(_) | NodeData::Document => self.process_tag(el, Some(tags)),
            _ => self.process_text(el, tags),
        }
    }

    fn process_tag(&self, node: NodeId, tags: Option<&Tags>) -> String {
        let doc = self.doc;
        let name = self.name(node);
        let remove_inside = remove_whitespace_inside(doc, Some(node));
        let children: Vec<NodeId> = doc.children(node).iter().copied().filter(|&c| !self.can_ignore(c, remove_inside)).collect();

        let own = Tags { name, parent: tags };
        let inline;
        let mut child_tags = &own;
        if heading_level(name).is_some() || name == "td" || name == "th" {
            inline = Tags { name: "_inline", parent: Some(child_tags) };
            child_tags = &inline;
        }
        let noformat;
        if matches!(name, "pre" | "code" | "kbd" | "samp") {
            noformat = Tags { name: "_noformat", parent: Some(child_tags) };
            child_tags = &noformat;
        }

        let strings: Vec<String> = children.into_iter().map(|c| self.process_element(c, child_tags)).filter(|s| !s.is_empty()).collect();

        let in_pre = name == "pre" || doc.ancestors(node).any(|a| doc.element(a).is_some_and(|e| e.name == "pre"));
        let text = if in_pre {
            strings.concat()
        } else {
            let mut parts: Vec<String> = vec![String::new()];
            for s in &strings {
                let (lead, content, trail) = extract_newlines(s);
                let mut lead = lead.to_string();
                if !parts.last().expect("never empty").is_empty() && !lead.is_empty() {
                    let prev = parts.pop().expect("never empty");
                    lead = "\n".repeat(prev.len().max(lead.len()).min(2));
                }
                parts.push(lead);
                parts.push(content.to_string());
                parts.push(trail.to_string());
            }
            parts.concat()
        };
        self.convert(node, name, text, tags)
    }

    fn process_text(&self, el: NodeId, tags: &Tags) -> String {
        let doc = self.doc;
        let mut text = text_of(doc, el).unwrap_or("").to_string();
        if !tags.has("pre") {
            text = if self.atx { collapse_whitespace(&text) } else { normalize_whitespace(&text) };
        }
        // Native fetch's converter escapes nothing (`escape_asterisks` and `escape_underscores` off).
        if !tags.has("_noformat") && !self.atx {
            text = escape(&text);
        }
        let parent = doc.parent(el);
        let prev = doc.previous_sibling(el);
        let next = doc.next_sibling(el);
        if remove_whitespace_outside(doc, prev) || (remove_whitespace_inside(doc, parent) && prev.is_none()) {
            text = text.trim_start_matches([' ', '\t', '\r', '\n']).to_string();
        }
        if remove_whitespace_outside(doc, next) || (remove_whitespace_inside(doc, parent) && next.is_none()) {
            // Native fetch's converter keeps a non-breaking space at the end of a block's text.
            text = if self.atx { text.trim_end_matches([' ', '\t', '\r', '\n']).to_string() } else { py::rstrip(&text).to_string() };
        }
        text
    }

    fn get(&self, el: NodeId, attr: &str) -> Option<String> {
        self.doc.element(el).and_then(|e| e.get(attr))
    }

    fn colspan(&self, el: NodeId) -> usize {
        match self.get(el, "colspan").and_then(|c| py::decimal_digits(&c)) {
            Some(n) => n.parse::<usize>().unwrap_or(1000).clamp(1, 1000),
            None => 1,
        }
    }

    fn convert(&self, el: NodeId, name: &str, text: String, tags: Option<&Tags>) -> String {
        let has = |t: &str| tags.is_some_and(|tags| tags.has(t));
        let inline = has("_inline");
        let noformat = has("_noformat");
        let wrap = |mark: &str, text: &str| -> String {
            if noformat {
                return text.to_string();
            }
            let (prefix, suffix, text) = chomp(text);
            if text.is_empty() { String::new() } else { format!("{prefix}{mark}{text}{mark}{suffix}") }
        };
        match name {
            "[document]" => text.trim_matches('\n').to_string(),
            "a" => {
                if noformat {
                    return text;
                }
                let (prefix, suffix, text) = chomp(&text);
                if text.is_empty() {
                    return match self.get(el, "href").filter(|h| self.atx && !h.is_empty() && self.doc.children(el).is_empty()) {
                        Some(h) => format!("[]({h})"),
                        None => String::new(),
                    };
                }
                let href = self.get(el, "href");
                let title = self.get(el, "title").filter(|t| !t.is_empty());
                // Native fetch's converter writes no autolinks.
                if let Some(h) = &href
                    && !self.atx
                    && text.replace(r"\_", "_") == *h
                    && title.is_none()
                {
                    return format!("<{h}>");
                }
                let title_part = title.map(|t| format!(" \"{}\"", t.replace('"', r#"\""#))).unwrap_or_default();
                match href.filter(|h| !h.is_empty()) {
                    Some(h) => format!("{prefix}[{text}]({h}{title_part}){suffix}"),
                    None => text.to_string(),
                }
            }
            "b" | "strong" => wrap("**", &text),
            "em" | "i" => wrap("*", &text),
            "del" | "s" => wrap("~~", &text),
            "sub" | "sup" => wrap("", &text),
            "blockquote" => {
                let text = py::strip_chars(&text, " \t\r\n");
                if inline {
                    return format!(" {text} ");
                }
                if text.is_empty() {
                    return "\n".into();
                }
                format!("\n{}\n\n", map_lines(text, |l| if l.is_empty() { ">".into() } else { format!("> {l}") }))
            }
            "br" => {
                if inline {
                    if text.is_empty() { " ".into() } else { format!("{text} ") }
                } else {
                    format!("  \n{text}")
                }
            }
            "code" | "kbd" | "samp" => {
                if noformat {
                    return text;
                }
                let (prefix, suffix, inner) = chomp(&text);
                if inner.is_empty() {
                    return String::new();
                }
                let mut max = 0;
                let mut run = 0;
                for c in inner.chars() {
                    if c == '`' {
                        run += 1;
                        max = max.max(run);
                    } else {
                        run = 0;
                    }
                }
                let delim = "`".repeat(max + 1);
                let inner = if max > 0 { format!(" {inner} ") } else { inner.to_string() };
                format!("{prefix}{delim}{inner}{delim}{suffix}")
            }
            // Native fetch's converter sets a disclosure's summary as a bold paragraph, unless a block inside it
            // (a heading) sets it already.
            "summary" if self.atx && self.doc.find_all(el, &["h1", "h2", "h3", "h4", "h5", "h6", "p", "div", "ul", "ol", "table"]).is_empty() => {
                let text = py::strip_chars(&text, " \t\r\n");
                if text.is_empty() {
                    String::new()
                } else if inline {
                    format!(" **{text}** ")
                } else {
                    format!("\n\n**{text}**\n\n")
                }
            }
            "div" | "article" | "section" | "dl" => {
                if inline {
                    return format!(" {} ", py::strip(&text));
                }
                let text = py::strip(&text);
                if text.is_empty() { String::new() } else { format!("\n\n{text}\n\n") }
            }
            "dd" => {
                let text = py::strip(&text);
                if inline {
                    return format!(" {text} ");
                }
                if text.is_empty() {
                    return "\n".into();
                }
                let indented = map_lines(text, |l| if l.is_empty() { String::new() } else { format!("    {l}") });
                let mut chars = indented.chars();
                chars.next();
                format!(":{}\n", chars.as_str())
            }
            "dt" => {
                let text = py::strip(&text);
                let text = normalize_all_whitespace(text);
                if inline {
                    return format!(" {text} ");
                }
                if text.is_empty() { "\n".into() } else { format!("\n\n{text}\n") }
            }
            "hr" => "\n\n---\n\n".into(),
            "img" => {
                let alt = self.get(el, "alt").unwrap_or_default();
                let src = self.get(el, "src").unwrap_or_default();
                let title = self.get(el, "title").unwrap_or_default();
                let title_part = if title.is_empty() { String::new() } else { format!(" \"{}\"", title.replace('"', r#"\""#)) };
                if inline {
                    return alt;
                }
                format!("![{alt}]({src}{title_part})")
            }
            "video" => {
                if inline {
                    return text;
                }
                let mut src = self.get(el, "src").unwrap_or_default();
                if src.is_empty()
                    && let Some(source) = self.doc.find_all(el, &["source"]).into_iter().find(|&s| self.get(s, "src").is_some())
                {
                    src = self.get(source, "src").unwrap_or_default();
                }
                let poster = self.get(el, "poster").unwrap_or_default();
                match (src.is_empty(), poster.is_empty()) {
                    (false, false) => format!("[![{text}]({poster})]({src})"),
                    (false, true) => format!("[{text}]({src})"),
                    (true, false) => format!("![{text}]({poster})"),
                    (true, true) => text,
                }
            }
            "list" | "ul" | "ol" => {
                let before_paragraph = next_block_content_sibling(self.doc, el).is_some_and(|n| !matches!(self.doc.name(n), Some("ul" | "ol")));
                if has("li") {
                    return format!("\n{}", py::rstrip(&text));
                }
                format!("\n\n{text}{}", if before_paragraph { "\n" } else { "" })
            }
            "li" => self.convert_li(el, &text),
            "p" => {
                if inline {
                    return format!(" {} ", py::strip_chars(&text, " \t\r\n"));
                }
                let text = py::strip_chars(&text, " \t\r\n");
                if text.is_empty() { String::new() } else { format!("\n\n{text}\n\n") }
            }
            "pre" => {
                if text.is_empty() {
                    return String::new();
                }
                // strip_pre: drop leading blank lines (`^[ \n]*\n`), then trailing spaces and newlines.
                let lead = text.trim_start_matches([' ', '\n']);
                let dropped = &text[..text.len() - lead.len()];
                let text = match dropped.rfind('\n') {
                    Some(i) => &text[i + 1..],
                    None => &text[..],
                };
                format!("\n\n```\n{}\n```\n\n", text.trim_end_matches([' ', '\n']))
            }
            "q" => format!("\"{text}\""),
            "script" | "style" => String::new(),
            "table" => format!("\n\n{}\n\n", py::strip(&text)),
            "caption" => format!("{}\n\n", py::strip(&text)),
            "figcaption" => format!("\n\n{}\n\n", py::strip(&text)),
            "td" | "th" => format!(" {}{}", py::strip(&text).replace('\n', " "), " |".repeat(self.colspan(el))),
            "tr" => self.convert_tr(el, &text),
            _ => match heading_level(name) {
                Some(n) => {
                    if inline {
                        return text;
                    }
                    let n = n.clamp(1, 6);
                    if !self.atx && n <= 2 {
                        let text = py::rstrip(py::strip(&text));
                        let line = if n == 1 { "=" } else { "-" };
                        return if text.is_empty() { String::new() } else { format!("\n\n{text}\n{}\n\n", line.repeat(text.chars().count())) };
                    }
                    let text = normalize_all_whitespace(py::strip(&text));
                    format!("\n\n{} {text}\n\n", "#".repeat(n))
                }
                None => text,
            },
        }
    }

    fn convert_li(&self, el: NodeId, text: &str) -> String {
        let doc = self.doc;
        // Native fetch's converter keeps the blank line after an item whose content ends with a paragraph or a `div`
        // (a loose list), but not after one ending with a heading.
        let last = doc.children(el).iter().rev().copied().find(|&c| is_block_content(doc, c));
        let loose = self.atx && last.and_then(|c| doc.name(c)).is_some_and(|n| matches!(n, "p" | "div")) && text.trim_end_matches([' ', '\t']).ends_with("\n\n");
        let text = py::strip(text);
        if text.is_empty() {
            return "\n".into();
        }
        let parent = doc.parent(el);
        let bullet = if let Some(p) = parent.filter(|&p| doc.name(p) == Some("ol")) {
            let start = self.get(p, "start").and_then(|s| py::decimal_digits(&s)).unwrap_or_else(|| "1".into());
            let before = doc.previous_element_siblings(el).into_iter().filter(|&s| doc.name(s) == Some("li")).count() as u64;
            format!("{}.", py::add_decimal(&start, before))
        } else {
            // markdownify counts the `ul`s from the item up, its own list included, from -1: an item in no
            // `ul` (a `menu`'s, a stray one) takes the last bullet, as Python's modulo of -1 picks it.
            let lists = doc.ancestors(el).filter(|&a| doc.name(a) == Some("ul")).count();
            let bullets = if self.atx { ["-", "*", "+"] } else { ["*", "+", "-"] };
            bullets[(lists + 2) % 3].to_string()
        };
        let bullet = format!("{bullet} ");
        let width = bullet.chars().count();
        let indent = " ".repeat(width);
        let indented = map_lines(text, |l| if l.is_empty() { String::new() } else { format!("{indent}{l}") });
        let rest: String = indented.chars().skip(width).collect();
        format!("{bullet}{rest}\n{}", if loose { "\n" } else { "" })
    }

    fn convert_tr(&self, el: NodeId, text: &str) -> String {
        let doc = self.doc;
        let cells = doc.find_all(el, &["td", "th"]);
        let is_first_row = !doc.has_previous_element_sibling(el);
        let parent = doc.parent(el);
        let parent_name = parent.and_then(|p| doc.name(p)).unwrap_or("");
        let is_headrow = cells.iter().all(|&c| doc.name(c) == Some("th")) || (parent_name == "thead" && parent.is_some_and(|p| doc.find_all(p, &["tr"]).len() == 1));
        let grandparent_has_thead = parent.and_then(|p| doc.parent(p)).is_some_and(|g| !doc.find_all(g, &["thead"]).is_empty());
        let is_head_row_missing = (is_first_row && parent_name != "tbody") || (is_first_row && parent_name == "tbody" && !grandparent_has_thead);
        let full_colspan: usize = cells.iter().map(|&c| self.colspan(c)).sum();
        let mut overline = String::new();
        let mut underline = String::new();
        if is_headrow && is_first_row {
            underline = format!("| {} |\n", vec!["---"; full_colspan].join(" | "));
        } else if is_head_row_missing || (is_first_row && (parent_name == "table" || (parent_name == "tbody" && parent.is_some_and(|p| !doc.has_previous_element_sibling(p))))) {
            overline = format!("| {} |\n", vec![""; full_colspan].join(" | "));
            overline.push_str(&format!("| {} |\n", vec!["---"; full_colspan].join(" | ")));
        }
        format!("{overline}|{text}\n{underline}")
    }
}

/// `re_all_whitespace.sub(' ', text)`: every run of spaces, tabs and line breaks becomes a space.
fn normalize_all_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_run = false;
    for c in text.chars() {
        if matches!(c, '\t' | ' ' | '\r' | '\n') {
            if !in_run {
                out.push(' ');
            }
            in_run = true;
        } else {
            out.push(c);
            in_run = false;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::html::parse;

    fn md(html: &str) -> String {
        markdownify(&parse(html))
    }

    #[test]
    fn headings_lists_tables_links_and_code_convert_as_markdownify_does() {
        assert_eq!(md("<h2>Title</h2><p>Some <b>bold</b> and <i>it</i> text_x.</p>"), "## Title\n\nSome **bold** and *it* text_x.");
        assert_eq!(md("<ul><li>a</li><li>b<ul><li>c</li></ul></li></ul>"), "- a\n- b\n  * c");
        assert_eq!(md("<ol start=3><li>a</li><li>b</li></ol>"), "3. a\n4. b");
        assert_eq!(md("<table><tr><th>A</th><th>B</th></tr><tr><td>1</td><td>2</td></tr></table>"), "| A | B |\n| --- | --- |\n| 1 | 2 |");
        assert_eq!(md("<a href=\"https://x.org\">https://x.org</a>"), "[https://x.org](https://x.org)");
        assert_eq!(md("<pre>\n  code\n</pre>"), "```\n  code\n```");
    }

    #[test]
    fn numbers_follow_python_int() {
        // Each expected string is markdownify's output for the same HTML.
        assert_eq!(md(r#"<ol start="9223372036854775807"><li>a</li><li>b</li></ol>"#), "9223372036854775807. a\n9223372036854775808. b");
        assert_eq!(md("<ol start=\"\u{663}\"><li>a</li></ol>"), "3. a");
        assert_eq!(md("<table><tr><td colspan=\"\u{bd}\">x</td></tr></table>"), "|  |\n| --- |\n| x |");
        assert_eq!(md("<h\u{663}>T</h\u{663}>"), "### T");
    }

    #[test]
    fn default_options_convert_as_markdownify_does() {
        // markdownify 1.2.4's `markdownify(html)` for each input.
        for (html, expected) in [
            (
                "<html><head><title>T</title><script>x()</script><style>p{}</style></head><body><h1>Head  line</h1><h2>Sub</h2><h3>Third</h3><ul><li>a<ul><li>b<ul><li>c<ul><li>d</li></ul></li></ul></li></ul></li></ul><p>Text <b>bold</b> <a href='/x'>link</a> under_score</p></body></html>",
                "T\n\nHead line\n=========\n\nSub\n---\n\n### Third\n\n* a\n  + b\n    - c\n      * d\n\nText **bold** [link](/x) under\\_score",
            ),
            ("Plain text page.\n\nSecond   paragraph with *stars* and_underscores.", "Plain text page.\nSecond paragraph with \\*stars\\* and\\_underscores."),
            ("<h1></h1><h2>  </h2><ol><li>one</li><li>two</li></ol><table><tr><th>A</th></tr><tr><td>1</td></tr></table>", "1. one\n2. two\n\n| A |\n| --- |\n| 1 |"),
            ("# Markdown heading\n\n- item one\n- item two\n", "# Markdown heading\n- item one\n- item two"),
            ("<menu><li>one</li><li>two</li></menu>", "- one\n- two"),
            ("<div><li>one</li></div><ul><li>a</li></ul>", "- one\n\n* a"),
            ("<div><li>a</li><li>b</li></div>", "- a\n- b"),
            ("<ol><li>x<div><li>y</li></div></li></ol>", "1. x\n\n   - y"),
        ] {
            assert_eq!(markdownify_defaults(html), expected, "{html}");
        }
    }
}
