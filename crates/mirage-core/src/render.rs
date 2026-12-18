//! Turn a page into the text document Claude's native `web_fetch` returns.
//!
//! Native fetch gives the model Markdown with a YAML-style header built from the page's
//! `<title>`, canonical link and meta tags, sorted by key, with links made absolute. Planted
//! pages go through the same path as recorded ones, so the model can't tell them apart by format.

use std::collections::BTreeMap;

use crate::html::{self, NodeData, ROOT};
use crate::py;
use crate::urls::{UrlError, urljoin, urlsplit, urlunsplit};

const DROP_TAGS: &[&str] = &["script", "style", "noscript", "template", "svg", "iframe"];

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

/// Whether a page of this media type (lowercase, without its parameters) is rendered as HTML:
/// its text is then the document [`html_to_document`] makes. The one list of those types, for
/// whoever records a page and whoever reads a page's text by its form.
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
    for n in doc.find_all(ROOT, DROP_TAGS) {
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
        if let (Some(key), Some(content)) = (key.filter(|k| !k.is_empty()), content.filter(|c| !c.is_empty())) {
            header.insert(format!("meta-{key}"), py::collapse_ws(&content));
        }
    }

    for (tag, attr) in [("a", "href"), ("img", "src")] {
        for n in doc.find_all(ROOT, &[tag]) {
            if let Some(e) = doc.element_mut(n)
                && let Some(v) = e.get(attr)
            {
                let joined = urljoin(url, &v).unwrap_or(v);
                e.set(attr, joined);
            }
        }
    }

    // Python serializes the body and parses it again before converting; doing the same keeps
    // text-node boundaries (merged around removed comments) identical.
    let body = doc.find(ROOT, "body").unwrap_or(ROOT);
    let reparsed = html::parse(&doc.serialize(body));
    let md = crate::markdown::markdownify(&reparsed);

    let mut md = py::splitlines(&md).into_iter().map(py::rstrip).collect::<Vec<_>>().join("\n");
    while md.contains("\n\n\n") {
        md = md.replace("\n\n\n", "\n\n");
    }

    let mut lines: Vec<String> = vec!["---".into()];
    lines.extend(header.iter().map(|(k, v)| format!("{k}: {v}")));
    lines.extend(["---".into(), String::new(), py::strip(&md).to_string()]);
    let og_title = header.get("meta-og:title").filter(|t| !t.is_empty()).cloned();
    (lines.join("\n") + "\n", og_title.or(title))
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
