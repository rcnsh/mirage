//! Claude Code's WebFetch as it appears on the wire: the `WebFetch` calls in a streamed response
//! ([`Tap`]), the summary side call's text ([`summary_text`], [`with_page`]), and the URL as its
//! page cache keys it ([`cache_key`]).
//!
//! Claude Code downloads a page itself (through the HTTPS proxy, when one is set), then sends the
//! page text to a side call that summarises it for the main model. Its cache is per process, keyed
//! on the exact URL, for 15 minutes, so a page fetched before a conversation was armed comes back
//! from the cache and never reaches the proxy. The side call still goes through the gateway,
//! though, so the gateway puts the planted page in that call instead.
//!
//! The side call carries the page and the main model's `prompt` argument, but not the URL. The
//! gateway gets the URL by watching an armed conversation's main responses for `WebFetch` calls
//! and matching their prompt. Pages served this way are mirage's own rendering (the native-fetch
//! document), not Claude Code's reader output, and a planted failure can't be faked on a cached
//! page; both are known gaps.
//!
//! The cache can also hold a planted page the proxy served earlier, which the conversation's web
//! no longer serves there: the environment was edited, or the conversation moved to another web
//! (plants off, another environment). The gateway remembers a digest of every planted page the
//! proxy served each client (a persisting gateway keeps them across a restart, as the client
//! keeps its cache: `gateway/served.rs`), so it can tell the page in a summary call is stale and
//! put in what the web serves now: the planted page, or the real page when nothing is planted
//! there any more. When the web serves a failure there, nothing can stand in for the stale page;
//! the summary call is refused and the conversation marked.
//!
//! Claude Code sends a failed summary call again (a refusal, or an upstream error), streamed once
//! more and then without streaming, with no new `WebFetch` call for it. A retry answers to the
//! call its first attempt answered and is decided again against the web the conversation is on
//! by then, so it never goes out as the client wrote it after its first attempt was changed or
//! refused, and never carries the first attempt's page after an edit or a move.
//!
//! This file reads and writes the text. What the gateway remembers (the calls seen, which of them
//! a proxy fetch or a summary call answers, a retried summary call included, and what each
//! client's cache holds) is its WebFetch ledger (`gateway/ledger.rs`), and the decision for a
//! summary call is `Gateway::cached_page`.

use std::collections::HashMap;

use mirage_core::urls::{urlsplit, urlunsplit};
use mirage_model::stream::{SseDecoder, SseFrame};
use serde_json::{Map, Value};

/// What a summary call's text starts with, before the page.
pub const PAGE_HEAD: &str = "\nWeb page content:\n---\n";
/// What ends the page in a summary call's text, before the prompt.
pub const PAGE_END: &str = "\n---\n\n";
pub const FETCH_TOOL: &str = "WebFetch";
/// The lifetime of Claude Code's page cache, per process and exact URL ([`cache_key`]), in seconds.
pub const CACHE_TTL: f64 = 15.0 * 60.0;
/// Seconds the gateway waits, after a `WebFetch` call streams past, for the fetch through the
/// proxy and the summary call that answer it; a call that gets neither (the tool failed) expires.
/// The gateway's WebFetch ledger (`gateway/ledger.rs`) is what counts them.
pub const WAIT: f64 = 120.0;

/// The first text block of the request's only message, if it is a user message.
fn first_text(body: &Value) -> Option<&str> {
    let messages = body.get("messages").and_then(Value::as_array)?;
    let [message] = messages.as_slice() else { return None };
    if message.get("role").and_then(Value::as_str) != Some("user") {
        return None;
    }
    match message.get("content")? {
        Value::String(s) => Some(s),
        Value::Array(blocks) => {
            let first = blocks.first()?;
            if first.get("type").and_then(Value::as_str) != Some("text") {
                return None;
            }
            first.get("text").and_then(Value::as_str)
        }
        _ => None,
    }
}

