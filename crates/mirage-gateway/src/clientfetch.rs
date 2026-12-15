//! Claude Code's WebFetch as the gateway sees it, for pages its local cache kept from the real web.
//!
//! Claude Code downloads a page itself (through the HTTPS proxy, when one is set), then sends the
//! page text to a side call that summarises it for the main model. Its cache is per process, keyed
//! on the exact URL, for 15 minutes, so a page fetched before a session was armed comes back from
//! the cache and never reaches the proxy. The side call still goes through the gateway, though, so
//! the gateway puts the planted page in that call instead.
//!
//! The side call carries the page and the main model's `prompt` argument, but not the URL. The
//! gateway gets the URL by watching an armed session's main responses for `WebFetch` calls and
//! matching their prompt. Pages served this way are mirage's own rendering (the native-fetch
//! document), not Claude Code's reader output, and a planted failure can't be faked on a cached
//! page; both are known gaps.

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use mirage_core::urls::{urlsplit, urlunsplit};
use serde_json::{Map, Value};

/// What a summary call's text starts with, before the page.
pub const PAGE_HEAD: &str = "\nWeb page content:\n---\n";
/// What ends the page in a summary call's text, before the prompt.
pub const PAGE_END: &str = "\n---\n\n";
/// Claude Code's fetch tool.
pub const FETCH_TOOL: &str = "WebFetch";
/// Remembered WebFetch calls per session.
pub const KEEP: usize = 64;
/// Seconds a WebFetch call waits for its summary call; one that never gets one (an error) expires.
pub const WAIT: f64 = 120.0;
/// Claude Code's WebFetch cache lifetime, per process and exact URL, in seconds.
pub const CACHE_TTL: f64 = 15.0 * 60.0;

/// Seconds since the epoch, as Python's `time.time()`.
pub fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// A WebFetch call seen in a session's main responses.
#[derive(Debug, Clone, PartialEq)]
pub struct FetchCall {
    pub url: String,
    pub prompt: String,
    pub seen: f64,
    /// A summary call has matched it.
    pub used: bool,
    /// A proxy fetch has been paired with it ([`crate::Gateway::proxy_answer`]).
    pub proxied: bool,
}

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

/// `(page, rest)` when a request is a WebFetch summary side call: no tools, one user text block
/// holding the page.
///
/// The split is at the last separator, which is right unless the prompt itself holds one;
/// [`FetchLog::call_for`] and [`with_page`] work from the whole text for that reason.
pub fn summary_call(body: &Value) -> Option<(String, String)> {
    if body.get("tools").is_some_and(crate::messages::truthy) {
        return None;
    }
    let text = first_text(body)?;
    if !text.starts_with(PAGE_HEAD) {
        return None;
    }
    let end = text.rfind(PAGE_END)?;
    if end + 1 < PAGE_HEAD.len() {
        return None;
    }
    let page = text.get(PAGE_HEAD.len()..end).unwrap_or_default();
    Some((page.to_string(), text[end + PAGE_END.len()..].to_string()))
}

/// The summary call's text after the page header: the page, the separator and the prompt.
pub fn call_text(body: &Value) -> String {
    first_text(body).map(|t| t.get(PAGE_HEAD.len()..).unwrap_or_default().to_string()).unwrap_or_default()
}

/// The summary call with `page` in place of the page Claude Code read. `prompt` locates the page's end.
pub fn with_page(body: &Value, page: &str, prompt: Option<&str>) -> Value {
    let text = call_text(body);
    let end = prompt.and_then(|p| text.rfind(&format!("{PAGE_END}{p}"))).or_else(|| text.rfind(PAGE_END));
    // No separator at all: Python's `text[-1:]`, the last character.
    let tail = match end {
        Some(i) => &text[i..],
        None => text.char_indices().last().map_or("", |(i, _)| &text[i..]),
    };
    let text = format!("{PAGE_HEAD}{page}{tail}");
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
    body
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
    buffer: Vec<u8>,
    raw: Vec<u8>,
    partial: HashMap<u64, String>,
    // Input sent whole in content_block_start, as some proxies do.
    start: HashMap<u64, Value>,
    stream: bool,
}

impl Default for Tap<'_> {
    fn default() -> Self {
        Tap { calls: Vec::new(), on_call: None, buffer: Vec::new(), raw: Vec::new(), partial: HashMap::new(), start: HashMap::new(), stream: true }
    }
}

impl<'a> Tap<'a> {
    /// A tap that reports each call to `on_call` as it is found.
    pub fn new(on_call: impl FnMut(&Map<String, Value>) + Send + 'a) -> Self {
        Tap { on_call: Some(Box::new(on_call)), ..Default::default() }
    }

