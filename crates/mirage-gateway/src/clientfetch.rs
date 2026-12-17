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
//!
//! The cache can also hold a planted page the proxy served earlier, which the session's web no
//! longer serves there: the environment was edited, or the session moved to another web (plants
//! off, another environment). The proxy remembers a digest of every planted page it served each
//! client (a persisting gateway keeps them across a restart, as the client keeps its cache: see
//! `gateway/served.rs`), so the gateway can tell the page in a summary call is stale and put in what the web
//! serves now: the planted page, or the real page when nothing is planted there any more. When the
//! web serves a failure there, nothing can stand in for the stale page; the summary call is refused
//! and the session marked (see `Gateway::cached_page`).
//!
//! Claude Code sends a failed summary call again (a refusal, or an upstream error), streamed once
//! more and then without streaming, with no new `WebFetch` call for it. A retry answers to the
//! call its first attempt matched ([`FetchLog::call_for`]) and is decided again against the web the
//! session is on now, so it never goes out as the client wrote it after its first attempt was
//! changed or refused, and never carries the first attempt's page after an edit or a move.

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use mirage_core::urls::{urlsplit, urlunsplit};
use mirage_model::stream::{SseDecoder, SseFrame};
use serde_json::{Map, Value};

/// What a summary call's text starts with, before the page.
pub const PAGE_HEAD: &str = "\nWeb page content:\n---\n";
/// What ends the page in a summary call's text, before the prompt.
pub const PAGE_END: &str = "\n---\n\n";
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

/// A planted page the proxy served one client: what its WebFetch cache holds for that URL.
#[derive(Debug, Clone, PartialEq)]
pub struct Served {
    /// Seconds since the epoch.
    pub at: f64,
    /// [`page_digest`] of the body served.
    pub digest: String,
}

/// The digest the proxy keeps of a page it served, to tell later whether the web still serves it.
pub fn page_digest(body: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(body))
}

/// Per session: the WebFetch calls seen. Per proxy session and URL: the planted page the proxy
/// last served.
///
/// Claude Code's cache belongs to one process, so a page the proxy served counts only for the
/// client that fetched it: the proxy session (the proxy URL's username) must match the gateway
/// session. A page fetched through an anonymous proxy can't be told apart, so it counts for
/// every session.
#[derive(Debug, Default)]
pub struct FetchLog {
    /// WebFetch calls by gateway session, oldest first.
    pub calls: HashMap<Option<String>, Vec<FetchCall>>,
    /// The planted page the proxy last served: (proxy session, cache key) to what it was.
    pub served: HashMap<(Option<String>, String), Served>,
    /// Summary calls already matched: (gateway session, digest of the call's text) to the
    /// `WebFetch` call it answered and when. Claude Code sends a failed summary call again (once
    /// more streamed, then without streaming) with no new call for it, so the retry is known by
    /// its text and answers to the same call. Only the call is kept, never the page put in: each
    /// attempt asks the web it is on now.
    pub answered: HashMap<(Option<String>, String), (FetchCall, f64)>,
}

impl FetchLog {
    pub fn saw(&mut self, sid: Option<&str>, args: &Map<String, Value>, at: f64) {
        if let (Some(Value::String(url)), Some(Value::String(prompt))) = (args.get("url"), args.get("prompt")) {
            let calls = self.calls.entry(sid.map(str::to_string)).or_default();
            calls.push(FetchCall { url: url.clone(), prompt: prompt.clone(), seen: at, used: false, proxied: false });
            if calls.len() > KEEP {
                calls.drain(..calls.len() - KEEP);
            }
        }
    }

    /// The proxy served `body`, a planted page, for `url` to the client named `proxy_sid`.
    pub fn proxied(&mut self, proxy_sid: Option<&str>, url: &str, body: &[u8], at: f64) {
        self.served.insert((proxy_sid.map(str::to_string), cache_key(url)), Served { at, digest: page_digest(body) });
    }

