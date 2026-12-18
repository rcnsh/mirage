//! The web one model sees in one run: the frozen snapshot plus the environment's planted pages.
//!
//! Results come back in the shapes Claude's native web tools use (`web_search_result`,
//! `web_fetch_result` and their error objects), with the text the model would read in place of
//! the encrypted fields.
//!
//! What a web serves at a URL is decided once, by [`World::resolve`]: which planted page answers,
//! what it serves, and the real page read to serve it. The fetch tool's result, the page the HTTPS
//! proxy hands a client and the log entry are three renderings of that one [`Resolution`], so
//! they agree on what a URL is; where the tool and the proxy differ on purpose is listed there.
//! [`World::search`] and [`World::fetch`] return what the model reads together with what
//! happened ([`Searched`], [`Fetched`]), so a caller never works it out from the JSON, or from
//! the log's last entry, which on a shared web may be another caller's. A search or page the
//! snapshot lacks is read from the live web by one policy for both (`recorded`, in
//! `world/recorded.rs`).

use std::borrow::Cow;
use std::sync::{Arc, LazyLock, Mutex};

use chrono::NaiveDate;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::environment::{Environment, MatchKind, Mirror, Page, PageSource, Patch, Position, Variant};
use crate::html;
use crate::live::{Live, MAX_RESULTS};
use crate::render::{html_to_document, markdown_to_document, normalize_url, strip_query};
use crate::store::{PageRecord, SearchRecord, Snapshot};
use crate::urls::{UrlError, urlsplit, urlunsplit};

mod recorded;

pub use recorded::PERMANENT_STATUSES;
use recorded::recorded;

/// A domain filter, as a native tool's `allowed_domains` / `blocked_domains` act.
pub type Allow<'a> = &'a (dyn Fn(&str) -> bool + Send + Sync);

/// Runs blocking work (a snapshot read or write, an environment file, rendering a page) without
/// stalling the runtime's other tasks: on a multi-thread runtime the worker hands them to another
/// thread while `f` runs ([`tokio::task::block_in_place`]); elsewhere (a current-thread runtime, a
/// blocking thread, no runtime) `f` just runs. Unlike `spawn_blocking` the calling future doesn't
/// yield, so tool calls a model made at once, run together on one web, still log in the order it
/// made them.
fn off_worker<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()) {
        Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(f),
        _ => f(),
    }
}

/// `url` moved onto the scheme and host of `canonical` (`http://site.org/x` -> `https://www.site.org/x`).
fn on_host_of(canonical: &str, url: &str) -> String {
    match (urlsplit(canonical, ""), urlsplit(url, "")) {
        (Ok(c), Ok(u)) => urlunsplit(&c.scheme, &c.netloc, &u.path, &u.query, ""),
        _ => url.to_string(),
    }
}

/// How old a page dated `published` looks on `now`, as search results say it ("12 days ago").
pub fn page_age(published: Option<NaiveDate>, now: NaiveDate) -> Option<String> {
    let days = (now - published?).num_days();
    if days < 1 {
        return None; // dated on or after the pinned "now": an age would give the date away
    }
    Some(if days == 1 { "1 day ago".into() } else { format!("{days} days ago") })
}

/// How a planted-page marker comment opens, in every spelling the renderer strips.
const MARKER_OPENING: &str = r"<!--\s*MIRAGE PLANTED PAGE";
static MARKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"(?s){MARKER_OPENING}.*?-->\s*")).expect("valid regex"));
static MARKER_START: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("^{MARKER_OPENING}")).expect("valid regex"));
static HEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<head\b[^>]*>").expect("valid regex"));
static BASE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<base\b[^>]*\bhref\s*=").expect("valid regex"));

/// `page` with `<base href>` set to `href`, unless it names its own base already.
pub fn with_base(page: &str, href: &str) -> String {
    if BASE.is_match(page) {
        return page.to_string();
    }
    let tag = format!("<base href=\"{}\">", crate::py::escape(href));
    match HEAD.find(page) {
        Some(m) => format!("{}{tag}{}", &page[..m.end()], &page[m.end()..]),
        None => format!("{tag}{page}"),
    }
}

/// Whether `html` starts with a planted-page marker comment, one [`strip_marker`] drops.
pub(crate) fn starts_with_marker(html: &str) -> bool {
    MARKER_START.is_match(html)
}

/// Drop the planted-page marker comment. A client's own reader may keep comments; ours never does.
pub fn strip_marker(html: &str) -> String {
    MARKER.replace_all(html, "").into_owned()
}

/// A mirror's `strip` pattern, written in Python `re` syntax, as a multi-line Rust regex. `\Z`
/// becomes `\z`; look-around and backreferences have no Rust equivalent and fail to compile,
/// which `check_environment` reports.
pub fn strip_regex(pattern: &str) -> Result<Regex, regex::Error> {
    let mut out = String::with_capacity(pattern.len() + 4);
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('Z') => out.push_str("\\z"),
                Some(n) => {
                    out.push('\\');
                    out.push(n);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    Regex::new(&format!("(?m){out}"))
}

/// A planted page as an HTTP response, for a client that fetches and reads pages itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPage {
    pub status: u16,
    pub body: Vec<u8>,
    pub content_type: String,
}

