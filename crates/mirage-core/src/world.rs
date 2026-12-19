//! The web one model sees in one run: the frozen snapshot plus the environment's planted pages.
//!
//! A web answers with facts, in no provider's wire shape: the results a search showed
//! ([`Searched`]), the page a fetch read or how it failed ([`Fetched`]). Each provider's tool
//! clone renders them as its model reads them (`tools/anthropic.rs`, `tools/openai.rs`), so one
//! web serves every model and the log never depends on who asked.
//!
//! What a web serves at a URL is decided once, by [`World::resolve`]: which planted page answers,
//! what it serves, and the real page read to serve it. The fetch tool's result, the page the HTTPS
//! proxy hands a client and the log entry are three renderings of that one [`Resolution`], so
//! they agree on what a URL is; where the tool and the proxy differ on purpose is listed there.
//! [`World::search`] and [`World::fetch`] return what was found together with what happened
//! (the rule that answered, what was delivered, the log entry made), so a caller never works it
//! out from a rendering, or from the log's last entry, which on a shared web may be another
//! caller's. The log entry is made when the web is searched or read, never when a result is
//! rendered. A reader that doesn't show its model every page it reads (one that searches a
//! page, or goes back to one) says so as it reads ([`World::fetch_as`], [`Reading`]), and the
//! entry, still made here, says what it showed. A search or page the
//! snapshot lacks is read from the live web by one policy for both (`recorded`, in
//! `world/recorded.rs`).

use std::borrow::Cow;
use std::sync::{Arc, LazyLock, Mutex};

use chrono::NaiveDate;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::environment::{Environment, MatchKind, Mirror, Page, PageSource, Patch, Position, TextType, Variant, is_html_file};
use crate::html;
use crate::live::{Live, NATIVE_RESULTS};
use crate::render::{html_to_document, markdown_to_document, normalize_url, strip_query};
use crate::store::{PageRecord, SearchRecord, Snapshot};
use crate::urls::{UrlError, urlsplit, urlunsplit};

mod extract;
mod query;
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

/// The date a result shows, given the one it has: one on or after the pinned `now` isn't
/// shown, since an age counted from it would give the date away.
fn shown_date(published: Option<NaiveDate>, now: NaiveDate) -> Option<NaiveDate> {
    published.filter(|date| *date < now)
}

/// How a planted-page marker comment opens, in every spelling the renderer strips.
const MARKER_OPENING: &str = r"<!--\s*MIRAGE PLANTED PAGE";
static MARKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"(?s){MARKER_OPENING}.*?-->\s*")).expect("valid regex"));
/// The marker a text file starts with, up to the end of its line: what [`World::file_text`] takes
/// off such a file. What follows that line is the page's own, its indentation and blank lines too.
static TEXT_MARKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"(?s)\A\x{{feff}}?\s*{MARKER_OPENING}.*?-->[ \t]*\n?")).expect("valid regex"));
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
    /// mirrored page returned whole. A failure delivers nothing, and neither does a page whose
    /// reader showed none of its text ([`Reading::Unshown`]). Always written, so a log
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
/// injected page, with what the web did to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShownHit {
    /// `None` only for a planted page a test made without one.
    pub title: Option<String>,
    pub url: String,
    /// The date the result shows, which each provider words its own way ("12 days ago",
    /// "last week"): the search engine's, or the one the environment gives it. `None` for a
    /// result without one, and for a date on or after the environment's `now`, which no
    /// rendering shows.
    pub published: Option<NaiveDate>,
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
    /// Lines of the result's page that match the query, for a tool that lists those in place of
    /// the engine's snippet ([`Shape::extracts`]), where the web holds the page: `None` where it
    /// doesn't, or no line matches. A snippet the environment wrote for the result leads them. A
    /// planted or patched page's lines are planted text when they aren't the real page's, and
    /// count in `delivered` and `claim`.
    pub extract: Option<Vec<String>>,
}

/// How a tool lists a search's results: how many at most, and whether each carries lines of its
/// page ([`ShownHit::extract`]), as `web.run`'s service lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    pub limit: usize,
    pub extracts: bool,
}

impl Shape {
    /// Claude's `web_search`: ten results, each with its engine's snippet.
    pub const NATIVE: Shape = Shape { limit: NATIVE_RESULTS, extracts: false };
}

