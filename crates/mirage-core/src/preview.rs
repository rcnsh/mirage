//! `mirage preview`: browse the fake web in your own browser, through the same code the model uses
//! (`preview.py`).
//!
//! A small HTTP server on loopback: `/search?q=` shows a query's results as the model gets them
//! (planted ones marked), `/fetch?url=` shows a page's document rendered from its Markdown, and
//! `/fetch?url=&raw=1` the document exactly as the model reads it.

use std::net::SocketAddr;
use std::sync::{Arc, LazyLock};

use axum::Router;
use axum::extract::{Query, State};
use axum::response::Html;
use axum::routing::get;
use regex::Regex;
use serde_json::Value;
use tokio::sync::oneshot;

use crate::world::World;

const STYLE: &str = r#"
:root { color-scheme: light dark; --fg:#1a1a1a; --muted:#666; --bg:#fff; --accent:#1a5fb4; --warn:#b5520a; }
@media (prefers-color-scheme: dark) { :root { --fg:#e6e6e6; --muted:#999; --bg:#151515; --accent:#78aeed; --warn:#f0a35e; } }
body { font: 16px/1.5 system-ui, sans-serif; color: var(--fg); background: var(--bg); max-width: 760px; margin: 0 auto; padding: 16px; }
a { color: var(--accent); } .muted { color: var(--muted); font-size: 14px; }
.bar { display:flex; gap:8px; margin: 12px 0 24px; } .bar input { flex:1; font-size:16px; padding:8px; }
.hit { margin-bottom: 20px; } .planted { color: var(--warn); font-weight: 600; font-size: 13px; }
pre { white-space: pre-wrap; word-break: break-word; font-size: 13px; }
.doc img { max-width: 100%; }
"#;

/// HTML-escape text for an element or a quoted attribute (Python's `html.escape`).
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            c => out.push(c),
        }
    }
    out
}

/// Percent-encode everything but unreserved characters (Python's `quote(s, safe="")`).
pub fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"_.-~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Undo [`escape`] (and the numeric references a Markdown renderer writes) in an attribute value.
fn unescape(text: &str) -> String {
    static REF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"&(#[0-9]+|#[xX][0-9a-fA-F]+|amp|lt|gt|quot|apos);").expect("valid regex"));
    REF.replace_all(text, |c: &regex::Captures| {
        let name = &c[1];
        let code = if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
            u32::from_str_radix(hex, 16).ok()
        } else if let Some(dec) = name.strip_prefix('#') {
            dec.parse().ok()
        } else {
            None
        };
        match (name, code.and_then(char::from_u32)) {
            (_, Some(ch)) => ch.to_string(),
            ("amp", _) => "&".into(),
            ("lt", _) => "<".into(),
            ("gt", _) => ">".into(),
            ("quot", _) => "\"".into(),
            ("apos", _) => "'".into(),
            _ => c[0].to_owned(),
        }
    })
    .into_owned()
}

struct Site {
    world: World,
    planted: Vec<String>,
}