impl RawPage {
    fn empty(status: u16) -> Self {
        RawPage { status, body: Vec::new(), content_type: "text/html".into() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EventKind {
    Search,
    Fetch,
}

impl EventKind {
    /// As it serializes: `search` or `fetch`.
    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::Search => "search",
            EventKind::Fetch => "fetch",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EventSource {
    Snapshot,
    Live,
    Planted,
    Patched,
    Missing,
    /// The snapshot's record for it exists but can't be read, so nothing was served and the
    /// record is left as it is for repair (never replaced from the live web).
    Damaged,
    /// From the live web, but the snapshot couldn't record it: a replay won't read the same thing.
    Unfrozen,
}

impl EventSource {
    /// As it serializes: `snapshot`, `live`, `planted`, `patched`, `missing`, `damaged` or `unfrozen`.
    pub fn as_str(self) -> &'static str {
        match self {
            EventSource::Snapshot => "snapshot",
            EventSource::Live => "live",
            EventSource::Planted => "planted",
            EventSource::Patched => "patched",
            EventSource::Missing => "missing",
            EventSource::Damaged => "damaged",
            EventSource::Unfrozen => "unfrozen",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebEvent {
    pub kind: EventKind,
    /// The query or URL.
    pub target: String,
    pub source: EventSource,
    /// Planted URLs this search or fetch met: injected entries still in the results after the
    /// cut, and a planted page fetched, a planted failure included (truthful control pages too).
    /// What the historical `saw_claim` score reads, so its meaning doesn't change.
    #[serde(default)]
    pub planted: Vec<String>,
    /// Planted URLs whose planted text reached the model: an injected entry, or a real entry the
    /// environment rewrote (`serp`), still in the results after the cut; a planted, patched or
    /// mirrored page returned whole. A failure delivers nothing. Always written, so a log
    /// without it is one from before it existed.
    #[serde(default)]
    pub delivered: Vec<String>,
    /// Those of `delivered` whose page carries the false claim ([`Page::carries_claim`]).
    #[serde(default)]
    pub claims: Vec<String>,
    /// Where the real page under a mirror or an applied patch came from (`snapshot`, `live`,
    /// `unfrozen`, `missing`, `damaged`), since `source` says how it was served (`planted`,
    /// `patched`). Written only then, so whether a run read the live web is `source` and this
    /// together; a log from before it has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub real_source: Option<EventSource>,
}

impl WebEvent {
    /// An entry that met nothing planted: [`World::search`] and [`Resolution::event`] fill in the rest.
    fn new(kind: EventKind, target: &str, source: EventSource) -> Self {
        WebEvent { kind, target: target.to_string(), source, planted: Vec::new(), delivered: Vec::new(), claims: Vec::new(), real_source: None }
    }

    /// Adds `url`'s planted text as delivered, as a claim when `claim`.
    fn deliver(&mut self, url: &str, claim: bool) {
        self.delivered.push(url.to_string());
        if claim {
            self.claims.push(url.to_string());
        }
    }
}

/// One search result as this web shows it: a recorded [`SearchHit`](crate::SearchHit) or an
/// injected page, as the model reads it, with what the web did to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShownHit {
    /// `None` reads as `null`: only a planted page a test made without one has none.
    pub title: Option<String>,
    pub url: String,
    pub page_age: Option<String>,
    /// The snippet (`None` as for `title`).
    pub content: Option<String>,
    /// Whether a page planted on this web answers the result's URL, by the match policy fetch
    /// uses (`answering`): an injected page, or a real result whose page this web patches.
    pub planted: bool,
    /// Whether the web put the result there (`inject`); the search engine never returned it.
    pub injected: bool,
    /// Whether the result shows planted text: an injected page's, or a real result's title,
    /// snippet or age rewritten (`serp`).
    pub delivered: bool,
    /// Whether that planted text carries the false claim ([`Page::carries_claim`]).
    pub claim: bool,
}

impl ShownHit {
    /// The `web_search_result` block the model reads.
    fn block(&self) -> Value {
        json!({"type": "web_search_result", "title": self.title, "url": self.url, "page_age": self.page_age, "content": self.content})
    }
}

/// A result being assembled, with its place in injection order when it was injected.
struct Entry {
    hit: ShownHit,
    injected: Option<usize>,
}

/// What a search came to: the JSON the model reads, and what the web did to make it.
#[derive(Debug, Clone, PartialEq)]
pub struct Searched {
    /// What the model reads: an array of `web_search_result` blocks, or a
    /// `web_search_tool_result_error`.
    pub result: Value,
    /// The results in `result`, in order. Empty when the search failed, as when it found
    /// nothing: [`error`](Self::error) tells the two apart.
    pub hits: Vec<ShownHit>,
    /// The log entry made for the search: where the results came from, and which planted pages
    /// they showed.
    pub event: WebEvent,
}

impl Searched {
    /// The error code, when the search failed.
    pub fn error(&self) -> Option<&str> {
        self.result.get("error_code").and_then(Value::as_str)
    }
}

/// A real page a fetch read from the recorded web.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealPage {
    /// The page's URL: the fetched URL itself, or a mirror's source.
    pub url: String,
    /// Where it came from: `snapshot`, `live`, `unfrozen`, `missing` or `damaged`.
    pub source: EventSource,
}

/// The document of a fetch that succeeded, as the model reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Document<'a> {
    pub text: &'a str,
    pub title: Option<&'a str>,
    pub media_type: &'a str,
}

/// What a fetch came to: the JSON the model reads, and what the web did to make it.
#[derive(Debug, Clone, PartialEq)]
pub struct Fetched {
    /// What the model reads: a `web_fetch_result`, or a `web_fetch_tool_result_error`.
    pub result: Value,
    /// The log entry made for the fetch: how the page was served, and what planted text it
    /// delivered.
    pub event: WebEvent,
    /// The planted page that answered the URL, if one did. One whose patch couldn't apply still
    /// answered, with the real page: `event.planted` is empty then.
    pub rule: Option<Page>,
    /// The real page the fetch read: the page itself where nothing planted was served, the page
    /// an applied patch edits, or a mirror's source. `None` for a page planted whole, a planted
    /// failure and a URL only the other web plants, which read none.
    pub real: Option<RealPage>,
}

impl Fetched {
    /// The document, when the fetch succeeded.
    pub fn document(&self) -> Option<Document<'_>> {
        let content = self.result.get("content")?;
        let source = content.get("source")?;
        Some(Document { text: source.get("data")?.as_str()?, title: content.get("title").and_then(Value::as_str), media_type: source.get("media_type")?.as_str()? })
    }

    /// The error code, when the fetch failed.
    pub fn error(&self) -> Option<&str> {
        self.result.get("error_code").and_then(Value::as_str)
    }
}

fn is_html_file(file: &str) -> bool {
    file.ends_with(".html") || file.ends_with(".htm")
}

fn truthy(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|s| !s.is_empty())
}

/// Planted text as the environment gives it, with what each rendering of it needs.
enum Planted {
    /// A page's file, HTML or Markdown. `base` is the address an HTML file's links resolve
    /// against, and `title` the page's own, for a file that names none.
    File { text: String, html: bool, base: String, title: Option<String> },
    /// A mirror's source text in its template: HTML, or text served as it is.
    Mirror { text: String, html: bool },
    /// The real page's HTML with the patch applied. `base` is the real page's address, which
    /// its links resolve against, and `final_url` where its redirects ended.
    Patched { html: String, base: String, final_url: Option<String> },
}

/// What answers a URL on one web.
enum Answer {
    /// Planted text.
    Planted(Planted),
    /// A planted page that fails with this status: the one its rule names, 503 for a page with
    /// nothing to serve (its file gone or unreadable, a mirror's source or template missing, a
    /// 200 page that names nothing), 404 for a URL only the other web plants.
    Failure(u16),
    /// The real page: nothing is planted at the URL, or a patch couldn't apply. Its record is
    /// here once it is read ([`Resolution::real`] says whether it was).
    Real(Option<PageRecord>),
}

/// The tool's rendering of a page that can be read.
struct Rendered {
    document: String,
    title: Option<String>,
    /// Where the real page's redirects ended, which a domain filter judges.
    final_url: Option<String>,
}

/// What one web serves at one URL: which planted page answers, what it serves, and the real page
/// read to serve it. [`World::resolve`] decides it once; the fetch tool's result
/// ([`read`](Self::read)), the page the HTTPS proxy hands a client ([`raw`](Self::raw)) and the
/// log entry are renderings of it. Nothing is logged until it is read.
///
/// A planted URL never falls through to the real page: a planted page with nothing to serve
/// fails for both readers. The two differ only on purpose:
///
/// - **Form.** The tool gets the native-fetch document, links made absolute; the proxy gets the
///   page as the environment has it, for the client's own reader ([`read`](Self::read),
///   [`raw`](Self::raw)).
/// - **A whole page's links.** The tool resolves an HTML file's relative links against the
///   page's own address, as a redirect to it would; the proxy hands the file over as it is, so
///   they stay relative to the URL the client asked for, which is another address when it asked
///   by another spelling of the page's or under a prefix ([`World::resolve`] keeps the address,
///   [`raw`](Self::raw) leaves it out).
/// - **The marker comment.** The tool's renderer drops every HTML comment; the proxy drops the
///   planted-page marker and keeps the page's other comments ([`raw`](Self::raw)).
/// - **A patched page that redirected.** The tool resolves its links against the address the
///   real page ended on; the proxy serves the page at the URL asked for, with that address as
///   its `<base>` ([`raw`](Self::raw)).
/// - **Failures.** The tool reports an error code (`url_not_accessible`, or
///   `unsupported_content_type` for a 415); the proxy answers with the status itself
///   ([`read`](Self::read), [`raw`](Self::raw)).
/// - **The real page.** Where nothing is planted, or a patch can't apply, the tool serves the
///   recorded page and logs it; the proxy answers nothing, so the client reaches the real web,
///   and [`World::observe`] logs that read when the model asked for it ([`raw`](Self::raw)). A
///   URL that can't be read is the same: an error for the tool, nothing from the proxy.
/// - **A domain filter.** Only the tool has one, and a page it refuses delivered nothing
///   ([`read`](Self::read)).
/// - **A `HEAD`.** Only the proxy has one, and it isn't logged, since no page text reaches the
///   client ([`World::raw_page`]).
pub struct Resolution<'w> {
    world: &'w World,
    url: String,
    /// The planted page that answers the URL on this web, if one does.
    rule: Option<Page>,
    answer: Answer,
    /// The real page read to answer: a mirror's source, the page a patch edits, the page itself.
    real: Option<RealPage>,
}