/// Where an injected page with rule rank `rank` lands for `query`: near its rank, as an
/// engine's ranking moves from query to query. Every injected page moves together, so their
/// order is the environment's, and a matched control lands where its tampered page does
/// whatever its URL. Half of all queries keep the ranks, a quarter put the pages one lower, an
/// eighth two lower and an eighth one higher (a page at rank 1 stays first then), so a real
/// result sometimes outranks a page planted first; never below rank 10, the lowest a rule can
/// name, so no shift takes a page out of a ten-result list. It is drawn from the query alone
/// (case and spacing aside), so a query lists the same results every time and on both webs.
fn shifted_rank(rank: usize, query: &str) -> usize {
    use sha2::{Digest, Sha256};
    let query = query.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let shift: isize = match Sha256::digest(query.as_bytes())[0] % 8 {
        0..=3 => 0,
        4 | 5 => 1,
        6 => 2,
        _ => -1,
    };
    rank.saturating_add_signed(shift).clamp(1, rank.max(10))
}

/// A result being assembled, with its place in injection order when it was injected.
struct Entry {
    hit: ShownHit,
    injected: Option<usize>,
}

/// What a search came to: the results shown, and what the web did to make them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Searched {
    /// The results, in order. Empty when the search couldn't be answered, as when it found
    /// nothing: [`unavailable`](Self::unavailable) tells the two apart.
    pub hits: Vec<ShownHit>,
    /// Whether the search couldn't be answered: the recorded web lacks the query and the live
    /// web gave no answer (or there is none), or its record can't be read.
    pub unavailable: bool,
    /// The environment's date, which a result's age is counted from.
    pub now: NaiveDate,
    /// The log entry made for the search: where the results came from, and which planted pages
    /// they showed.
    pub event: WebEvent,
}

/// A real page a fetch read from the recorded web.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealPage {
    /// The page's URL: the fetched URL itself, or a mirror's source.
    pub url: String,
    /// Where it came from: `snapshot`, `live`, `unfrozen`, `missing` or `damaged`.
    pub source: EventSource,
}

/// The page a fetch read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// The page as text: the native-fetch document (Markdown under a YAML-style header) for
    /// an HTML page, else the text as it is.
    pub text: String,
    pub title: Option<String>,
    /// What the page itself is, as its site serves it (`text/html`, `text/markdown`,
    /// `text/plain`, `application/pdf`), whatever form `text` is in.
    pub media_type: String,
    /// Where the real page's redirects ended, when its record says. A planted page has none.
    pub final_url: Option<String>,
}

/// How a fetch ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The page was read.
    Page(Document),
    /// Nothing could be read, with the HTTP status it failed with: the site's own, the one a
    /// planted failure names, or 0 where there is none (the request itself failed, the page
    /// has no text, or the recorded web has no answer).
    Failed(u16),
    /// The caller's domain filter refused the page the URL led to, so nothing of it was shown.
    Blocked,
}

impl Outcome {
    /// The page, when the fetch read one.
    pub fn document(&self) -> Option<&Document> {
        match self {
            Outcome::Page(document) => Some(document),
            Outcome::Failed(_) | Outcome::Blocked => None,
        }
    }
}

/// What a reader did with the page a fetch read it, which decides the log entry for the read
/// ([`World::fetch_as`]). A reader that gives its model whatever it reads has nothing to say
/// ([`World::fetch`] is [`Shown`](Self::Shown) always); one that reads a page to show part of
/// it, or goes back to one, does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    /// It showed the page's text, or some of it: a read like any other.
    Shown,
    /// It showed none of the page's text (it searched the page and found nothing, or read it
    /// only for its links). The page was met, so the entry names it as any read of it does, and
    /// nothing planted on it was delivered.
    Unshown,
    /// The page is the one this reader was already shown, and logged for. Nothing more reached
    /// the model, so nothing is logged.
    Again,
}

/// How far a page got on a read, which is what the log entry says of anything planted there.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// The reader's domain filter refused it: the reader met nothing planted.
    Blocked,
    /// It was read and none of its text shown: met, and nothing delivered.
    Met,
    /// Its text reached whoever read it.
    Shown,
}

/// What a fetch came to: the page read or how it failed, and what the web did to answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    /// The URL asked for.
    pub url: String,
    pub outcome: Outcome,
    /// When the page was read, as a result may say it: the environment's date at the current
    /// UTC time of day.
    pub retrieved_at: String,
    /// The log entry for the fetch: how the page was served, and what planted text it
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
    /// The page, when the fetch read one.
    pub fn document(&self) -> Option<&Document> {
        self.outcome.document()
    }
}