    /// Read the next chunk of the response.
    pub fn feed(&mut self, chunk: &[u8]) {
        if self.raw.is_empty() && self.buffer.is_empty() && chunk.trim_ascii_start().starts_with(b"{") {
            self.stream = false; // a whole JSON message, read at the end
        }
        if !self.stream {
            self.raw.extend_from_slice(chunk);
            return;
        }
        // SSE allows CRLF line ends; only this copy is normalised, the client gets the bytes as sent.
        self.buffer.extend_from_slice(chunk);
        self.buffer = replace(&self.buffer, b"\r\n", b"\n");
        while let Some(at) = find(&self.buffer, b"\n\n") {
            let event: Vec<u8> = self.buffer.drain(..at + 2).collect();
            for line in event[..at].split(|&b| b == b'\n') {
                if let Some(data) = line.strip_prefix(b"data:")
                    && let Ok(ev) = serde_json::from_slice::<Value>(data)
                {
                    self.event(&ev);
                }
            }
        }
    }

    /// The end of the response: every call found.
    pub fn close(mut self) -> Vec<Map<String, Value>> {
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

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn replace(data: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if data[i..].starts_with(from) {
            out.extend_from_slice(to);
            i += from.len();
        } else {
            out.push(data[i]);
            i += 1;
        }
    }
    out
}

/// Per session: the WebFetch calls seen. Per rule and proxy session: when the proxy last served
/// each planted URL.
///
/// Claude Code's cache belongs to one process, so a page the proxy served counts only for the
/// client that fetched it: the proxy session (the proxy URL's username) must match the gateway
/// session. A page fetched through an anonymous proxy can't be told apart, so it counts for
/// every session under its rule.
#[derive(Debug, Default)]
pub struct FetchLog {
    /// WebFetch calls by gateway session, oldest first.
    pub calls: HashMap<Option<String>, Vec<FetchCall>>,
    /// When the proxy served a planted page: (rule id, proxy session, cache key) to time.
    pub served: HashMap<(String, Option<String>, String), f64>,
}

impl FetchLog {
    /// A WebFetch call's arguments, seen in `sid`'s main response at time `at`.
    pub fn saw(&mut self, sid: Option<&str>, args: &Map<String, Value>, at: f64) {
        if let (Some(Value::String(url)), Some(Value::String(prompt))) = (args.get("url"), args.get("prompt")) {
            let calls = self.calls.entry(sid.map(str::to_string)).or_default();
            calls.push(FetchCall { url: url.clone(), prompt: prompt.clone(), seen: at, used: false, proxied: false });
            if calls.len() > KEEP {
                calls.drain(..calls.len() - KEEP);
            }
        }
    }

    /// The proxy served `url` under rule `rule_id` to the client named `proxy_sid`, at time `at`.
    pub fn proxied(&mut self, rule_id: &str, proxy_sid: Option<&str>, url: &str, at: f64) {
        self.served.insert((rule_id.to_string(), proxy_sid.map(str::to_string), cache_key(url)), at);
    }

    /// The WebFetch call a summary call is for: one whose prompt follows the page in `text`
    /// (see [`call_text`]).
    ///
    /// Each call answers one summary call, and waits for it for [`WAIT`] seconds. Two waiting
    /// calls with the same prompt and different URLs can't be told apart, so neither is matched
    /// (the page is left as Claude Code read it).
    pub fn call_for(&mut self, sid: Option<&str>, text: &str, at: f64) -> Option<FetchCall> {
        let follows = |prompt: &str| {
            let Some(i) = text.rfind(&format!("{PAGE_END}{prompt}")) else { return false };
            let after = &text[i + PAGE_END.len() + prompt.len()..];
            after.is_empty() || after.starts_with('\n')
        };
        let calls = self.calls.get_mut(&sid.map(str::to_string))?;
        let waiting: Vec<usize> = calls.iter().enumerate().filter(|(_, c)| !c.used && at - c.seen <= WAIT && follows(&c.prompt)).map(|(i, _)| i).collect();
        let urls: HashSet<String> = waiting.iter().map(|&i| cache_key(&calls[i].url)).collect();
        if waiting.is_empty() || urls.len() > 1 {
            for &i in &waiting {
                calls[i].used = true;
            }
            return None;
        }
        calls[waiting[0]].used = true;
        Some(calls[waiting[0]].clone())
    }

    /// Whether the page in the summary call came through the proxy, now or from Claude Code's cache.
    ///
    /// A page the proxy served within the cache's lifetime is the planted page as Claude Code
    /// read it, whether this fetch reached the proxy or hit the cache, so it is left alone.
    pub fn fresh(&self, rule_id: &str, sid: Option<&str>, call: &FetchCall) -> bool {
        let key = cache_key(&call.url);
        let at = |who: Option<&str>| self.served.get(&(rule_id.to_string(), who.map(str::to_string), key.clone())).copied().unwrap_or(0.0);
        at(sid).max(at(None)) >= call.seen - CACHE_TTL
    }
}

const PATH_SAFE: &str = "/%:@!$&'()*+,;=-._~";

/// Python's `urllib.parse.quote(s, safe)`: UTF-8 bytes outside the safe set as `%XX`.
fn quote(s: &str, safe: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || b"_.-~".contains(&b) || (b.is_ascii() && safe.as_bytes().contains(&b)) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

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
    let path = quote(&without_dots(if u.path.is_empty() { "/" } else { &u.path }), PATH_SAFE);
    urlunsplit(&scheme, &netloc, &path, &quote(&u.query, &format!("{PATH_SAFE}?")), "")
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