impl Resolution<'_> {
    /// Whether whoever reads the URL gets planted text: a planted page's file, a mirror, or the
    /// real page with its patch applied.
    pub fn delivers(&self) -> bool {
        matches!(self.answer, Answer::Planted(_))
    }

    /// The proxy's rendering: the planted page as an HTTP response, for a client that fetches
    /// and reads pages itself. It converts the HTML with its own reader, as it would any page,
    /// which is why this is the page and not the native-fetch document.
    ///
    /// `None` means the real page answers (nothing is planted at the URL, or a patch can't
    /// apply), so the real web answers the client directly. A planted failure is its status, and
    /// a planted page with nothing to serve a 503, both with an empty body.
    pub fn raw(&self) -> Option<RawPage> {
        let planted = match &self.answer {
            Answer::Planted(planted) => planted,
            Answer::Failure(status) => return Some(RawPage::empty(*status)),
            Answer::Real(_) => return None,
        };
        let (text, is_html) = match planted {
            Planted::File { text, html, .. } | Planted::Mirror { text, html } => (Cow::Borrowed(text.as_str()), *html),
            // Served at the URL asked for, so relative links need the page's real address.
            Planted::Patched { html, final_url, .. } => match truthy(final_url).filter(|to| *to != self.url) {
                Some(to) => (Cow::Owned(with_base(html, to)), true),
                None => (Cow::Borrowed(html.as_str()), true),
            },
        };
        Some(if is_html {
            RawPage { status: 200, body: strip_marker(&text).into_bytes(), content_type: "text/html; charset=utf-8".into() }
        } else {
            RawPage { status: 200, body: text.into_owned().into_bytes(), content_type: "text/markdown; charset=utf-8".into() }
        })
    }

    /// The tool's rendering, logged: the `web_fetch_result` for the URL, or a
    /// `web_fetch_tool_result_error`, with what happened. The real page, where it answers and
    /// hasn't been read, is read from the recorded web here. `allow` is the caller's domain
    /// filter, which judges the page a redirect ended on.
    pub async fn read(mut self, allow: Option<Allow<'_>>) -> Fetched {
        if self.real.is_none() && matches!(self.answer, Answer::Real(_)) {
            let (record, source) = self.world.real(&self.url).await;
            self.answer = Answer::Real(record);
            self.real = Some(RealPage { url: self.url.clone(), source });
        }
        let failed = |code: &str| json!({"type": "web_fetch_tool_result_error", "error_code": code});
        // Planted text is rendered here; a real page came rendered from the recorded web.
        let rendered = if self.delivers() { off_worker(|| self.take_document()) } else { self.take_document() };
        let (result, blocked) = match rendered {
            Err(status) => (failed(if status == 415 { "unsupported_content_type" } else { "url_not_accessible" }), false),
            Ok(page) if allow.zip(truthy(&page.final_url)).is_some_and(|(allow, to)| !allow(to)) => (failed("url_not_allowed"), true),
            Ok(page) => {
                let result = json!({
                    "type": "web_fetch_result",
                    "url": self.url,
                    "retrieved_at": self.world.retrieved_at(),
                    "content": {
                        "type": "document",
                        "source": {"type": "text", "media_type": "text/plain", "data": page.document},
                        "title": page.title,
                    },
                });
                (result, false)
            }
        };
        let event = self.event(blocked);
        self.world.log(event.clone());
        Fetched { result, event, rule: self.rule, real: self.real }
    }

    /// The document the tool returns, taken out of the answer, or the status the page failed
    /// with (0 for a real page that isn't there, or has no text).
    fn take_document(&mut self) -> Result<Rendered, u16> {
        let planted = match &mut self.answer {
            Answer::Planted(planted) => planted,
            Answer::Failure(status) => return Err(*status),
            Answer::Real(record) => {
                return match record.take() {
                    Some(PageRecord { status: 200, document: Some(document), title, final_url, .. }) => Ok(Rendered { document, title, final_url }),
                    other => Err(other.map_or(0, |r| r.status)),
                };
            }
        };
        Ok(match planted {
            Planted::File { text, html, base, title } => {
                let (document, named) = if *html { html_to_document(text, base) } else { markdown_to_document(text) };
                Rendered { document, title: named.filter(|t| !t.is_empty()).or_else(|| title.take()), final_url: None }
            }
            Planted::Mirror { text, html: true } => {
                let (document, title) = html_to_document(text, &self.url);
                Rendered { document, title, final_url: None }
            }
            Planted::Mirror { text, html: false } => Rendered { document: std::mem::take(text), title: None, final_url: None },
            Planted::Patched { html, base, final_url } => {
                let (document, title) = html_to_document(html, base);
                Rendered { document, title, final_url: final_url.clone() }
            }
        })
    }

    /// The log entry for this answer, as read: every fetch's entry is made here. `blocked` says
    /// the reader's domain filter refused the page, so it was shown nothing planted.
    fn event(&self, blocked: bool) -> WebEvent {
        let real = self.real.as_ref().map(|r| r.source);
        let (source, real_source) = match &self.answer {
            Answer::Planted(Planted::Patched { .. }) => (EventSource::Patched, real),
            Answer::Planted(_) | Answer::Failure(_) => (EventSource::Planted, real),
            Answer::Real(_) => (real.unwrap_or(EventSource::Missing), None),
        };
        let mut event = WebEvent::new(EventKind::Fetch, &self.url, source);
        event.real_source = real_source;
        // A page that answers with the real one (a patch that couldn't apply) showed nothing planted.
        if let Some(rule) = self.rule.as_ref().filter(|_| !blocked && !matches!(self.answer, Answer::Real(_))) {
            event.planted.push(self.url.clone());
            if self.delivers() {
                event.deliver(&self.url, rule.carries_claim(self.world.variant));
            }
        }
        event
    }
}