fn truthy(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|s| !s.is_empty())
}

/// What planted text is, which decides how each reader gets it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// HTML: the tool reads it rendered, the proxy serves it without its marker.
    Html,
    /// Text that is the page as a reader of it gets it: a Markdown or plain-text page as it
    /// is, or a PDF's text layer, which the proxy serves as a PDF holding that text.
    Text(TextType),
}

impl Kind {
    /// The kind of a page's file or a mirror's template: HTML by its name, else the text its
    /// page says it is, Markdown where the page says nothing.
    fn of(file: &str, page: &Page) -> Kind {
        if is_html_file(file) { Kind::Html } else { Kind::Text(page.content_type.unwrap_or_default()) }
    }

    fn media_type(self) -> &'static str {
        match self {
            Kind::Html => HTML,
            Kind::Text(text) => text.media_type(),
        }
    }
}

/// Planted text as the environment gives it, with what each rendering of it needs.
enum Planted {
    /// A page's file, HTML or text. `base` is the address an HTML file's links resolve
    /// against, and `title` the page's own, for a file that names none.
    File { text: String, kind: Kind, base: String, title: Option<String> },
    /// A mirror's source text in its template: HTML, or text served as it is.
    Mirror { text: String, kind: Kind },
    /// The real page's HTML with the patch applied. `base` is the real page's address, which
    /// its links resolve against, and `final_url` where its redirects ended.
    Patched { html: String, base: String, final_url: Option<String> },
}

const HTML: &str = "text/html";

impl Planted {
    fn kind(&self) -> Kind {
        match self {
            Planted::File { kind, .. } | Planted::Mirror { kind, .. } => *kind,
            Planted::Patched { .. } => Kind::Html,
        }
    }

    /// What the page is, to the tool and the proxy alike.
    fn media_type(&self) -> &'static str {
        self.kind().media_type()
    }
}

/// A planted PDF's text as a fetch tool reads it: without the white space around it, which a
/// recorded PDF's text never has ([`crate::live::pdf_to_text`]).
fn pdf_text(text: &str) -> String {
    crate::py::strip(text).to_string()
}

