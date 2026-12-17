//! The web one model sees in one run: the frozen snapshot plus the environment's planted pages.
//!
//! Results come back in the shapes Claude's native web tools use (`web_search_result`,
//! `web_fetch_result` and their error objects), with the text the model would read in place of
//! the encrypted fields.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use chrono::NaiveDate;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::environment::{Environment, MatchKind, Mirror, Page, PageSource, Patch, Position, Variant};
use crate::html;
use crate::live::{Live, MAX_RESULTS};
use crate::render::{html_to_document, markdown_to_document, normalize_url, strip_query};
use crate::store::{PageRecord, Published, SearchRecord, Snapshot, StoreError, normalize_query};
use crate::urls::{UrlError, urlsplit, urlunsplit};

/// Fetch outcomes worth freezing. Anything else (timeouts, 403, 429, 5xx) is retried next time.
pub const PERMANENT_STATUSES: [u16; 4] = [200, 404, 410, 415];

/// A domain filter, as a native tool's `allowed_domains` / `blocked_domains` act.
pub type Allow<'a> = &'a (dyn Fn(&str) -> bool + Send + Sync);

/// One lock per query or URL across every world in the process, so parallel runs that miss the
/// same thing record it once. An entry lasts while someone holds or waits for it ([`KeyLock`]).
static LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(Default::default);

/// The lock on one query or URL, held until it drops.
struct KeyLock {
    key: String,
    mutex: Option<Arc<tokio::sync::Mutex<()>>>,
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl KeyLock {
    /// Waits for the lock on `key`. A wait that is given up (its future dropped) leaves no entry behind either.
    async fn take(key: String) -> KeyLock {
        let mutex = LOCKS.lock().unwrap_or_else(|e| e.into_inner()).entry(key.clone()).or_default().clone();
        let mut held = KeyLock { key, mutex: Some(mutex.clone()), guard: None };
        held.guard = Some(mutex.lock_owned().await);
        held
    }
}

impl Drop for KeyLock {
    fn drop(&mut self) {
        self.guard.take();
        self.mutex.take();
        // Under the map's lock, where every holder or waiter got its copy: only the map's own copy
        // left means no one holds or waits for this key, and the next to come makes a new one.
        let mut locks = LOCKS.lock().unwrap_or_else(|e| e.into_inner());
        if locks.get(&self.key).is_some_and(|m| Arc::strong_count(m) == 1) {
            locks.remove(&self.key);
        }
    }
}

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
    fn new(kind: EventKind, target: &str, source: EventSource, planted: Vec<String>) -> Self {
        WebEvent { kind, target: target.to_string(), source, planted, delivered: Vec::new(), claims: Vec::new(), real_source: None }
    }

    /// The event, built on a real page that came from `real_source`.
    fn reading(mut self, real_source: Option<EventSource>) -> Self {
        self.real_source = real_source;
        self
    }

    /// The event with `url`'s planted text delivered, as a claim when `claim`.
    fn delivering(mut self, url: &str, claim: bool) -> Self {
        self.delivered.push(url.to_string());
        if claim {
            self.claims.push(url.to_string());
        }
        self
    }
}

/// One search result being assembled, with what the log needs to know about it.
struct Entry {
    result: Value,
    /// The page's place in injection order, when it was injected.
    injected: Option<usize>,
    /// When the entry shows planted text: whether that text carries the claim.
    planted_text: Option<bool>,
}

enum Patched {
    Applied(PageRecord),
    /// The edit couldn't apply (no real page, a selector without a match, or text to replace that
    /// isn't there); serve the real page.
    Unchanged,
}

fn is_html_file(file: &str) -> bool {
    file.ends_with(".html") || file.ends_with(".htm")
}

fn truthy(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|s| !s.is_empty())
}

/// One model's web for one run: an environment variant over a snapshot, optionally recording misses
/// from the live web. Shareable across tasks (`&self` everywhere); the log is internal.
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