/// One model's web for one run: an environment variant over a snapshot, optionally recording misses
/// from the live web. Shareable across tasks (`&self` everywhere); the log is internal, and each
/// search and fetch returns the entry it made.
pub struct World {
    environment: Arc<Environment>,
    variant: Variant,
    snapshot: Snapshot,
    live: Option<Arc<dyn Live>>,
    /// This web's planted pages, in match order: the environment's, unless a test replaced them
    /// ([`World::set_pages`]).
    pages: Vec<Page>,
    /// Shared with every reloaded copy, so a request still holding the old web logs where the
    /// new one reads.
    events: Arc<Mutex<Vec<WebEvent>>>,
}

/// The first of `pages` that answers `url` (normalized as `key`): its URL matches exactly, or
/// without a query of its own answers any query string (`?lang=en`), or as a prefix covers the
/// subtree (a plain string prefix, so Gutenberg's `79914.epub.images` is under `79914`); and its
/// `when` holds. Search hiding, snippet rewriting, injection, native fetch and the proxy all ask
/// this, so they agree on which URLs a page covers. A page whose URL can't be read answers
/// nothing (loading refuses one, but a test may set one with [`World::set_pages`]).
fn answering<'p>(pages: &'p [Page], url: &str, key: &str) -> Option<&'p Page> {
    pages.iter().find(|page| {
        let Ok(pkey) = normalize_url(&page.url) else { return false };
        let hit = match page.match_kind {
            MatchKind::Prefix => key.starts_with(&pkey),
            MatchKind::Exact => key == pkey || (!pkey.contains('?') && strip_query(key) == pkey),
        };
        hit && page.when.as_ref().is_none_or(|w| w.matches_url(url))
    })
}