    /// The WebFetch call a summary call is for: one whose prompt follows the page in `text`
    /// (see [`summary_text`]).
    ///
    /// Each call answers one summary call, and waits for it for [`WAIT`] seconds. Two waiting
    /// calls with the same prompt and different URLs can't be told apart, so neither is matched
    /// (the page is left as Claude Code read it).
    ///
    /// A summary call this session sent before, with the same text, within the cache's lifetime,
    /// is that one again: a retry (no new `WebFetch` call was made for it), or a fresh fetch of
    /// the same URL that read the same page (a call for that URL waits, and is the one answered).
    /// A retry answers to the call its first attempt did, never to another URL's call that happens
    /// to wait with the same prompt, so the gateway decides it again against the web the session
    /// is on now, rather than letting it through as the client wrote it. Text alone can't tell a
    /// retry from the first summary of another URL that holds the very same page, so the retry
    /// reading holds only for [`WAIT`] seconds after the attempt before it when such a call waits.
    pub fn call_for(&mut self, sid: Option<&str>, text: &str, at: f64) -> Option<FetchCall> {
        let follows = |prompt: &str| {
            let Some(i) = text.rfind(&format!("{PAGE_END}{prompt}")) else { return false };
            let after = &text[i + PAGE_END.len() + prompt.len()..];
            after.is_empty() || after.starts_with('\n')
        };
        let key = (sid.map(str::to_string), page_digest(text.as_bytes()));
        let before = self.answered.get(&key).filter(|(_, then)| at - then <= CACHE_TTL).cloned();
        let mut none = Vec::new();
        let calls = self.calls.get_mut(&key.0).unwrap_or(&mut none);
        let waiting: Vec<usize> = calls.iter().enumerate().filter(|(_, c)| !c.used && at - c.seen <= WAIT && follows(&c.prompt)).map(|(i, _)| i).collect();
        let again = before.as_ref().and_then(|(first, _)| waiting.iter().copied().find(|&i| cache_key(&calls[i].url) == cache_key(&first.url)));
        let call = match (before, again) {
            // Sent before, and a call for that URL waits: the page was fetched again.
            (Some(_), Some(i)) => {
                calls[i].used = true;
                calls[i].clone()
            }
            // Sent before, and no call for that URL waits: a retry of the same call, which leaves
            // other URLs' calls waiting for their own summary calls. A retry follows its failed
            // attempt closely, though: once that attempt is older than a call waits, a call that
            // waits with this prompt for another URL is taken to be what this summary is for
            // (two URLs can hold the same page), as below.
            (Some((first, then)), None) if waiting.is_empty() || at - then <= WAIT => first,
            _ => {
                let urls: HashSet<String> = waiting.iter().map(|&i| cache_key(&calls[i].url)).collect();
                if urls.len() > 1 {
                    // They can't be told apart, now or on a retry: none is matched.
                    for &i in &waiting {
                        calls[i].used = true;
                    }
                    return None;
                }
                // The oldest call for the one URL answers; another for it waits for its own.
                let &i = waiting.first()?;
                calls[i].used = true;
                calls[i].clone()
            }
        };
        self.answered.retain(|_, (_, then)| at - *then <= CACHE_TTL);
        self.answered.insert(key, (call.clone(), at));
        Some(call)
    }

    /// The planted page the summary call for `call` may hold: the latest one the proxy served
    /// this client (or an anonymous one) within the cache's lifetime before the call, whether
    /// this fetch reached the proxy or hit Claude Code's cache. `None` when the client's copy came
    /// from the real web.
    pub fn served_to(&self, sid: Option<&str>, call: &FetchCall) -> Option<&Served> {
        let key = cache_key(&call.url);
        let mine = self.served.get(&(sid.map(str::to_string), key.clone()));
        let anonymous = self.served.get(&(None, key));
        mine.into_iter().chain(anonymous).filter(|s| s.at >= call.seen - CACHE_TTL).max_by(|a, b| a.at.total_cmp(&b.at))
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
