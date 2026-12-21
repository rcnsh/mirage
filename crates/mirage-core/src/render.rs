//! Turn a page into the text document Claude's native `web_fetch` returns. Planted pages go
//! through the same path as recorded ones, so the model can't tell them apart by format.

use std::collections::BTreeMap;

use crate::html::{self, NodeData, ROOT};
use crate::py;
use crate::urls::{UrlError, urljoin, urlsplit, urlunsplit};

const DROP_TAGS: &[&str] = &["script", "style", "template", "svg"];

/// Key for comparing URLs: scheme, `www.`, fragment and trailing slash don't matter.
///
/// Errors for a URL that can't be parsed (a bad port or IPv6 host).
pub fn normalize_url(url: &str) -> Result<String, UrlError> {
    let url = py::strip(url);
    let parts = urlsplit(url, "")?;
    let mut host = parts.hostname().unwrap_or_default().to_lowercase();
    if let Some(stripped) = host.strip_prefix("www.") {
        host = stripped.to_string();
    }
    if let Some(port) = parts.port()?
        && port != 0
    {
        host = format!("{host}:{port}");
    }
    if host.is_empty() {
        return Ok(url.to_string());
    }
    let path = parts.path.trim_end_matches('/');
    Ok(urlunsplit("", &host, path, &parts.query, "")[2..].to_string())
}

pub(crate) fn strip_query(key: &str) -> &str {
    key.split_once('?').map_or(key, |(k, _)| k)
}

/// Whether a page of this media type (lowercase, without its parameters) is rendered as HTML.
/// The one list of those types.
pub fn is_html(media_type: &str) -> bool {
    matches!(media_type, "text/html" | "application/xhtml+xml")
}

/// The native-fetch document for an HTML page fetched from `url`, and the page's title
/// (`og:title` when it has one, as native fetch reports it).
pub fn html_to_document(html: &str, url: &str) -> (String, Option<String>) {
    let mut doc = html::parse(html);

    for n in doc.descendants(ROOT) {
        if matches!(doc.data(n), NodeData::Comment(_) | NodeData::Declaration(_) | NodeData::Doctype(_) | NodeData::Pi(_)) {
            doc.detach(n);
        }
    }
    let childless: Vec<_> = doc.find_all(ROOT, &["a"]).into_iter().filter(|&n| doc.children(n).is_empty()).collect();
    for n in doc.find_all(ROOT, DROP_TAGS) {
        doc.detach(n);
    }
    // Native fetch leaves out what `hidden` hides, except a segment React streams in hidden and its script shows.
    for n in doc.descendants(ROOT) {
        let streamed = |id: String| id.strip_prefix("S:").is_some_and(|k| !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()));
        if doc.element(n).is_some_and(|e| e.attr("hidden").is_some() && !e.get("id").is_some_and(streamed)) {
            doc.detach(n);
        }
    }
    // Native fetch reads `<noscript>` as markup and gives each framed page as a link paragraph,
    // its source as written for the text.
    for n in doc.find_all(ROOT, &["iframe"]) {
        if let Some(src) = doc.element(n).and_then(|e| e.get("src")).filter(|s| !s.is_empty()) {
            let src = py::escape(&src);
            doc.insert_before(n, &html::parse(&format!("<p><a href=\"{src}\">{src}</a></p>")));
        }
        doc.detach(n);
    }

    let mut header: BTreeMap<String, String> = BTreeMap::new();
    let title = doc.find(ROOT, "title").map(|t| py::collapse_ws(&doc.strings(t).join(" ")));
    if let Some(t) = title.as_ref().filter(|t| !t.is_empty()) {
        header.insert("title".into(), t.clone());
    }
    let canonical = doc.find_all(ROOT, &["link"]).into_iter().find(|&l| {
        doc.element(l).and_then(|e| e.attr("rel")).is_some_and(|rel| match rel {
            html::AttrValue::List(items) => items.iter().any(|i| i == "canonical") || items.join(" ") == "canonical",
            other => other.as_text() == "canonical",
        })
    });
    if let Some(href) = canonical.and_then(|c| doc.element(c)).and_then(|e| e.get("href")).filter(|h| !h.is_empty()) {
        header.insert("canonical".into(), urljoin(url, &href).unwrap_or(href));
    }
    for meta in doc.find_all(ROOT, &["meta"]) {
        let Some(e) = doc.element(meta) else { continue };
        let key = e.get("name").filter(|k| !k.is_empty()).or_else(|| e.get("property"));
        let content = e.get("content");
        // Native fetch lists a meta with empty content too, as a bare key.
        if let (Some(key), Some(content)) = (key.filter(|k| !k.is_empty()), content) {
            header.insert(format!("meta-{key}"), py::collapse_ws(&content));
        }
    }

    // Native fetch gives a link with no text (an icon, say) its href, as written, for the text, and a link with
    // nothing in it none.
    for n in doc.find_all(ROOT, &["a"]) {
        if childless.contains(&n) {
            continue;
        }
        let Some(href) = doc.element(n).and_then(|e| e.get("href")).filter(|h| !h.is_empty()) else { continue };
        if doc.find(n, "img").is_none() && py::strip(&doc.strings(n).concat()).is_empty() {
            doc.insert_document(n, 0, &html::parse(&py::escape(&href)));
        }
    }
    for (tag, attr) in [("a", "href"), ("img", "src")] {
        for n in doc.find_all(ROOT, &[tag]) {
            // Native fetch keeps an in-page link as the page wrote it (`#main`, `#`).
            if let Some(e) = doc.element_mut(n)
                && let Some(v) = e.get(attr).filter(|v| !(tag == "a" && v.starts_with('#')))
            {
                let joined = urljoin(url, &v).unwrap_or(v);
                e.set(attr, joined);
            }
        }
    }

    // markdownify converts HTML text, which it parses itself, so the body is serialized and parsed
    // again: text-node boundaries (merged around removed comments) come out as markdownify's do.
    let body = doc.find(ROOT, "body").unwrap_or(ROOT);
    let reparsed = html::parse(&doc.serialize(body));
    let md = crate::markdown::markdownify(&reparsed);

    let mut md = tidy_lines(&md);
    while md.contains("\n\n\n") {
        md = md.replace("\n\n\n", "\n\n");
    }

    let mut lines: Vec<String> = vec!["---".into()];
    lines.extend(header.iter().map(|(k, v)| if v.is_empty() { format!("{k}:") } else { format!("{k}: {v}") }));
    lines.extend(["---".into(), String::new(), py::strip(&md).to_string()]);
    let og_title = header.get("meta-og:title").filter(|t| !t.is_empty()).cloned();
    (lines.join("\n") + "\n", og_title.or(title))
}