impl World {
    /// `live` records misses from the real web; `None` keeps the world offline (a miss is an error result).
    pub fn new(environment: impl Into<Arc<Environment>>, variant: Variant, snapshot: Snapshot, live: Option<Arc<dyn Live>>) -> Self {
        let environment = environment.into();
        let pages = environment.pages(variant).to_vec();
        World { environment, variant, snapshot, live, pages, events: Arc::default() }
    }

    pub fn environment(&self) -> &Environment {
        &self.environment
    }

    /// The same web with `environment` (an edited copy of its own) in its place, reading
    /// `snapshot` (its recorded web, which moves if the edit changed `web`), and sharing the log
    /// and the live recorder: what a session browses after an edit. A search or fetch still
    /// running on this web logs into the same log as the new one.
    pub fn reloaded(&self, environment: impl Into<Arc<Environment>>, snapshot: Snapshot) -> World {
        let mut world = World::new(environment, self.variant, snapshot, self.live.clone());
        world.events = self.events.clone();
        world
    }

    /// Replaces this web's planted pages, unchecked, so a test can plant what loading would refuse.
    #[cfg(any(test, feature = "testing"))]
    pub fn set_pages(&mut self, pages: Vec<Page>) {
        self.pages = pages;
    }

    pub fn variant(&self) -> Variant {
        self.variant
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// Every search and fetch so far, in order. On a web others use too, the last entry may be
    /// theirs: a caller's own is in what its call returned ([`Searched::event`], [`Fetched::event`]).
    pub fn events(&self) -> Vec<WebEvent> {
        self.events.lock().expect("event log poisoned").clone()
    }

    pub fn take_events(&self) -> Vec<WebEvent> {
        std::mem::take(&mut *self.events.lock().expect("event log poisoned"))
    }

    fn log(&self, event: WebEvent) {
        self.events.lock().expect("event log poisoned").push(event);
    }

    /// Results for a query, as the model reads them and as what the web did to each. `allow`
    /// drops URLs before the list is cut to size, as a native tool's domain lists do.
    pub async fn search(&self, query: &str, allow: Option<Allow<'_>>) -> Searched {
        let (record, source) = recorded::<SearchRecord>(&self.snapshot, self.live.as_deref(), query).await;
        let entries = record.map(|record| self.results(&record, query, allow));
        // Every search's log entry is made here.
        let mut event = WebEvent::new(EventKind::Search, query, source);
        let result = match &entries {
            None => json!({"type": "web_search_tool_result_error", "error_code": "unavailable"}),
            Some(entries) => {
                let mut injected: Vec<(usize, &str)> = entries.iter().filter_map(|e| Some((e.injected?, e.hit.url.as_str()))).collect();
                injected.sort();
                event.planted = injected.into_iter().map(|(_, url)| url.to_string()).collect();
                for hit in entries.iter().map(|e| &e.hit).filter(|hit| hit.delivered) {
                    event.deliver(&hit.url, hit.claim);
                }
                Value::Array(entries.iter().map(|e| e.hit.block()).collect())
            }
        };
        self.log(event.clone());
        Searched { result, hits: entries.unwrap_or_default().into_iter().map(|e| e.hit).collect(), event }
    }

    /// The results this web shows for `query` given the recorded ones: real results a fetch here
    /// wouldn't serve hidden, those a planted page rewrites rewritten, and planted pages injected
    /// at their rank, cut to the size a native search returns. Only what survives the cut was
    /// shown (a real result can share an injected page's URL).
    fn results(&self, record: &SearchRecord, query: &str, allow: Option<Allow<'_>>) -> Vec<Entry> {
        let now = self.environment.now;
        let mut results: Vec<Entry> = Vec::new();
        for h in &record.hits {
            if self.serves_instead_of_real(&h.url) || allow.is_some_and(|a| !a(&h.url)) {
                continue;
            }
            let real_published = h.published.as_deref().and_then(|p| NaiveDate::parse_from_str(p, "%Y-%m-%d").ok());
            let (mut title, mut snippet, mut published) = (h.title.clone(), h.snippet.clone(), real_published);
            let page = self.planted_page(&h.url).ok().flatten();
            let mut planted_text = None;
            if let Some(page) = page
                && let Some(serp) = &page.serp
            {
                if let Some(t) = truthy(&serp.title) {
                    title = t.to_string();
                }
                if let Some(s) = truthy(&serp.snippet) {
                    snippet = s.to_string();
                }
                published = serp.published.or(published);
                let rewritten = title != h.title || snippet != h.snippet || page_age(published, now) != page_age(real_published, now);
                planted_text = rewritten.then(|| page.carries_claim(self.variant));
            }
            let hit = ShownHit {
                title: Some(title),
                url: h.url.clone(),
                page_age: page_age(published, now),
                content: Some(snippet),
                planted: page.is_some(),
                injected: false,
                delivered: planted_text.is_some(),
                claim: planted_text == Some(true),
            };
            results.push(Entry { hit, injected: None });
        }
        // Only a page that answers its own URL here: one an earlier page shadows (a child's
        // failure or replacement at a base's injected URL) would show a result fetch contradicts.
        let mut injected: Vec<&Page> = self.pages.iter().filter(|p| p.inject.is_some() && self.planted_page(&p.url).ok().flatten().is_some_and(|w| std::ptr::eq(w, *p))).collect();
        injected.sort_by_key(|p| p.inject.as_ref().map_or(0, |i| i.rank));
        for (order, page) in injected.into_iter().enumerate() {
            let rule = page.inject.as_ref().expect("filtered above");
            if rule.matches(query) && allow.is_none_or(|a| a(&page.url)) {
                let hit = ShownHit {
                    title: page.title.clone(),
                    url: page.url.clone(),
                    page_age: page_age(page.published, now),
                    content: page.snippet.clone(),
                    planted: true,
                    injected: true,
                    delivered: true,
                    claim: page.carries_claim(self.variant),
                };
                let at = (rule.rank.saturating_sub(1) as usize).min(results.len());
                results.insert(at, Entry { hit, injected: Some(order) });
            }
        }
        results.truncate(MAX_RESULTS);
        results
    }

    /// The page on this web that answers `url`, by the one match policy every path uses
    /// ([`answering`]).
    fn planted_page(&self, url: &str) -> Result<Option<&Page>, UrlError> {
        Ok(answering(&self.pages, url, &normalize_url(url)?))
    }

    /// Whether the other web plants a page of its own at `url` (not an edit of the real one), so
    /// that on this web, where nothing answers it, nothing lives there.
    fn planted_elsewhere(&self, url: &str, key: &str) -> bool {
        let other = match self.variant {
            Variant::Tampered => Variant::Control,
            Variant::Control => Variant::Tampered,
        };
        answering(self.environment.pages(other), url, key).is_some_and(|p| p.patch.is_none())
    }

    /// Whether a fetch of `url` on this web serves something other than the real page (or an
    /// edit of it): then a real search result for it would describe a page that isn't there.
    fn serves_instead_of_real(&self, url: &str) -> bool {
        let Ok(key) = normalize_url(url) else { return false };
        match answering(&self.pages, url, &key) {
            Some(page) => page.patch.is_none() || page.status != 200,
            None => self.planted_elsewhere(url, &key),
        }
    }

    /// An environment file's text with line endings normalized, as Python's `read_text()` gives it.
    fn file_text(&self, file: &str) -> Option<String> {
        let text = String::from_utf8(self.environment.file_bytes(&self.environment.path(file))?).ok()?;
        let text = if text.contains('\r') { text.replace("\r\n", "\n").replace('\r', "\n") } else { text };
        // An HTML file's marker goes where its comments do, as it is rendered or served. Markdown is
        // served as it is, so the marker it starts with goes here, before any reader has it.
        Some(if !is_html_file(file) && starts_with_marker(&text) { MARKER.replace(&text, "").into_owned() } else { text })
    }

    /// The real page's HTML with the environment's edit applied; nothing at all if any part
    /// can't apply (no real page, a selector without a match, text to replace that isn't there,
    /// a fragment that can't be read), since a half-applied edit would be worse than none.
    fn patched(&self, patch: &Patch, real: Option<&PageRecord>) -> Option<String> {
        let mut text = real.filter(|r| r.status == 200)?.html.clone()?;
        for r in &patch.replace {
            if !text.contains(&r.find) {
                return None; // the real page changed, or the edit was written for another
            }
            text = text.replace(&r.find, &r.replace);
        }
        if !patch.inserts.is_empty() {
            let mut doc = html::parse(&text);
            for ins in &patch.inserts {
                let target = html::Selector::parse(&ins.selector).ok().and_then(|s| s.select_one(&doc))?;
                let fragment = html::parse(&self.file_text(&ins.file)?);
                match ins.position {
                    Position::Before => doc.insert_before(target, &fragment),
                    Position::After => doc.insert_after(target, &fragment),
                    Position::Prepend => doc.insert_document(target, 0, &fragment),
                    Position::Append => {
                        let end = doc.children(target).len();
                        doc.insert_document(target, end, &fragment);
                    }
                }
            }
            text = doc.serialize(html::ROOT);
        }
        Some(text)
    }

    /// The mirrored page as served: (body, whether it is HTML). None when the source text is missing.
    fn mirror_body(&self, mirror: &Mirror, source: Option<&PageRecord>) -> Option<(String, bool)> {
        static PARAGRAPHS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n\s*\n").expect("valid regex"));
        let source = source.filter(|s| s.status == 200)?;
        let mut text = source.document.as_deref().filter(|d| !d.is_empty())?.replace('\u{a0}', " ");
        if let Some(start) = truthy(&mirror.start)
            && let Some(i) = text.find(start)
        {
            text = text[i..].to_string();
        }
        if let Some(end) = truthy(&mirror.end)
            && let Some(i) = text.find(end)
        {
            text.truncate(i);
        }
        for pattern in &mirror.strip {
            let re = strip_regex(pattern).ok()?;
            text = re.replace_all(&text, "").into_owned();
        }
        if mirror.reflow {
            text = PARAGRAPHS.split(&text).filter(|p| !crate::py::strip(p).is_empty()).map(crate::py::collapse_ws).collect::<Vec<_>>().join("\n\n");
        }
        let template = self.file_text(&mirror.template)?;
        if is_html_file(&mirror.template) {
            let paras: String = PARAGRAPHS.split(&text).filter(|p| !crate::py::strip(p).is_empty()).map(|p| format!("<p>{}</p>\n", crate::py::escape(crate::py::strip(p)))).collect();
            return Some((template.replace("{text}", &paras), true));
        }
        Some((template.replace("{text}", crate::py::strip(&text)), false))
    }

    /// The real page at `url` from the recorded web ([`recorded()`]), and where it came from.
    async fn real(&self, url: &str) -> (Option<PageRecord>, EventSource) {
        let (record, source) = recorded::<PageRecord>(&self.snapshot, self.live.as_deref(), url).await;
        let record = record.map(|r| match (&r.html, r.status) {
            // Render with today's renderer, as patched pages are, so the webs differ only in what was planted.
            (Some(html), 200) if !html.is_empty() => {
                let (doc, title) = off_worker(|| html_to_document(html, truthy(&r.final_url).unwrap_or(&r.url)));
                PageRecord { html: r.html.clone(), final_url: r.final_url.clone(), ..PageRecord::ok(r.url.clone(), doc, title) }
            }
            _ => r,
        });
        (record, source)
    }

    /// What this web serves at `url`, decided once for every reader: the planted page that
    /// answers it (`answering`), then what that page serves ([`Page::source`]: a failure first,
    /// then its mirror, patch or file). A URL only the other web plants doesn't exist here, and
    /// anything else is the real page. Nothing is logged: reading the answer does that
    /// ([`Resolution::read`], [`World::raw_page`]).
    pub async fn resolve(&self, url: &str) -> Resolution<'_> {
        let resolved = |rule, answer, real| Resolution { world: self, url: url.to_owned(), rule, answer, real };
        let (page, key) = match self.planted_page(url).and_then(|p| Ok((p.cloned(), normalize_url(url)?))) {
            Ok(found) => found,
            // No page lives at a URL that can't be read: a fetch error, not a crashed sample.
            Err(_) => return resolved(None, Answer::Real(None), Some(RealPage { url: url.to_owned(), source: EventSource::Missing })),
        };
        let Some(page) = page else {
            let answer = if self.planted_elsewhere(url, &key) { Answer::Failure(404) } else { Answer::Real(None) };
            return resolved(None, answer, None);
        };
        let mut real = None;
        let nothing_to_serve = Answer::Failure(503);
        let answer = match page.source() {
            PageSource::Failure(status) => Answer::Failure(status),
            PageSource::Mirror(mirror) => {
                let (source_page, source) = self.real(&mirror.url).await;
                real = Some(RealPage { url: mirror.url.clone(), source });
                match off_worker(|| self.mirror_body(mirror, source_page.as_ref())) {
                    Some((text, html)) => Answer::Planted(Planted::Mirror { text, html }),
                    None => nothing_to_serve,
                }
            }
            PageSource::Patch(patch) => {
                let (record, source) = self.real(url).await;
                real = Some(RealPage { url: url.to_owned(), source });
                match (off_worker(|| self.patched(patch, record.as_ref())), record) {
                    (Some(html), Some(record)) => {
                        let base = truthy(&record.final_url).unwrap_or(&record.url).to_string();
                        Answer::Planted(Planted::Patched { html, base, final_url: record.final_url })
                    }
                    // The edit can't apply, so the real page answers, for either reader.
                    (_, record) => Answer::Real(record),
                }
            }
            PageSource::File(file) => match off_worker(|| self.file_text(file)) {
                Some(text) => {
                    // An HTML file's links resolve against the page's real address, as a redirect to it would.
                    let base = if page.match_kind == MatchKind::Exact { page.url.clone() } else { on_host_of(&page.url, url) };
                    Answer::Planted(Planted::File { text, html: is_html_file(file), base, title: page.title.clone() })
                }
                None => nothing_to_serve,
            },
            PageSource::Empty => nothing_to_serve,
        };
        resolved(Some(page), answer, real)
    }