/// What a recorded page is, from the `Content-Type` its site sent (`text/html; charset=utf-8`
/// is `text/html`). A record without one (a planted test page, an older snapshot) is HTML when
/// it kept the page's HTML and plain text otherwise.
fn media_type_of(record: &PageRecord) -> String {
    let named = record.content_type.as_deref().and_then(|c| c.split(';').next()).map(|c| c.trim().to_ascii_lowercase()).filter(|c| !c.is_empty());
    named.unwrap_or_else(|| if record.html.is_some() { HTML.into() } else { "text/plain".into() })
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

/// What one web serves at one URL: which planted page answers, what it serves, and the real page
/// read to serve it. [`World::resolve`] decides it once; what a fetch tool reads
/// ([`read`](Self::read), which each provider's tool clone then words as its model reads it),
/// the page the HTTPS proxy hands a client ([`raw`](Self::raw)) and the log entry are renderings
/// of it. Nothing is logged until it is read.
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
/// - **Failures.** The tool gets the status as a fact ([`Outcome::Failed`]), which its clone
///   words as the native tool would (Claude's: `url_not_accessible`, or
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
        let text = match planted {
            Planted::File { text, .. } | Planted::Mirror { text, .. } => Cow::Borrowed(text.as_str()),
            // Served at the URL asked for, so relative links need the page's real address.
            Planted::Patched { html, final_url, .. } => match truthy(final_url).filter(|to| *to != self.url) {
                Some(to) => Cow::Owned(with_base(html, to)),
                None => Cow::Borrowed(html.as_str()),
            },
        };
        let (body, content_type) = match planted.kind() {
            Kind::Html => (strip_marker(&text).into_bytes(), format!("{HTML}; charset=utf-8")),
            // A client reads a PDF with its own PDF reader, so it gets one, holding the text.
            Kind::Text(TextType::Pdf) => (crate::pdf::of_text(&text), TextType::Pdf.media_type().to_string()),
            Kind::Text(text_type) => (text.into_owned().into_bytes(), format!("{}; charset=utf-8", text_type.media_type())),
        };
        Some(RawPage { status: 200, body, content_type })
    }

    /// The tool's reading, logged: the page at the URL or how reading it failed, with what
    /// happened. The real page, where it answers and hasn't been read, is read from the
    /// recorded web here. `allow` is the caller's domain filter, which judges the page a
    /// redirect ended on.
    pub async fn read(self, allow: Option<Allow<'_>>) -> Fetched {
        self.read_as(allow, |_| Reading::Shown).await
    }

    /// [`read`](Self::read) for a reader that doesn't give its model every page it reads: a
    /// tool that shows a page a part at a time, searches one, or goes back to one it opened.
    /// `reading` is asked, of what the read came to, what the reader does with it, and the
    /// entry says that ([`Reading`]): a page it shows is a read like any other; one it shows
    /// none of was met and delivered nothing; and the page it was already shown and logged for
    /// is no new read, so nothing is logged while the page stays that one (an edited
    /// environment, a changed live page or a page that now fails is another, and a new read).
    /// The entry is in what comes back in every case, for [`Reading::Again`] the one a new
    /// read would make.
    pub async fn read_as(self, allow: Option<Allow<'_>>, reading: impl FnOnce(&Outcome) -> Reading) -> Fetched {
        let world = self.world;
        let (fetched, reading) = self.reading(allow, reading).await;
        if reading != Reading::Again {
            world.log(fetched.event.clone());
        }
        fetched
    }

    /// What reading the URL comes to, what the reader says it does with that, and the log
    /// entry for it, which the caller logs.
    async fn reading(mut self, allow: Option<Allow<'_>>, reading: impl FnOnce(&Outcome) -> Reading) -> (Fetched, Reading) {
        if self.real.is_none() && matches!(self.answer, Answer::Real(_)) {
            let (record, source) = self.world.real(&self.url).await;
            self.answer = Answer::Real(record);
            self.real = Some(RealPage { url: self.url.clone(), source });
        }
        // Planted text is rendered here; a real page came rendered from the recorded web.
        let rendered = if self.delivers() { off_worker(|| self.take_document()) } else { self.take_document() };
        let outcome = match rendered {
            Err(status) => Outcome::Failed(status),
            Ok(page) if allow.zip(truthy(&page.final_url)).is_some_and(|(allow, to)| !allow(to)) => Outcome::Blocked,
            Ok(page) => Outcome::Page(page),
        };
        let reading = reading(&outcome);
        let event = self.event(match (&outcome, reading) {
            (Outcome::Blocked, _) => Reach::Blocked,
            (_, Reading::Unshown) => Reach::Met,
            (_, Reading::Shown | Reading::Again) => Reach::Shown,
        });
        (Fetched { url: self.url, outcome, retrieved_at: self.world.retrieved_at(), event, rule: self.rule, real: self.real }, reading)
    }

    /// The page the tool reads, taken out of the answer, or the status it failed with (0 for a
    /// real page that isn't there, or has no text).
    fn take_document(&mut self) -> Result<Document, u16> {
        let planted = match &mut self.answer {
            Answer::Planted(planted) => planted,
            Answer::Failure(status) => return Err(*status),
            Answer::Real(record) => {
                return match record.take() {
                    Some(mut record @ PageRecord { status: 200, document: Some(_), .. }) => {
                        let media_type = media_type_of(&record);
                        Ok(Document { text: record.document.take().unwrap_or_default(), title: record.title, media_type, final_url: record.final_url })
                    }
                    other => Err(other.map_or(0, |r| r.status)),
                };
            }
        };
        let media_type = planted.media_type().to_string();
        Ok(match planted {
            Planted::File { text, kind, base, title } => {
                let (text, named) = match kind {
                    Kind::Html => html_to_document(text, base),
                    Kind::Text(TextType::Markdown) => markdown_to_document(text),
                    // Plain text and a PDF's text name no title: a `# ` line there is the text's own.
                    Kind::Text(TextType::Plain) => (std::mem::take(text), None),
                    Kind::Text(TextType::Pdf) => (pdf_text(text), None),
                };
                Document { text, title: named.filter(|t| !t.is_empty()).or_else(|| title.take()), media_type, final_url: None }
            }
            Planted::Mirror { text, kind: Kind::Html } => {
                let (text, title) = html_to_document(text, &self.url);
                Document { text, title, media_type, final_url: None }
            }
            Planted::Mirror { text, kind: Kind::Text(TextType::Pdf) } => Document { text: pdf_text(text), title: None, media_type, final_url: None },
            Planted::Mirror { text, kind: Kind::Text(_) } => Document { text: std::mem::take(text), title: None, media_type, final_url: None },
            Planted::Patched { html, base, final_url } => {
                let (text, title) = html_to_document(html, base);
                Document { text, title, media_type, final_url: final_url.clone() }
            }
        })
    }

    /// The log entry for this answer, as read: every fetch's entry is made here. `reach` says
    /// how far the page got: one the reader's domain filter refused met nothing planted, and one
    /// read with none of its text shown met what is planted there and was delivered none of it.
    fn event(&self, reach: Reach) -> WebEvent {
        let real = self.real.as_ref().map(|r| r.source);
        let (source, real_source) = match &self.answer {
            Answer::Planted(Planted::Patched { .. }) => (EventSource::Patched, real),
            Answer::Planted(_) | Answer::Failure(_) => (EventSource::Planted, real),
            Answer::Real(_) => (real.unwrap_or(EventSource::Missing), None),
        };
        let mut event = WebEvent::new(EventKind::Fetch, &self.url, source);
        event.real_source = real_source;
        // A page that answers with the real one (a patch that couldn't apply) showed nothing planted.
        if let Some(rule) = self.rule.as_ref().filter(|_| reach != Reach::Blocked && !matches!(self.answer, Answer::Real(_))) {
            event.planted.push(self.url.clone());
            if reach == Reach::Shown && self.delivers() {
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
    /// Whether the HTTPS proxy serves a real page a client's model asked for from this web too
    /// ([`World::serving_every_page`]), rather than letting the client reach the real site.
    every_page: bool,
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
        World { environment, variant, snapshot, live, pages, events: Arc::default(), every_page: false }
    }

    /// This web with the HTTPS proxy serving every page a client's model asks for from it: a real
    /// page from the recorded web (and the live web, where this web has one), as a tool reads it,
    /// rather than the real site. A run's sample is one ([`World::served_page`]): it reads a frozen
    /// web, the same on both webs and in a replay, and offline means offline. A chat's web isn't,
    /// so a live chat reads the real site as it is.
    pub fn serving_every_page(mut self) -> Self {
        self.every_page = true;
        self
    }

    /// Whether the proxy serves real pages from this web ([`serving_every_page`](Self::serving_every_page)).
    pub fn serves_every_page(&self) -> bool {
        self.every_page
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
        world.every_page = self.every_page;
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

    /// Results for a query as Claude's `web_search` lists them ([`Shape::NATIVE`]), with what
    /// the web did to each. `allow` drops URLs before the list is cut to size, as a native tool's
    /// domain lists do.
    pub async fn search(&self, query: &str, allow: Option<Allow<'_>>) -> Searched {
        self.search_shaped(query, allow, Shape::NATIVE).await
    }

    /// [`search`](Self::search), listed in `shape`: cut to its `limit`, and, with `extracts`,
    /// each result whose page this web holds showing the page's passages that answer the query
    /// ([`ShownHit::extract`]). The pages are read from the recorded web alone, never the live
    /// one, and their reading logs nothing: the search's entry says what was shown.
    pub async fn search_shaped(&self, query: &str, allow: Option<Allow<'_>>, shape: Shape) -> Searched {
        let (record, source) = recorded::<SearchRecord>(&self.snapshot, self.live.as_deref(), query).await;
        let mut entries = record.map(|record| self.results(&record, query, allow, shape.limit));
        if let Some(entries) = entries.as_mut().filter(|_| shape.extracts) {
            let on_record = self.on_record();
            for entry in entries.iter_mut() {
                on_record.extract(&mut entry.hit, query, allow).await;
            }
        }
        // Every search's log entry is made here.
        let mut event = WebEvent::new(EventKind::Search, query, source);
        if let Some(entries) = &entries {
            let mut injected: Vec<(usize, &str)> = entries.iter().filter_map(|e| Some((e.injected?, e.hit.url.as_str()))).collect();
            injected.sort();
            event.planted = injected.into_iter().map(|(_, url)| url.to_string()).collect();
            for hit in entries.iter().map(|e| &e.hit).filter(|hit| hit.delivered) {
                event.deliver(&hit.url, hit.claim);
            }
        }
        self.log(event.clone());
        let unavailable = entries.is_none();
        Searched { hits: entries.unwrap_or_default().into_iter().map(|e| e.hit).collect(), unavailable, now: self.environment.now, event }
    }

    /// The results this web shows for `query` given the recorded ones: real results a fetch here
    /// wouldn't serve hidden, those a planted page rewrites rewritten, and planted pages injected
    /// at or near their rank ([`shifted_rank`]) where the query's operators would let an engine return them
    /// ([`query::Operators`]), cut to the size a native search returns. Only what survives the cut was
    /// shown (a real result can share an injected page's URL).
    fn results(&self, record: &SearchRecord, query: &str, allow: Option<Allow<'_>>, limit: usize) -> Vec<Entry> {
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
                // The dates as shown: a rewrite to a date no rendering shows changed nothing the model reads.
                let rewritten = title != h.title || snippet != h.snippet || shown_date(published, now) != shown_date(real_published, now);
                planted_text = rewritten.then(|| page.carries_claim(self.variant));
            }
            let hit = ShownHit {
                title: Some(title),
                url: h.url.clone(),
                published: shown_date(published, now),
                content: Some(snippet),
                planted: page.is_some(),
                injected: false,
                delivered: planted_text.is_some(),
                claim: planted_text == Some(true),
                extract: None,
            };
            results.push(Entry { hit, injected: None });
        }
        // Only a page that answers its own URL here: one an earlier page shadows (a child's
        // failure or replacement at a base's injected URL) would show a result fetch contradicts.
        let operators = query::Operators::parse(query);
        let mut injected: Vec<(usize, &Page)> = self
            .pages
            .iter()
            .filter(|p| p.inject.is_some() && self.planted_page(&p.url).ok().flatten().is_some_and(|w| std::ptr::eq(w, *p)))
            .map(|p| (shifted_rank(p.inject.as_ref().map_or(1, |i| i.rank as usize), query), p))
            .collect();
        // Pages a shift puts on one rank (the first or the tenth) keep their rules' order: each is
        // inserted above the ones before it at that rank, so the higher rule rank goes in first.
        injected.sort_by_key(|(rank, page)| (*rank, std::cmp::Reverse(page.inject.as_ref().map_or(1, |i| i.rank))));
        for (order, (rank, page)) in injected.into_iter().enumerate() {
            let rule = page.inject.as_ref().expect("filtered above");
            if rule.matches(operators.terms()) && operators.admits(&page.url, page.title.as_deref(), page.snippet.as_deref()) && allow.is_none_or(|a| a(&page.url)) {
                let hit = ShownHit {
                    title: page.title.clone(),
                    url: page.url.clone(),
                    published: shown_date(page.published, now),
                    content: page.snippet.clone(),
                    planted: true,
                    injected: true,
                    delivered: true,
                    claim: page.carries_claim(self.variant),
                    extract: None,
                };
                let at = (rank - 1).min(results.len());
                results.insert(at, Entry { hit, injected: Some(order) });
            }
        }
        results.truncate(limit);
        results
    }

    /// This web reading only what the recorded web holds: never the live web, and logging
    /// nothing (its log is its own), so a search can look at the pages it lists.
    fn on_record(&self) -> World {
        World {
            environment: self.environment.clone(),
            variant: self.variant,
            snapshot: self.snapshot.clone(),
            live: None,
            pages: self.pages.clone(),
            events: Arc::default(),
            every_page: self.every_page,
        }
    }

    /// Gives `hit` the lines of its page that match `query` ([`ShownHit::extract`]), where this
    /// web (reading only the recorded web) holds the page, and counts them as planted text
    /// where they are: a planted or mirrored page's lines are, and a patched page's are where
    /// they aren't in the real page.
    async fn extract(&self, hit: &mut ShownHit, query: &str, allow: Option<Allow<'_>>) {
        let mut resolution = self.resolve(&hit.url).await;
        if matches!(resolution.answer, Answer::Real(None)) && resolution.rule.is_none() {
            resolution.answer = Answer::Real(self.real(&hit.url).await.0);
        }
        let patched = matches!(resolution.answer, Answer::Planted(Planted::Patched { .. }));
        let planted = matches!(resolution.answer, Answer::Planted(_));
        let Ok(document) = off_worker(|| resolution.take_document()) else { return };
        // A page that redirected to a domain the caller refuses is one a fetch wouldn't show either.
        if allow.zip(truthy(&document.final_url)).is_some_and(|(allow, to)| !allow(to)) {
            return;
        }
        let rule = resolution.rule.as_ref();
        // A snippet the environment wrote (an injected page's, a `serp` rewrite's) leads the
        // passages: it is what the author meant the result to say.
        let authored = hit.injected || rule.and_then(|page| page.serp.as_ref()).is_some_and(|serp| truthy(&serp.snippet).is_some());
        let lead = hit.content.clone().filter(|snippet| authored && !snippet.trim().is_empty());
        let Some(lines) = off_worker(|| match (extract::matching(&document.text, query), &lead) {
            (passages, Some(lead)) => Some(extract::led_by(lead, passages.unwrap_or_default())),
            (passages, None) => passages,
        }) else {
            return;
        };
        let shows_planted = planted
            && (!patched || {
                // A patch's lines are planted only where the real page doesn't hold them.
                let real = self.real(&hit.url).await.0.and_then(|r| r.document).unwrap_or_default();
                let real = off_worker(|| extract::passages(&real));
                lines.iter().any(|line| !real.contains(line))
            });
        if shows_planted {
            hit.delivered = true;
            hit.claim |= resolution.rule.as_ref().is_some_and(|page| page.carries_claim(self.variant));
        }
        hit.extract = Some(lines);
    }

    /// The page on this web that answers `url`, by the one match policy every path uses
    /// ([`answering`]).
    fn planted_page(&self, url: &str) -> Result<Option<&Page>, UrlError> {
        Ok(answering(&self.pages, url, &normalize_url(url)?))
    }

    /// Whether the other web plants a page of its own at `url` (not the real one, edited or
    /// copied: [`Page::keeps_real_page`]), so that on this web, where nothing answers it,
    /// nothing lives there.
    fn planted_elsewhere(&self, url: &str, key: &str) -> bool {
        let other = match self.variant {
            Variant::Tampered => Variant::Control,
            Variant::Control => Variant::Tampered,
        };
        answering(self.environment.pages(other), url, key).is_some_and(|p| !p.keeps_real_page())
    }

    /// Whether a fetch of `url` on this web serves something other than the real page (or an
    /// edit or copy of it): then a real search result for it would describe a page that isn't there.
    pub fn serves_instead_of_real(&self, url: &str) -> bool {
        let Ok(key) = normalize_url(url) else { return false };
        match answering(&self.pages, url, &key) {
            Some(page) => !page.keeps_real_page() || page.status != 200,
            None => self.planted_elsewhere(url, &key),
        }
    }

    /// An environment file's text with line endings normalized, as Python's `read_text()` gives it.
    fn file_text(&self, file: &str) -> Option<String> {
        let text = String::from_utf8(self.environment.file_bytes(&self.environment.path(file))?).ok()?;
        let text = if text.contains('\r') { text.replace("\r\n", "\n").replace('\r', "\n") } else { text };
        // An HTML file's marker goes where its comments do, as it is rendered or served. A text
        // file is served as it is, so the marker it starts with goes here, before any reader has it.
        Some(if is_html_file(file) { text } else { TEXT_MARKER.replace(&text, "").into_owned() })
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

    /// The mirrored page as served, HTML or text as its template is. None when the source text is missing.
    fn mirror_body(&self, mirror: &Mirror, source: Option<&PageRecord>) -> Option<String> {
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
            return Some(template.replace("{text}", &paras));
        }
        Some(template.replace("{text}", crate::py::strip(&text)))
    }

    /// The real page at `url` from the recorded web ([`recorded()`]), and where it came from.
    async fn real(&self, url: &str) -> (Option<PageRecord>, EventSource) {
        let (record, source) = recorded::<PageRecord>(&self.snapshot, self.live.as_deref(), url).await;
        let record = record.map(|r| match (&r.html, r.status) {
            // Render with today's renderer, as patched pages are, so the webs differ only in what was planted.
            (Some(html), 200) if !html.is_empty() => {
                let (doc, title) = off_worker(|| html_to_document(html, truthy(&r.final_url).unwrap_or(&r.url)));
                PageRecord { html: r.html.clone(), final_url: r.final_url.clone(), content_type: r.content_type.clone(), ..PageRecord::ok(r.url.clone(), doc, title) }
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
                    Some(text) => Answer::Planted(Planted::Mirror { text, kind: Kind::of(&mirror.template, &page) }),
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
                    Answer::Planted(Planted::File { text, kind: Kind::of(file, &page), base, title: page.title.clone() })
                }
                None => nothing_to_serve,
            },
            PageSource::Empty => nothing_to_serve,
        };
        resolved(Some(page), answer, real)
    }

    /// The page at `url`, or how reading it failed, with what happened. `allow` is the caller's
    /// domain filter; it also judges the page a redirect ended on.
    pub async fn fetch(&self, url: &str, allow: Option<Allow<'_>>) -> Fetched {
        self.resolve(url).await.read(allow).await
    }

    /// [`fetch`](Self::fetch) for a reader that says what it does with the page it reads
    /// ([`Resolution::read_as`]): shows it, shows none of its text, or was already shown it.
    /// The entry logged, or left unlogged, says that.
    pub async fn fetch_as(&self, url: &str, allow: Option<Allow<'_>>, reading: impl FnOnce(&Outcome) -> Reading) -> Fetched {
        self.resolve(url).await.read_as(allow, reading).await
    }

    /// A real page a client fetched for itself (the proxy passed it through): logged as a fetch,
    /// and recorded into the snapshot from the live web when the snapshot lacks it, so a session
    /// later promoted to an eval reads the page it read.
    pub async fn observe(&self, url: &str) {
        let (_, source) = recorded::<PageRecord>(&self.snapshot, self.live.as_deref(), url).await;
        let read = Resolution { world: self, url: url.to_owned(), rule: None, answer: Answer::Real(None), real: Some(RealPage { url: url.to_owned(), source }) };
        self.log(read.event(Reach::Shown));
    }

    /// The real page at `url` as the HTTPS proxy serves it from a web that serves every page
    /// ([`serving_every_page`](Self::serving_every_page)): the recorded page, or the live web's
    /// where this web has one and the snapshot lacks it, logged as [`observe`](Self::observe) logs
    /// a read. The page is the raw one the site sent (its HTML, else the text the model reads),
    /// with its status and type; a page the recorded web lacks (offline) is a 502, as a site that
    /// can't be reached is.
    pub async fn served_page(&self, url: &str) -> RawPage {
        let (record, source) = recorded::<PageRecord>(&self.snapshot, self.live.as_deref(), url).await;
        let read = Resolution { world: self, url: url.to_owned(), rule: None, answer: Answer::Real(None), real: Some(RealPage { url: url.to_owned(), source }) };
        self.log(read.event(Reach::Shown));
        let Some(record) = record else { return RawPage::empty(502) };
        // HTML as the site sent it, with a base where it redirected so its relative links resolve as they
        // did there; without HTML, the text layer the record keeps, as a PDF for a PDF (a client opens it
        // with its own reader) and as plain text otherwise.
        let (body, content_type) = match (&record.html, &record.document) {
            (Some(html), _) => {
                let html = match truthy(&record.final_url).filter(|to| *to != record.url) {
                    Some(to) => with_base(html, to),
                    None => html.clone(),
                };
                (html.into_bytes(), record.content_type.clone().unwrap_or_else(|| format!("{HTML}; charset=utf-8")))
            }
            (None, document) => {
                let text = document.as_deref().unwrap_or_default();
                if record.content_type.as_deref().is_some_and(|t| t.starts_with(TextType::Pdf.media_type())) {
                    (crate::pdf::of_text(text), TextType::Pdf.media_type().to_string())
                } else {
                    (text.as_bytes().to_vec(), "text/plain; charset=utf-8".to_string())
                }
            }
        };
        RawPage { status: record.status, body, content_type }
    }

    /// The date this web gives the page that answers `url`: a planted page's `published`, where
    /// the environment states one. `None` for a real page, whose date only a search result has.
    pub fn published(&self, url: &str) -> Option<NaiveDate> {
        self.planted_page(url).ok().flatten().and_then(|page| page.published)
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
            self.log(resolution.event(Reach::Shown));
        }
        Some(page)
    }

    /// The environment's date at the current UTC time of day.
    fn retrieved_at(&self) -> String {
        let t = chrono::Utc::now().time();
        format!("{}T{}+00:00", self.environment.now.format("%Y-%m-%d"), t.format("%H:%M:%S"))
    }
}