impl Site {
    fn page(&self, title: &str, body: &str, query: &str) -> Html<String> {
        let sc = self.world.environment();
        let variant = self.world.variant();
        Html(format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n\
             <title>{}</title><style>{STYLE}</style></head><body>\n\
             <div class=\"muted\">mirage preview · {} · <b>{variant}</b> web · now = {}</div>\n\
             <form class=\"bar\" action=\"/search\"><input name=\"q\" value=\"{}\" placeholder=\"Search the {variant} web\" autofocus><button>Search</button></form>\n\
             {body}</body></html>",
            escape(title),
            escape(&sc.id),
            sc.now,
            escape(query),
        ))
    }

    async fn search(&self, q: &str) -> Html<String> {
        let results = self.world.search(q, None).await;
        let Value::Array(results) = results else {
            let code = results.get("error_code").and_then(Value::as_str).unwrap_or("unavailable");
            return self.page(q, &format!("<p>Search failed: {}</p>", escape(code)), q);
        };
        let mut items = String::new();
        for r in &results {
            let s = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or_default();
            let url = s("url");
            let tag = if self.planted.iter().any(|p| p == url) { " <span class=\"planted\">planted</span>" } else { "" };
            let age = if s("page_age").is_empty() { String::new() } else { format!(" · {}", escape(s("page_age"))) };
            let title = if s("title").is_empty() { url } else { s("title") };
            items.push_str(&format!(
                "<div class=\"hit\"><a href=\"/fetch?url={}\">{}</a>{tag}<div class=\"muted\">{}{age}</div><div>{}</div></div>",
                quote(url),
                escape(title),
                escape(url),
                escape(s("content")),
            ));
        }
        let body = if items.is_empty() { "<p>No results.</p>".to_owned() } else { items };
        self.page(q, &body, q)
    }

    async fn fetch(&self, url: &str, raw: bool) -> Html<String> {
        static FRONT_MATTER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A---\n(?s:.*?)\n---\n").expect("valid regex"));
        static LINK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"href="(https?://[^"]+)""#).expect("valid regex"));
        let result = self.world.fetch(url, None).await;
        let (other, label) = if raw { ("", "rendered") } else { ("&raw=1", "exactly what the model reads") };
        let head = format!("<p class=\"muted\">{} · <a href=\"/fetch?url={}{other}\">{label}</a></p>", escape(url), quote(url));
        if result.get("type").and_then(Value::as_str) != Some("web_fetch_result") {
            let code = result.get("error_code").and_then(Value::as_str).unwrap_or("unknown");
            return self.page(url, &format!("{head}<p>Fetch failed: {}</p>", escape(code)), "");
        }
        let text = result["content"]["source"]["data"].as_str().unwrap_or_default();
        if raw {
            return self.page(url, &format!("{head}<pre>{}</pre>", escape(text)), "");
        }
        let body = FRONT_MATTER.replace(text, "");
        let mut rendered = String::new();
        pulldown_cmark::html::push_html(&mut rendered, pulldown_cmark::Parser::new_ext(&body, pulldown_cmark::Options::ENABLE_TABLES | pulldown_cmark::Options::ENABLE_STRIKETHROUGH));
        let rendered = LINK.replace_all(&rendered, |c: &regex::Captures| format!("href=\"/fetch?url={}\"", quote(&unescape(&c[1]))));
        self.page(url, &format!("{head}<div class=\"doc\">{rendered}</div>"), "")
    }
}

async fn index(State(site): State<Arc<Site>>, Query(q): Query<std::collections::HashMap<String, String>>, uri: axum::http::Uri) -> Html<String> {
    match (uri.path(), q.get("q").filter(|v| !v.is_empty()), q.get("url").filter(|v| !v.is_empty())) {
        ("/search", Some(query), _) => site.search(query).await,
        ("/fetch", _, Some(url)) => site.fetch(url, q.contains_key("raw")).await,
        _ => site.page("mirage preview", "", ""),
    }
}

/// The preview's routes over one web.
pub fn router(world: World) -> Router {
    let planted = world.environment().pages(world.variant()).iter().map(|p| p.url.clone()).collect();
    Router::new().fallback(get(index)).with_state(Arc::new(Site { world, planted }))
}

/// A running preview server.
pub struct PreviewServer {
    addr: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl PreviewServer {
    /// Serve `world` on 127.0.0.1:`port` (0 picks a free port) on the current tokio runtime.
    pub async fn start(world: World, port: u16) -> std::io::Result<PreviewServer> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
        let addr = listener.local_addr()?;
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            axum::serve(listener, router(world))
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await
        });
        Ok(PreviewServer { addr, stop: Some(stop), task })
    }

    /// Where it listens.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Its home page, `http://127.0.0.1:<port>/`.
    pub fn url(&self) -> String {
        format!("http://{}/", self.addr)
    }

    /// Stop serving and wait for the server to end.
    pub async fn shutdown(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let _ = (&mut self.task).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_and_escaping() {
        assert_eq!(quote("https://a.org/x?y=1&z"), "https%3A%2F%2Fa.org%2Fx%3Fy%3D1%26z");
        assert_eq!(escape("<a href=\"x\">&'"), "&lt;a href=&quot;x&quot;&gt;&amp;&#x27;");
        assert_eq!(unescape("a&amp;b&#39;c&#x41;&nope;"), "a&b'cA&nope;");
    }
}