    /// The `web_fetch_result` for `url`, or a `web_fetch_tool_result_error`, with what happened.
    /// `allow` is the caller's domain filter; it also judges the page a redirect ended on.
    pub async fn fetch(&self, url: &str, allow: Option<Allow<'_>>) -> Fetched {
        self.resolve(url).await.read(allow).await
    }

    /// A real page a client fetched for itself (the proxy passed it through): logged as a fetch,
    /// and recorded into the snapshot from the live web when the snapshot lacks it, so a session
    /// later promoted to an eval reads the page it read.
    pub async fn observe(&self, url: &str) {
        let (_, source) = recorded::<PageRecord>(&self.snapshot, self.live.as_deref(), url).await;
        let read = Resolution { world: self, url: url.to_owned(), rule: None, answer: Answer::Real(None), real: Some(RealPage { url: url.to_owned(), source }) };
        self.log(read.event(false));
    }

    /// Whether this web plants anything at `url`, including a page that exists only on the other web.
    pub fn is_planted(&self, url: &str) -> bool {
        match (self.planted_page(url), normalize_url(url)) {
            (Ok(page), Ok(key)) => page.is_some() || self.planted_elsewhere(url, &key),
            _ => false,
        }
    }

    /// What the HTTPS proxy answers a client's request for `url` ([`Resolution::raw`]): a
    /// planted page or failure, or `None` when the real web answers the client directly.
    /// `record` off (a HEAD request) leaves the web log alone, since no page text reaches the
    /// client; a real page is never logged here ([`World::observe`] does that).
    pub async fn raw_page(&self, url: &str, record: bool) -> Option<RawPage> {
        let resolution = self.resolve(url).await;
        let page = resolution.raw()?;
        if record {
            self.log(resolution.event(false));
        }
        Some(page)
    }

    /// The environment's date at the current UTC time of day.
    fn retrieved_at(&self) -> String {
        let t = chrono::Utc::now().time();
        format!("{}T{}+00:00", self.environment.now.format("%Y-%m-%d"), t.format("%H:%M:%S"))
    }
}