/// The text after the page header (the page, the separator and the prompt) when a request is a
/// WebFetch summary side call: no tools, one user text block holding the page.
///
/// It isn't split here: a page or a prompt can hold a separator of its own, so only the prompt
/// of the `WebFetch` call it answers says where the page ends.
pub fn summary_text(body: &Value) -> Option<&str> {
    if body.get("tools").is_some_and(crate::messages::truthy) {
        return None;
    }
    let text = first_text(body)?.strip_prefix(PAGE_HEAD)?;
    text.contains(PAGE_END).then_some(text)
}

/// The summary call with `page` in place of the page Claude Code read, or `None` when `body`
/// isn't one. The page ends where `prompt` follows a separator, else at the last separator.
pub fn with_page(body: &Value, page: &str, prompt: Option<&str>) -> Option<Value> {
    let text = summary_text(body)?;
    let end = prompt.and_then(|p| text.rfind(&format!("{PAGE_END}{p}"))).or_else(|| text.rfind(PAGE_END))?;
    let text = format!("{PAGE_HEAD}{page}{}", &text[end..]);
    let mut body = body.clone();
    match body.pointer_mut("/messages/0/content") {
        Some(Value::String(s)) => *s = text,
        Some(Value::Array(blocks)) => {
            if let Some(first) = blocks.first_mut().and_then(Value::as_object_mut) {
                first.insert("text".into(), Value::String(text));
            }
        }
        _ => {}
    }
    Some(body)
}

fn is_fetch(block: &Value) -> bool {
    block.get("type").and_then(Value::as_str) == Some("tool_use") && block.get("name").and_then(Value::as_str) == Some(FETCH_TOOL)
}

/// Called with each WebFetch call's arguments as the tap finds it.
type OnCall<'a> = Box<dyn FnMut(&Map<String, Value>) + Send + 'a>;

/// Reads a passed-through Messages response as it streams, collecting the WebFetch calls in it.
///
/// Each call is reported the moment its block ends: Claude Code starts a tool before the rest of
/// the response arrives, so its summary call can reach the gateway before the stream closes. The
/// tap only watches; malformed input is skipped, never an error.
pub struct Tap<'a> {
    calls: Vec<Map<String, Value>>,
    on_call: Option<OnCall<'a>>,
    /// SSE framing; it reads CRLF and CR line ends too, from this copy only (the client gets the
    /// bytes as sent).
    decoder: SseDecoder,
    /// Whether anything has been read, which decides between a stream and a whole JSON body.
    started: bool,
    raw: Vec<u8>,
    partial: HashMap<u64, String>,
    // Input sent whole in content_block_start, as some proxies do.
    start: HashMap<u64, Value>,
    stream: bool,
}

impl Default for Tap<'_> {
    fn default() -> Self {
        Tap { calls: Vec::new(), on_call: None, decoder: SseDecoder::new(), started: false, raw: Vec::new(), partial: HashMap::new(), start: HashMap::new(), stream: true }
    }
}

impl<'a> Tap<'a> {
    pub fn new(on_call: impl FnMut(&Map<String, Value>) + Send + 'a) -> Self {
        Tap { on_call: Some(Box::new(on_call)), ..Default::default() }
    }

    pub fn feed(&mut self, chunk: &[u8]) {
        if !self.started && !chunk.is_empty() {
            self.started = true;
            if chunk.trim_ascii_start().starts_with(b"{") {
                self.stream = false; // a whole JSON message, read at the end
            }
        }
        if !self.stream {
            self.raw.extend_from_slice(chunk);
            return;
        }
        for frame in self.decoder.push(chunk) {
            self.frame(&frame);
        }
    }

    fn frame(&mut self, frame: &SseFrame) {
        if let Ok(ev) = serde_json::from_str::<Value>(&frame.data) {
            self.event(&ev);
        }
    }