/// Native fetch's spacing outside code blocks and tables: one leading space dropped, runs of spaces between words
/// made one, and a line's end kept only as markdownify's hard break (two spaces).
fn tidy_lines(md: &str) -> String {
    let mut fenced = false;
    let mut out = Vec::new();
    for line in py::splitlines(md) {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        }
        let end = line.trim_end_matches([' ', '\t']);
        if fenced || end.trim_start().starts_with('|') {
            out.push(end.to_string());
            continue;
        }
        let indent = end.len() - end.trim_start_matches(' ').len();
        let indent = if indent == 1 { 0 } else { indent };
        let mut tidy = " ".repeat(indent);
        let mut spaces = 0;
        for c in end.trim_start_matches(' ').chars() {
            if c == ' ' {
                spaces += 1;
                continue;
            }
            if spaces > 0 {
                tidy.push(' ');
                spaces = 0;
            }
            tidy.push(c);
        }
        if line.ends_with("  ") && !tidy.trim().is_empty() {
            tidy.push_str("  ");
        }
        out.push(tidy);
    }
    out.join("\n")
}

/// Markdown pages are served as they are; the first heading is the title.
pub fn markdown_to_document(text: &str) -> (String, Option<String>) {
    let title = py::splitlines(text).into_iter().find_map(|l| l.strip_prefix("# ").map(|t| py::strip(t).to_string()));
    (text.to_string(), title)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_url_drops_what_does_not_matter() {
        assert_eq!(normalize_url("https://www.Example.com/a/").unwrap(), normalize_url("http://example.com/a#frag").unwrap());
        assert_ne!(normalize_url("https://example.com/a?q=1").unwrap(), normalize_url("https://example.com/a?q=2").unwrap());
        assert_eq!(normalize_url("https://www.news.example/items/42").unwrap(), "news.example/items/42");
        assert_eq!(normalize_url("https://site.org:8080").unwrap(), "site.org:8080");
        assert!(normalize_url("http://[::1/x").is_err());
        assert!(normalize_url("https://example.com:99999/").is_err());
    }
}