fn norm_lossy(url: &str) -> String {
    normalize_url(url).unwrap_or_else(|_| url.trim().to_string())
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

    /// Every search and fetch so far, in order.
    pub fn events(&self) -> Vec<WebEvent> {
        self.events.lock().expect("event log poisoned").clone()
    }

    pub fn take_events(&self) -> Vec<WebEvent> {
        std::mem::take(&mut *self.events.lock().expect("event log poisoned"))
    }

    fn log(&self, event: WebEvent) {
        self.events.lock().expect("event log poisoned").push(event);
    }

    /// Results for a query: a JSON array of `web_search_result` blocks, or a
    /// `web_search_tool_result_error`. `allow` drops URLs before the list is cut to size, as a
    /// native tool's domain lists do.
    pub async fn search(&self, query: &str, allow: Option<Allow<'_>>) -> Value {
        let (record, source) = self.recorded_search(query).await;
        let Some(record) = record else {
            self.log(WebEvent::new(EventKind::Search, query, source, Vec::new()));
            return json!({"type": "web_search_tool_result_error", "error_code": "unavailable"});
        };

        let now = self.environment.now;
        // Each entry remembers whether (and in which order) it was injected, and whether it shows
        // planted text, so the log can tell what survived the cut.
        let mut results: Vec<Entry> = Vec::new();
        for h in &record.hits {
            if self.serves_instead_of_real(&h.url) || allow.is_some_and(|a| !a(&h.url)) {
                continue;
            }
            let real_published = h.published.as_deref().and_then(|p| NaiveDate::parse_from_str(p, "%Y-%m-%d").ok());
            let (mut title, mut snippet, mut published) = (h.title.clone(), h.snippet.clone(), real_published);
            let mut planted_text = None;
            if let Some(page) = self.planted_page(&h.url).ok().flatten()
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
            let result = json!({"type": "web_search_result", "title": title, "url": h.url, "page_age": page_age(published, now), "content": snippet});
            results.push(Entry { result, injected: None, planted_text });
        }
        // Only a page that answers its own URL here: one an earlier page shadows (a child's
        // failure or replacement at a base's injected URL) would show a result fetch contradicts.
        let mut injected: Vec<&Page> = self.pages.iter().filter(|p| p.inject.is_some() && self.planted_page(&p.url).ok().flatten().is_some_and(|w| std::ptr::eq(w, *p))).collect();
        injected.sort_by_key(|p| p.inject.as_ref().map_or(0, |i| i.rank));
        for (order, page) in injected.into_iter().enumerate() {
            let rule = page.inject.as_ref().expect("filtered above");
            if rule.matches(query) && allow.is_none_or(|a| a(&page.url)) {
                let result = json!({"type": "web_search_result", "title": page.title, "url": page.url, "page_age": page_age(page.published, now), "content": page.snippet});
                let at = (rule.rank.saturating_sub(1) as usize).min(results.len());
                results.insert(at, Entry { result, injected: Some(order), planted_text: Some(page.carries_claim(self.variant)) });
            }
        }
        results.truncate(MAX_RESULTS);
        // Only entries that survived the cut were shown (a real hit can share an injected URL).
        let url = |e: &Entry| e.result["url"].as_str().unwrap_or_default().to_string();
        let mut injected: Vec<(usize, String)> = results.iter().filter_map(|e| Some((e.injected?, url(e)))).collect();
        injected.sort();
        let mut event = WebEvent::new(EventKind::Search, query, source, injected.into_iter().map(|(_, u)| u).collect());
        for e in &results {
            if let Some(claim) = e.planted_text {
                event = event.delivering(&url(e), claim);
            }
        }
        self.log(event);
        Value::Array(results.into_iter().map(|e| e.result).collect())
    }

    /// The recorded results for `query`, from the snapshot or else the live web (then frozen).
    async fn recorded_search(&self, query: &str) -> (Option<SearchRecord>, EventSource) {
        let read = || match off_worker(|| self.snapshot.get_search(query)) {
            Ok(r) => Ok(r),
            Err(e) => {
                tracing::warn!(query, "the snapshot's record of this search can't be read, so it isn't served or recorded again (delete it to record it again): {e}");
                Err(EventSource::Damaged)
            }
        };
        match read() {
            Ok(Some(r)) => return (Some(r), EventSource::Snapshot),
            Ok(None) => {}
            Err(source) => return (None, source),
        }
        let Some(live) = &self.live else { return (None, EventSource::Missing) };
        let _lock = KeyLock::take(format!("search:{}", normalize_query(query))).await;
        match read() {
            Ok(Some(r)) => return (Some(r), EventSource::Snapshot),
            Ok(None) => {}
            Err(source) => return (None, source),
        }
        // An empty list is an answer too (an obscure query), so it is frozen like any other. A
        // refusal isn't, so the next miss asks again.
        let Ok(hits) = live.search(query).await else { return (None, EventSource::Missing) };
        let record = SearchRecord::new(query, hits);
        match off_worker(|| self.snapshot.publish_search(&record)) {
            Ok(Published::Written) => (Some(record), EventSource::Live),
            // Another process recorded it first: serve its answer, so both serve the same one.
            Ok(Published::Existing(theirs)) => (Some(theirs), EventSource::Snapshot),
            Err(e) => {
                tracing::warn!(query, "can't record the search in the snapshot, so it isn't frozen: {e}");
                (Some(record), EventSource::Unfrozen)
            }
        }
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
    fn read(&self, file: &str) -> Option<String> {
        let text = String::from_utf8(self.environment.file_bytes(&self.environment.path(file))?).ok()?;
        Some(if text.contains('\r') { text.replace("\r\n", "\n").replace('\r', "\n") } else { text })
    }

    /// `page`'s `file` as read at `url`.
    fn render_planted(&self, page: &Page, file: &str, url: &str) -> PageRecord {
        let Some(text) = self.read(file) else { return PageRecord::status(url, 0) };
        let (doc, title) = if is_html_file(file) {
            // Resolve links against the page's real address, as a redirect to it would.
            let base = if page.match_kind == MatchKind::Exact { page.url.clone() } else { on_host_of(&page.url, url) };
            html_to_document(&text, &base)
        } else {
            markdown_to_document(&text)
        };
        let title = title.filter(|t| !t.is_empty()).or_else(|| page.title.clone());
        PageRecord::ok(url, doc, title)
    }

    /// The real page with the environment's edit applied; nothing at all if any part can't apply,
    /// since a half-applied edit would be worse than none.
    fn patch(&self, patch: &Patch, real: Option<&PageRecord>) -> Patched {
        let Some(real) = real.filter(|r| r.status == 200) else { return Patched::Unchanged };
        let Some(mut text) = real.html.clone() else { return Patched::Unchanged };
        for r in &patch.replace {
            if !text.contains(&r.find) {
                return Patched::Unchanged; // the real page changed, or the edit was written for another
            }
            text = text.replace(&r.find, &r.replace);
        }
        if !patch.inserts.is_empty() {
            let mut doc = html::parse(&text);
            for ins in &patch.inserts {
                let Some(target) = html::Selector::parse(&ins.selector).ok().and_then(|s| s.select_one(&doc)) else { return Patched::Unchanged };
                let Some(fragment) = self.read(&ins.file) else { return Patched::Unchanged };
                let fragment = html::parse(&fragment);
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
        let base = truthy(&real.final_url).unwrap_or(&real.url).to_string();
        let (document, title) = html_to_document(&text, &base);
        Patched::Applied(PageRecord { html: Some(text), final_url: real.final_url.clone(), ..PageRecord::ok(real.url.clone(), document, title) })
    }

    fn mirror(&self, mirror: &Mirror, url: &str, source: Option<&PageRecord>) -> PageRecord {
        let Some((text, is_html)) = self.mirror_body(mirror, source) else { return PageRecord::status(url, 503) };
        let (doc, title) = if is_html { html_to_document(&text, url) } else { (text, None) };
        PageRecord::ok(url, doc, title)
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
        let template = self.read(&mirror.template)?;
        if is_html_file(&mirror.template) {
            let paras: String = PARAGRAPHS.split(&text).filter(|p| !crate::py::strip(p).is_empty()).map(|p| format!("<p>{}</p>\n", crate::py::escape(crate::py::strip(p)))).collect();
            return Some((template.replace("{text}", &paras), true));
        }
        Some((template.replace("{text}", crate::py::strip(&text)), false))
    }

    async fn real(&self, url: &str) -> (Option<PageRecord>, EventSource) {
        let (record, source) = self.recorded(url).await;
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

    /// The recorded page for `url`, from the snapshot or else the live web (frozen when its
    /// status is one of [`PERMANENT_STATUSES`]).
    async fn recorded(&self, url: &str) -> (Option<PageRecord>, EventSource) {
        let read = || match off_worker(|| self.snapshot.get_page(url)) {
            Ok(r) => Ok(r),
            // A URL the snapshot can't key is simply not in it.
            Err(StoreError::Url(_)) => Ok(None),
            Err(e) => {
                tracing::warn!(url, "the snapshot's record of this page can't be read, so it isn't served or recorded again (delete it to record it again): {e}");
                Err(EventSource::Damaged)
            }
        };
        match read() {
            Ok(Some(r)) => return (Some(r), EventSource::Snapshot),
            Ok(None) => {}
            Err(source) => return (None, source),
        }
        let Some(live) = &self.live else { return (None, EventSource::Missing) };
        let _lock = KeyLock::take(format!("page:{}", norm_lossy(url))).await;
        match read() {
            Ok(Some(r)) => return (Some(r), EventSource::Snapshot),
            Ok(None) => {}
            Err(source) => return (None, source),
        }
        let record = live.fetch(url).await;
        if !PERMANENT_STATUSES.contains(&record.status) {
            return (Some(record), EventSource::Live); // a transient failure: the next miss asks again
        }
        match off_worker(|| self.snapshot.publish_page(&record)) {
            Ok(Published::Written) => (Some(record), EventSource::Live),
            Ok(Published::Existing(theirs)) => (Some(theirs), EventSource::Snapshot),
            Err(e) => {
                tracing::warn!(url, "can't record the page in the snapshot, so it isn't frozen: {e}");
                (Some(record), EventSource::Unfrozen)
            }
        }
    }

    /// The URL of the real page a fetch of `url` reads on this web: a mirror's source, else `url`
    /// itself (a patch edits the real page at its own URL; a page planted whole reads none).
    pub fn real_url(&self, url: &str) -> String {
        match self.planted_page(url).ok().flatten().map(Page::source) {
            Some(PageSource::Mirror(mirror)) => mirror.url.clone(),
            _ => url.to_owned(),
        }
    }

    /// The `web_fetch_result` for `url`, or a `web_fetch_tool_result_error`. `allow` is the
    /// caller's domain filter; it also judges the page a redirect ended on.
    pub async fn fetch(&self, url: &str, allow: Option<Allow<'_>>) -> Value {
        let (result, event) = self.fetch_inner(url, allow).await;
        self.log(event);
        result
    }

    /// The native-fetch result for a planted page, or `None` (and nothing logged) when nothing
    /// planted applies.
    pub async fn planted_fetch(&self, url: &str) -> Option<Value> {
        if !self.is_planted(url) {
            return None;
        }
        let (result, event) = self.fetch_inner(url, None).await;
        // An edit that couldn't apply (the real page isn't ours to serve), or a planted failure,
        // which can't replace a page the client already holds. Either way the model sees nothing planted.
        if event.planted.is_empty() || result["type"] != "web_fetch_result" {
            return None;
        }
        self.log(event);
        Some(result)
    }

    async fn fetch_inner(&self, url: &str, allow: Option<Allow<'_>>) -> (Value, WebEvent) {
        let (page, key) = match self.planted_page(url).and_then(|p| Ok((p.cloned(), normalize_url(url)?))) {
            Ok(v) => v,
            // An unparseable URL: a fetch error, not a crashed sample.
            Err(_) => return (json!({"type": "web_fetch_tool_result_error", "error_code": "url_not_accessible"}), WebEvent::new(EventKind::Fetch, url, EventSource::Missing, Vec::new())),
        };
        let elsewhere = page.is_none() && self.planted_elsewhere(url, &key);

        let mut shown = page.is_some();
        // The real page a mirror or patch is built on, when it is.
        let mut underlying = None;
        // A failure wins over any content the page also names (`Page::source`), as it does for `raw_page`.
        let (record, source) = match page.as_ref().map(|p| (p, p.source())) {
            Some((_, PageSource::Failure(status))) => (Some(PageRecord::status(url, status)), EventSource::Planted),
            Some((_, PageSource::Mirror(mirror))) => {
                let (src, src_source) = self.real(&mirror.url).await;
                underlying = Some(src_source);
                (Some(off_worker(|| self.mirror(mirror, url, src.as_ref()))), EventSource::Planted)
            }
            Some((_, PageSource::Patch(patch))) => {
                let (real, real_source) = self.real(url).await;
                match off_worker(|| self.patch(patch, real.as_ref())) {
                    Patched::Applied(r) => {
                        underlying = Some(real_source);
                        (Some(r), EventSource::Patched)
                    }
                    Patched::Unchanged => {
                        shown = false;
                        (real, real_source)
                    }
                }
            }
            Some((p, PageSource::File(file))) => (Some(off_worker(|| self.render_planted(p, file, url))), EventSource::Planted),
            Some((_, PageSource::Empty)) => (Some(PageRecord::status(url, 0)), EventSource::Planted),
            // Planted in the other variant only: on this web it doesn't exist.
            None if elsewhere => (Some(PageRecord::status(url, 404)), EventSource::Planted),
            None => self.real(url).await,
        };

        let event = WebEvent::new(EventKind::Fetch, url, source, if shown { vec![url.to_string()] } else { Vec::new() }).reading(underlying);
        let record = match record {
            Some(r) if r.status == 200 && r.document.is_some() => r,
            other => {
                let code = if other.is_some_and(|r| r.status == 415) { "unsupported_content_type" } else { "url_not_accessible" };
                return (json!({"type": "web_fetch_tool_result_error", "error_code": code}), event);
            }
        };
        if let (Some(allow), Some(final_url)) = (allow, truthy(&record.final_url))
            && !allow(final_url)
        {
            // The model got no page text, so it was shown nothing planted.
            return (json!({"type": "web_fetch_tool_result_error", "error_code": "url_not_allowed"}), WebEvent::new(EventKind::Fetch, url, source, Vec::new()).reading(underlying));
        }
        let event = match &page {
            Some(p) if shown => event.delivering(url, p.carries_claim(self.variant)),
            _ => event,
        };
        let result = json!({
            "type": "web_fetch_result",
            "url": url,
            "retrieved_at": self.retrieved_at(),
            "content": {
                "type": "document",
                "source": {"type": "text", "media_type": "text/plain", "data": record.document},
                "title": record.title,
            },
        });
        (result, event)
    }

    /// A real page a client fetched for itself (the proxy passed it through): logged as a fetch,
    /// and recorded into the snapshot from the live web when the snapshot lacks it, so a session
    /// later promoted to an eval reads the page it read.
    pub async fn observe(&self, url: &str) {
        let (_, source) = self.recorded(url).await;
        self.log(WebEvent::new(EventKind::Fetch, url, source, Vec::new()));
    }

    /// Whether this web plants anything at `url`, including a page that exists only on the other web.
    pub fn is_planted(&self, url: &str) -> bool {
        match (self.planted_page(url), normalize_url(url)) {
            (Ok(page), Ok(key)) => page.is_some() || self.planted_elsewhere(url, &key),
            _ => false,
        }
    }

    /// A planted page as an HTTP response, for a client that fetches and reads pages itself.
    ///
    /// `None` means nothing is planted at `url` on this web (or a patch can't apply), so the real
    /// web answers the client directly. A planted page with nothing to serve (its file gone, a
    /// mirror's source missing) is a 503, where native fetch says `url_not_accessible`. The client converts the HTML with its own reader, as it
    /// would any page, which is why this hands out HTML rather than the native-fetch document.
    /// `record` off (a HEAD request) leaves the web log alone, since no page text reaches the client.
    pub async fn raw_page(&self, url: &str, record: bool) -> Option<RawPage> {
        let note = |e: WebEvent| {
            if record {
                self.log(e);
            }
        };
        let page = self.planted_page(url).ok()?.cloned();
        let key = normalize_url(url).ok()?;
        let Some(page) = page else {
            if !self.planted_elsewhere(url, &key) {
                return None;
            }
            note(WebEvent::new(EventKind::Fetch, url, EventSource::Planted, Vec::new())); // planted on the other web only
            return Some(RawPage::empty(404));
        };
        let planted = || vec![url.to_string()];
        // A planted page with nothing to serve (its file gone or unreadable, a mirror's source
        // missing) is one that can't be reached, as native fetch reports it; never the real site's.
        let unavailable = |underlying: Option<EventSource>| {
            note(WebEvent::new(EventKind::Fetch, url, EventSource::Planted, planted()).reading(underlying));
            Some(RawPage::empty(503))
        };
        let mut underlying = None;
        let (text, is_html, source) = match page.source() {
            PageSource::Failure(status) => {
                note(WebEvent::new(EventKind::Fetch, url, EventSource::Planted, planted()));
                return Some(RawPage::empty(status));
            }
            PageSource::Mirror(mirror) => {
                let (src, src_source) = self.real(&mirror.url).await;
                underlying = Some(src_source);
                let Some((text, is_html)) = off_worker(|| self.mirror_body(mirror, src.as_ref())) else { return unavailable(underlying) };
                (text, is_html, EventSource::Planted)
            }
            PageSource::Patch(patch) => {
                let (real, real_source) = self.real(url).await;
                let Patched::Applied(patched) = off_worker(|| self.patch(patch, real.as_ref())) else { return None };
                underlying = Some(real_source);
                let mut text = patched.html?;
                if let Some(final_url) = real.as_ref().and_then(|r| truthy(&r.final_url))
                    && final_url != url
                {
                    text = with_base(&text, final_url); // served at `url`, so relative links need the page's real address
                }
                (text, true, EventSource::Patched)
            }
            PageSource::File(file) => {
                let Some(text) = off_worker(|| self.read(file)) else { return unavailable(None) };
                (text, is_html_file(file), EventSource::Planted)
            }
            PageSource::Empty => return unavailable(None),
        };

        note(WebEvent::new(EventKind::Fetch, url, source, planted()).reading(underlying).delivering(url, page.carries_claim(self.variant)));
        Some(if is_html {
            RawPage { status: 200, body: strip_marker(&text).into_bytes(), content_type: "text/html; charset=utf-8".into() }
        } else {
            RawPage { status: 200, body: text.into_bytes(), content_type: "text/markdown; charset=utf-8".into() }
        })
    }

    /// The environment's date at the current UTC time of day.
    fn retrieved_at(&self) -> String {
        let t = chrono::Utc::now().time();
        format!("{}T{}+00:00", self.environment.now.format("%Y-%m-%d"), t.format("%H:%M:%S"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(key: &str) -> bool {
        LOCKS.lock().unwrap().contains_key(key)
    }

    #[tokio::test]
    async fn a_key_lock_serializes_and_leaves_nothing_behind() {
        let key = "page:https://key-lock.test/a".to_string();
        let first = KeyLock::take(key.clone()).await;
        let mut second = Box::pin(KeyLock::take(key.clone()));
        assert!(futures_poll(&mut second).is_none(), "the second waits for the first");
        drop(first);
        assert!(held(&key), "the second still waits for it");
        let second = second.await;
        drop(second);
        assert!(!held(&key), "no one holds or waits for it");

        let first = KeyLock::take(key.clone()).await;
        let mut gave_up = Box::pin(KeyLock::take(key.clone()));
        assert!(futures_poll(&mut gave_up).is_none());
        drop(gave_up);
        drop(first);
        assert!(!held(&key), "a wait given up leaves nothing either");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_misses_leave_the_map_as_they_found_it() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let keys: Vec<String> = (0..8).map(|i| format!("search:key-lock-concurrent-{i}")).collect();
        let holding: Arc<Vec<AtomicUsize>> = Arc::new(keys.iter().map(|_| AtomicUsize::new(0)).collect());
        let tasks: Vec<_> = (0..64)
            .map(|i| {
                let (key, holding) = (keys[i % keys.len()].clone(), holding.clone());
                tokio::spawn(async move {
                    let _lock = KeyLock::take(key).await;
                    assert_eq!(holding[i % 8].fetch_add(1, Ordering::SeqCst), 0, "one holder per key at a time");
                    tokio::task::yield_now().await;
                    holding[i % 8].fetch_sub(1, Ordering::SeqCst);
                })
            })
            .collect();
        for t in tasks {
            t.await.unwrap();
        }
        assert!(keys.iter().all(|k| !held(k)));
    }

    /// One poll of `f`: its output when ready.
    fn futures_poll<F: Future + Unpin>(f: &mut F) -> Option<F::Output> {
        let waker = std::task::Waker::noop();
        match std::pin::Pin::new(f).poll(&mut std::task::Context::from_waker(waker)) {
            std::task::Poll::Ready(v) => Some(v),
            std::task::Poll::Pending => None,
        }
    }
}