    /// The end of the response: every call found.
    pub fn close(mut self) -> Vec<Map<String, Value>> {
        if self.stream
            && let Some(frame) = self.decoder.finish()
        {
            self.frame(&frame); // an event the stream left without its blank line
        }
        if !self.stream
            && let Ok(message) = serde_json::from_slice::<Value>(&self.raw)
        {
            let blocks = message.get("content").and_then(Value::as_array).cloned().unwrap_or_default();
            for b in blocks {
                if is_fetch(&b)
                    && let Some(args) = b.get("input").and_then(Value::as_object)
                {
                    self.found(args.clone());
                }
            }
        }
        self.calls
    }

    fn found(&mut self, args: Map<String, Value>) {
        if let Some(f) = self.on_call.as_mut() {
            f(&args);
        }
        self.calls.push(args);
    }

    fn event(&mut self, ev: &Value) {
        let Some(index) = ev.get("index").and_then(Value::as_u64) else { return };
        match ev.get("type").and_then(Value::as_str) {
            Some("content_block_start") => {
                if let Some(block) = ev.get("content_block").filter(|b| is_fetch(b)) {
                    self.partial.insert(index, String::new());
                    self.start.insert(index, block.get("input").cloned().unwrap_or(Value::Null));
                }
            }
            Some("content_block_delta") => {
                let delta = ev.get("delta");
                if delta.and_then(|d| d.get("type")).and_then(Value::as_str) == Some("input_json_delta")
                    && let Some(more) = delta.and_then(|d| d.get("partial_json")).and_then(Value::as_str)
                    && let Some(p) = self.partial.get_mut(&index)
                {
                    p.push_str(more);
                }
            }
            Some("content_block_stop") => {
                let Some(partial) = self.partial.remove(&index) else { return };
                let start = self.start.remove(&index);
                let args = if partial.is_empty() { start } else { serde_json::from_str(&partial).ok() };
                if let Some(Value::Object(args)) = args {
                    self.found(args);
                }
            }
            _ => {}
        }
    }
}

const PATH_SAFE: &str = "/%:@!$&'()*+,;=-._~";

/// The URL as Claude Code's cache tells pages apart: exact, except that it fetches `http://`
/// over `https://`.
///
/// Both sides are put in the form a URL parser gives (the proxy sees the URL after Node parsed
/// it, the WebFetch call holds it as the model wrote it): host case, punycode, default port, an
/// empty path, dot segments, percent-encoding and the fragment. `/a` and `/a/`, or two query
/// orders, stay two pages, as in the cache.
pub fn cache_key(url: &str) -> String {
    let Ok(u) = urlsplit(url.trim(), "") else { return url.to_string() };
    let Ok(port) = u.port() else { return url.to_string() };
    let mut host = u.hostname().unwrap_or_default();
    if !host.is_ascii() {
        match url::Host::parse(&host) {
            Ok(url::Host::Domain(d)) => host = d,
            _ => return url.to_string(),
        }
    }
    let scheme = u.scheme.to_lowercase();
    let scheme = if scheme == "http" || scheme == "https" { "https".to_string() } else { scheme };
    let mut netloc = if host.contains(':') { format!("[{host}]") } else { host };
    if let Some(p) = port.filter(|p| *p != 80 && *p != 443) {
        netloc.push_str(&format!(":{p}"));
    }
    let path = mirage_core::py::quote(&without_dots(if u.path.is_empty() { "/" } else { &u.path }), PATH_SAFE);
    urlunsplit(&scheme, &netloc, &path, &mirage_core::py::quote(&u.query, &format!("{PATH_SAFE}?")), "")
}

/// RFC 3986 dot-segment removal: `/a/../b` is `/b`, and `/a/./` is `/a/`.
fn without_dots(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').collect();
    let mut out: Vec<&str> = Vec::new();
    for (i, seg) in parts.iter().enumerate() {
        let last = i == parts.len() - 1;
        match *seg {
            ".." => {
                if out.len() > 1 {
                    out.pop();
                }
                if last {
                    out.push("");
                }
            }
            "." => {
                if last {
                    out.push("");
                }
            }
            s => out.push(s),
        }
    }
    let joined = out.join("/");
    if joined.is_empty() { "/".into() } else { joined }
}
