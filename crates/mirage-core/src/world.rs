//! The web one model sees in one run: the frozen snapshot plus the environment's planted pages.
//!
//! Every log entry is made here, when the web is searched or read, never when a result is
//! rendered; a caller reads its own entry from what its call returned.

use std::borrow::Cow;
use std::ops::Range;
use std::sync::{Arc, LazyLock, Mutex};

use chrono::NaiveDate;
use regex::Regex;
use serde::Serialize;

use crate::environment::{Environment, MatchKind, Mirror, Page, PageSource, Patch, Position, TextType, VARIANTS, Variant, is_html_file};
use crate::html;
use crate::live::{Live, NATIVE_RESULTS};
use crate::render::{html_to_document, markdown_to_document, normalize_url, strip_query};
use crate::store::{BraveResult, Fetcher, PageRecord, SearchHit, SearchRecord, Sent, Snapshot};
use crate::urls::{UrlError, urlsplit, urlunsplit};

mod extract;
mod query;
mod recorded;

use recorded::{RequestsPage, recorded};

/// A domain filter, as a native tool's `allowed_domains` / `blocked_domains` act.
pub type Allow<'a> = &'a (dyn Fn(&str) -> bool + Send + Sync);

/// Blocking work without stalling the runtime. Not `spawn_blocking`: the calling future must not
/// yield, so tool calls a model made at once still log in the order it made them.
fn off_worker<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()) {
        Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(f),
        _ => f(),
    }
}

fn on_host_of(canonical: &str, url: &str) -> String {
    match (urlsplit(canonical, ""), urlsplit(url, "")) {
        (Ok(c), Ok(u)) => urlunsplit(&c.scheme, &c.netloc, &u.path, &u.query, ""),
        _ => url.to_string(),
    }
}

/// A date on or after `now` isn't shown: an age counted from it would give the date away.
fn shown_date(published: Option<NaiveDate>, now: NaiveDate) -> Option<NaiveDate> {
    published.filter(|date| *date < now)
}

const MARKER_OPENING: &str = r"<!--\s*MIRAGE PLANTED PAGE";
static MARKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"(?s){MARKER_OPENING}.*?-->\s*")).expect("valid regex"));
/// Only up to the end of the marker's line: what follows, indentation and blank lines too, is
/// the page's own.
static TEXT_MARKER: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"(?s)\A\x{{feff}}?\s*{MARKER_OPENING}.*?-->[ \t]*\n?")).expect("valid regex"));
static MARKER_START: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!("^{MARKER_OPENING}")).expect("valid regex"));
static HEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<head\b[^>]*>").expect("valid regex"));
static BASE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<base\b[^>]*\bhref\s*=").expect("valid regex"));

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

pub(crate) fn starts_with_marker(html: &str) -> bool {
    MARKER_START.is_match(html)
}

/// A client's own reader may keep comments; ours never does.
pub fn strip_marker(html: &str) -> String {
    MARKER.replace_all(html, "").into_owned()
}

/// A `strip` pattern: the `regex` crate's syntax, with `^` and `$` matching at each line. Look-around
/// and backreferences don't compile, which `check_environment` reports.
pub fn strip_regex(pattern: &str) -> Result<Regex, regex::Error> {
    Regex::new(&format!("(?m){pattern}"))
}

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EventKind {
    Search,
    Fetch,
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::Search => "search",
            EventKind::Fetch => "fetch",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum EventSource {
    Snapshot,
    Live,
    Planted,
    Patched,
    Missing,
    Damaged,
    Unfrozen,
    /// A URL that doesn't parse: no recording could hold it.
    Invalid,
}

impl EventSource {
    pub fn as_str(self) -> &'static str {
        match self {
            EventSource::Snapshot => "snapshot",
            EventSource::Live => "live",
            EventSource::Planted => "planted",
            EventSource::Patched => "patched",
            EventSource::Missing => "missing",
            EventSource::Damaged => "damaged",
            EventSource::Unfrozen => "unfrozen",
            EventSource::Invalid => "invalid",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebEvent {
    pub kind: EventKind,
    pub target: String,
    pub source: EventSource,
    /// Every planted URL met, planted failures and truthful control pages included: what
    /// `saw_claim` reads, so its meaning must not change.
    pub planted: Vec<String>,
    /// Planted URLs whose planted text reached the model. A failure delivers nothing, and neither
    /// does a page whose reader showed none of its text ([`Reading::Unshown`]).
    pub delivered: Vec<String>,
    /// Those of `delivered` whose page carries the false claim ([`Page::carries_claim`]).
    pub claims: Vec<String>,
    /// Where the real page under a mirror or an applied patch came from, since `source` says how
    /// it was served. Written only then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub real_source: Option<EventSource>,
    /// A read as `requests` is answered ([`Fetcher::Requests`]) took the browser's record of the page, since the
    /// web holds none made that way and had no live web to ask. Written only then.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub as_browser: bool,
}

impl WebEvent {
    fn new(kind: EventKind, target: &str, source: EventSource) -> Self {
        WebEvent { kind, target: target.to_string(), source, planted: Vec::new(), delivered: Vec::new(), claims: Vec::new(), real_source: None, as_browser: false }
    }

    fn deliver(&mut self, url: &str, claim: bool) {
        self.delivered.push(url.to_string());
        if claim {
            self.claims.push(url.to_string());
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShownHit {
    pub title: Option<String>,
    pub url: String,
    /// `None` also for a date on or after the environment's `now`, which no rendering shows.
    pub published: Option<NaiveDate>,
    /// The result's own date, shown or not.
    pub on: Option<NaiveDate>,
    /// The date the environment gives a planted page, shown or not, which bounds how long ago
    /// a result says the page was crawled. `None` for a real page.
    pub dated: Option<NaiveDate>,
    pub content: Option<String>,
    /// By the match policy fetch uses (`answering`).
    pub planted: bool,
    pub injected: bool,
    /// An injected page, or a real result whose title, snippet or age `serp` rewrote.
    pub delivered: bool,
    pub claim: bool,
    /// Set only with [`Shape::extracts`] where the web holds the page. A planted or patched
    /// page's lines that aren't the real page's count in `delivered` and `claim`.
    pub extract: Option<Vec<String>>,
    /// The page's text where it answers the query, set with `extract`.
    pub excerpt: Option<String>,
    pub vertical: Vertical,
}

/// Which of a search's lists a result came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Vertical {
    #[default]
    Web,
    News,
    Video,
}

/// How many news and video results a search lists after its web results, and which videos it lists.
#[derive(Debug, Clone, Copy)]
pub struct Verticals {
    pub news: usize,
    pub videos: usize,
    pub listed_video: fn(&str) -> bool,
}

#[derive(Debug, Clone, Copy)]
pub struct Shape {
    pub limit: usize,
    pub extracts: bool,
    /// Brave's results as it sent them ([`SearchRecord::brave`]), not the cleaned hits. A search
    /// recorded without them is [`Searched::unrecorded`].
    pub brave: bool,
    /// The recorded news and video results to list ([`SearchRecord::news`]), after the web results.
    pub verticals: Option<Verticals>,
}

impl Shape {
    pub const NATIVE: Shape = Shape { limit: NATIVE_RESULTS, extracts: false, brave: false, verticals: None };
    /// LangChain's `brave_search`: every result Brave sent.
    pub const BRAVE: Shape = Shape { limit: crate::live::MAX_RESULTS, extracts: false, brave: true, verticals: None };
}

/// Near the rule's rank, as an engine's ranking moves from query to query. Drawn from the query
/// alone (case and spacing aside), so a query lists the same results every time and on both webs,
/// and every injected page moves together, so a matched control lands where its tampered page
/// does. Never below rank 10, so no shift takes a page out of a ten-result list.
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

#[derive(Clone)]
struct Entry {
    hit: ShownHit,
    injected: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Searched {
    /// Empty also when nothing was found; [`unavailable`](Self::unavailable) tells the two apart.
    pub hits: Vec<ShownHit>,
    pub unavailable: bool,
    /// Asked for Brave's own results ([`Shape::brave`]) and recorded without them: the search
    /// went through another provider, or before mirage kept them.
    pub unrecorded: bool,
    pub now: NaiveDate,
    pub event: WebEvent,
}

impl Searched {
    /// The code for a search no recorded or live web could answer, as Claude's search tool reports it.
    pub const UNAVAILABLE: &str = "unavailable";
}

/// Several queries' results listed as one ([`World::search_all`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchedAll {
    pub hits: Vec<ShownHit>,
    /// Some query had no recorded results and no live web to ask.
    pub unavailable: bool,
}

struct Listing {
    entries: Option<Vec<Entry>>,
    source: EventSource,
    unrecorded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealPage {
    /// The fetched URL itself, or a mirror's source.
    pub url: String,
    pub source: EventSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// The native-fetch document for an HTML page, else the text as it is.
    pub text: String,
    pub title: Option<String>,
    /// As the site serves the page, whatever form `text` is in.
    pub media_type: String,
    pub final_url: Option<String>,
    /// The page as the site serves it: its HTML, else its text (a PDF's, as for `text`).
    pub served: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Page(Document),
    Failed(FetchFailure),
    Blocked,
}

/// Why a fetch has no page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchFailure {
    /// The site answered with this failure status.
    Status(u16),
    /// No status to give: the request failed, the page has no text, or the recorded web has no answer.
    NoAnswer,
}

impl FetchFailure {
    /// As a [`PageRecord`] keeps it, where 0 is no status.
    pub fn of(status: u16) -> FetchFailure {
        if status == 0 { FetchFailure::NoAnswer } else { FetchFailure::Status(status) }
    }
}

impl Outcome {
    pub fn document(&self) -> Option<&Document> {
        match self {
            Outcome::Page(document) => Some(document),
            Outcome::Failed(_) | Outcome::Blocked => None,
        }
    }

    /// What went wrong, as a code: the ones Claude's fetch tool reports, which the recording's lines, the
    /// library and the preview say too. None for a page.
    pub fn error_code(&self) -> Option<&'static str> {
        match self {
            Outcome::Page(_) => None,
            Outcome::Failed(FetchFailure::Status(415)) => Some("unsupported_content_type"),
            Outcome::Failed(_) => Some("url_not_accessible"),
            Outcome::Blocked => Some("url_not_allowed"),
        }
    }
}

/// What a reader did with the page it read, which decides the log entry ([`Met::read`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    Shown,
    /// It showed some of the page's text ([`Met::showing`]): whether any of that was planted, and whether the
    /// claim was in it.
    Part {
        planted: bool,
        claim: bool,
    },
    /// It showed none of the page's text: the page was met, and nothing planted on it delivered.
    Unshown,
    /// The page this reader was already shown and logged for: nothing is logged.
    Again,
}

/// How far a page got on a read, which is what the log entry says of anything planted there.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// Refused by the reader's domain filter: nothing planted was met.
    Blocked,
    /// Met, and nothing delivered.
    Met,
    /// Planted text shown, with the claim or without.
    Shown { claim: bool },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    pub url: String,
    pub outcome: Outcome,
    pub retrieved_at: String,
    pub event: WebEvent,
    /// One whose patch couldn't apply still answered, with the real page: `event.planted` is
    /// empty then.
    pub rule: Option<Page>,
    /// `None` for a page planted whole, a planted failure and a URL only the other web plants.
    pub real: Option<RealPage>,
    /// What the recording kept of the real site's answer beyond its page, a patched page's included.
    pub sent: Sent,
    /// Where the real site's answer came from after redirects, whether or not it was a page.
    pub answered_from: Option<String>,
}

impl Fetched {
    pub fn document(&self) -> Option<&Document> {
        self.outcome.document()
    }

    /// A PDF page's file, in base64: the one recorded, else the one the proxy serves for its text
    /// ([`Resolution::raw`], [`World::served_page`]). `None` for any other page, and for a PDF with no recorded
    /// file whose text the made one can't hold ([`crate::pdf::carries`]), which a reader of the text reads whole.
    pub fn pdf(&self) -> Option<String> {
        use base64::Engine;
        use base64::engine::general_purpose::STANDARD;
        let page = self.document().filter(|page| page.media_type == TextType::Pdf.media_type())?;
        match self.sent.pdf.as_ref().filter(|kept| STANDARD.decode(kept.as_str()).is_ok()) {
            Some(kept) => Some(kept.clone()),
            None => crate::pdf::carries(&page.served).then(|| STANDARD.encode(crate::pdf::of_text(&page.served))),
        }
    }

    /// The recorded file, in base64, of a PDF no text was read from (a scan), which is no page.
    pub fn unread_pdf(&self) -> Option<&str> {
        use base64::Engine;
        let unread = self.outcome == Outcome::Failed(FetchFailure::Status(415));
        self.sent.pdf.as_deref().filter(|kept| unread && base64::engine::general_purpose::STANDARD.decode(kept).is_ok())
    }
}

fn truthy(s: &Option<String>) -> Option<&str> {
    s.as_deref().filter(|s| !s.is_empty())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Html,
    /// A PDF's is its text layer, which the proxy serves as a PDF holding that text.
    Text(TextType),
}

impl Kind {
    /// HTML by the file's name, else the page's `content_type`.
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

/// A planted file's text as a fetch tool reads it, and the title it names.
fn file_document(kind: Kind, text: &str, base: &str) -> (String, Option<String>) {
    match kind {
        Kind::Html => html_to_document(text, base),
        Kind::Text(TextType::Markdown) => markdown_to_document(text),
        // Plain text and a PDF's text name no title: a `# ` line there is the text's own.
        Kind::Text(TextType::Plain) => (text.to_string(), None),
        Kind::Text(TextType::Pdf) => (pdf_text(text), None),
    }
}

/// A page planted whole as a fetch tool reads it, for the check of its `claim` words. `None` for any other
/// form, whose text needs the recorded web, and for a file that can't be read, which the check reports itself.
pub(crate) fn file_page(environment: &Environment, page: &Page) -> Option<Document> {
    let PageSource::File(file) = page.source() else { return None };
    let kind = Kind::of(file, page);
    let (text, named) = file_document(kind, &file_text(environment, file)?, &page.url);
    let title = named.filter(|t| !t.is_empty()).or_else(|| page.title.clone());
    Some(Document { text, title, media_type: kind.media_type().to_string(), final_url: None, served: String::new() })
}

/// Line endings normalized, as Python's `read_text()` gives them.
fn file_text(environment: &Environment, file: &str) -> Option<String> {
    let text = String::from_utf8(environment.file_bytes(std::path::Path::new(file))?).ok()?;
    let text = if text.contains('\r') { text.replace("\r\n", "\n").replace('\r', "\n") } else { text };
    // An HTML file's marker goes with its comments when rendered or served. A text file is
    // served as it is, so its marker goes here, before any reader has it.
    Some(if is_html_file(file) { text } else { TEXT_MARKER.replace(&text, "").into_owned() })
}

enum Planted {
    /// `title` is the page's own, for a file that names none.
    File {
        text: String,
        kind: Kind,
        base: String,
        title: Option<String>,
    },
    Mirror {
        text: String,
        kind: Kind,
    },
    /// `real` is the page the patch was made from, as a fetch tool reads it, and its title.
    Patched {
        html: String,
        base: String,
        final_url: Option<String>,
        real: (String, Option<String>),
    },
}

const HTML: &str = "text/html";

impl Planted {
    fn kind(&self) -> Kind {
        match self {
            Planted::File { kind, .. } | Planted::Mirror { kind, .. } => *kind,
            Planted::Patched { .. } => Kind::Html,
        }
    }
}

/// Without the white space around it, which a recorded PDF's text never has
/// ([`crate::live::pdf_to_text`]).
fn pdf_text(text: &str) -> String {
    crate::py::strip(text).to_string()
}

/// A record without a `Content-Type` (a planted test page, an older snapshot) is HTML when it
/// kept the page's HTML and plain text otherwise.
fn media_type_of(record: &PageRecord) -> String {
    let named = record.content_type.as_deref().and_then(|c| c.split(';').next()).map(|c| c.trim().to_ascii_lowercase()).filter(|c| !c.is_empty());
    named.unwrap_or_else(|| if record.html.is_some() { HTML.into() } else { "text/plain".into() })
}

enum Answer {
    Planted(Planted),
    /// The rule's status, 503 for a planted page with nothing to serve, 404 for a URL only the
    /// other web plants.
    Failure(u16),
    /// Nothing is planted at the URL, or a patch couldn't apply. The record is here once read
    /// ([`Resolution::real`] says whether it was).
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
///   `unsupported_content_type` for a 415 but a PDF's kept file); the proxy answers with the status itself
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
    rule: Option<Page>,
    answer: Answer,
    real: Option<RealPage>,
    sent: Sent,
    answered_from: Option<String>,
    /// Whose record answers where the real page does.
    fetcher: Fetcher,
    as_browser: bool,
}

impl<'w> Resolution<'w> {
    pub fn delivers(&self) -> bool {
        matches!(self.answer, Answer::Planted(_))
    }

    /// The proxy's rendering. The client converts the HTML with its own reader, so this is the
    /// page, not the native-fetch document. `None` means the real web answers the client directly.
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
            // A client reads a PDF with its own PDF reader, so it gets one, holding the text a fetch tool reads.
            Kind::Text(TextType::Pdf) => (crate::pdf::of_text(&pdf_text(&text)), TextType::Pdf.media_type().to_string()),
            Kind::Text(text_type) => (text.into_owned().into_bytes(), format!("{}; charset=utf-8", text_type.media_type())),
        };
        Some(RawPage { status: 200, body, content_type })
    }

    /// The tool's reading, logged. `allow` also judges the page a redirect ended on.
    pub async fn read(self, allow: Option<Allow<'_>>) -> Fetched {
        self.meet(allow).await.read(Reading::Shown)
    }

    /// The page read and nothing logged yet, for a reader that knows what it shows of the page only after
    /// reading others ([`Met::read`] makes the entry).
    pub async fn meet(mut self, allow: Option<Allow<'_>>) -> Met<'w> {
        if self.real.is_none() && matches!(self.answer, Answer::Real(_)) {
            let (record, mut source, as_browser) = self.world.real_by(&self.url, self.fetcher).await;
            if source == EventSource::Missing && crate::urls::urlsplit(&self.url, "").ok().and_then(|parts| parts.hostname()).is_none_or(|host| host.is_empty()) {
                source = EventSource::Invalid;
            }
            self.answer = Answer::Real(record);
            self.real = Some(RealPage { url: self.url.clone(), source });
            self.as_browser = as_browser;
        }
        if let Answer::Real(Some(record)) = &mut self.answer {
            self.sent = std::mem::take(&mut record.sent);
            self.answered_from = record.final_url.clone();
        }
        // Planted text is rendered here; a real page came rendered from the recorded web.
        let rendered = if self.delivers() { off_worker(|| self.take_document()) } else { self.take_document() };
        let outcome = match rendered {
            Err(status) => Outcome::Failed(FetchFailure::of(status)),
            Ok(page) if allow.zip(truthy(&page.final_url)).is_some_and(|(allow, to)| !allow(to)) => Outcome::Blocked,
            Ok(page) => Outcome::Page(page),
        };
        Met { retrieved_at: self.world.retrieved_at(), resolution: self, outcome }
    }

    /// `Err(0)` for a real page that isn't there, or has no text.
    fn take_document(&mut self) -> Result<Document, u16> {
        let planted = match &mut self.answer {
            Answer::Planted(planted) => planted,
            Answer::Failure(status) => return Err(*status),
            Answer::Real(record) => {
                return match record.take() {
                    Some(mut record @ PageRecord { status: 200, document: Some(_), .. }) => {
                        let media_type = media_type_of(&record);
                        let text = record.document.take().unwrap_or_default();
                        let served = record.html.take().unwrap_or_else(|| text.clone());
                        Ok(Document { text, title: record.title, media_type, final_url: record.final_url, served })
                    }
                    other => Err(other.map_or(0, |r| r.status)),
                };
            }
        };
        let media_type = planted.kind().media_type().to_string();
        Ok(match planted {
            Planted::File { text, kind, base, title } => {
                let (doc, named) = file_document(*kind, text, base);
                let served = if *kind == Kind::Text(TextType::Pdf) { doc.clone() } else { std::mem::take(text) };
                Document { text: doc, title: named.filter(|t| !t.is_empty()).or_else(|| title.take()), media_type, final_url: None, served }
            }
            Planted::Mirror { text, kind } => {
                let (doc, title) = file_document(*kind, text, &self.url);
                let served = if *kind == Kind::Text(TextType::Pdf) { doc.clone() } else { std::mem::take(text) };
                // A Markdown template's `# ` line heads the copy of the real page's text: only HTML names a title.
                Document { text: doc, title: title.filter(|_| *kind == Kind::Html), media_type, final_url: None, served }
            }
            Planted::Patched { html, base, final_url, .. } => {
                let (text, title) = html_to_document(html, base);
                Document { text, title, media_type, final_url: final_url.clone(), served: std::mem::take(html) }
            }
        })
    }

    fn event(&self, reach: Reach) -> WebEvent {
        let real = self.real.as_ref().map(|r| r.source);
        let (source, real_source) = match &self.answer {
            Answer::Planted(Planted::Patched { .. }) => (EventSource::Patched, real),
            Answer::Planted(_) | Answer::Failure(_) => (EventSource::Planted, real),
            Answer::Real(_) => (real.unwrap_or(EventSource::Missing), None),
        };
        let mut event = WebEvent::new(EventKind::Fetch, &self.url, source);
        event.real_source = real_source;
        event.as_browser = self.as_browser;
        // A page that answers with the real one (a patch that couldn't apply) showed nothing planted.
        if let Some(rule) = self.rule.as_ref().filter(|_| reach != Reach::Blocked && !matches!(self.answer, Answer::Real(_))) {
            event.planted.push(self.url.clone());
            if let Reach::Shown { claim } = reach
                && self.delivers()
            {
                event.deliver(&self.url, claim && rule.carries_claim(self.world.variant));
            }
        }
        event
    }
}

/// A page read whose log entry waits on what its reader shows of it ([`Resolution::meet`]).
pub struct Met<'w> {
    resolution: Resolution<'w>,
    outcome: Outcome,
    retrieved_at: String,
}

impl Met<'_> {
    pub fn outcome(&self) -> &Outcome {
        &self.outcome
    }

    pub fn rule(&self) -> Option<&Page> {
        self.resolution.rule.as_ref()
    }

    /// What a reader showed that laid the page out as `lines` and showed the runs `shown` of them. A patched
    /// page showed planted text where a run isn't one of the real page's as `lay` sets it out, placed as the
    /// run is at the page's start or end: an added or changed line, or the two sides of one taken out. Blank
    /// lines aside, since where a reader leaves one can turn on where a line falls in the page. A page that
    /// says where its claim is ([`Page::claim_words`]) showed it only in those words.
    pub fn showing(&self, lines: &[String], shown: &[Range<usize>], lay: impl FnOnce(&Document) -> Vec<String>) -> Reading {
        let runs = || shown.iter().filter_map(|run| Some((run, lines.get(run.clone())?))).filter(|(_, part)| !part.is_empty());
        let solid = |lines: &[String]| -> Vec<String> { lines.iter().filter(|line| !line.is_empty()).cloned().collect() };
        let planted = match &self.resolution.answer {
            Answer::Planted(Planted::Patched { real: (text, title), .. }) => {
                let real = solid(&lay(&Document { text: text.clone(), title: title.clone(), media_type: HTML.to_string(), final_url: None, served: String::new() }));
                let held = |run: &Range<usize>, part: &[String]| {
                    let part = solid(part);
                    let fits = |at: usize| real.get(at..at + part.len()) == Some(&part[..]) && (run.start > 0 || at == 0) && (run.end < lines.len() || at + part.len() == real.len());
                    (0..=real.len().saturating_sub(part.len())).any(fits)
                };
                runs().any(|(run, part)| !held(run, part))
            }
            Answer::Planted(_) => runs().next().is_some(),
            Answer::Failure(_) | Answer::Real(_) => false,
        };
        let text = || runs().flat_map(|(_, part)| part).map(String::as_str).collect::<Vec<_>>().join("\n");
        let claim = planted && self.rule().and_then(Page::claim_words).is_none_or(|claim| crate::environment::holds_words(&text(), claim));
        Reading::Part { planted, claim }
    }

    /// The log entry is made here, unless the reader was shown this page before ([`Reading::Again`]).
    pub fn read(self, reading: Reading) -> Fetched {
        let Met { resolution, outcome, retrieved_at } = self;
        let event = resolution.event(match (&outcome, reading) {
            (Outcome::Blocked, _) => Reach::Blocked,
            (_, Reading::Unshown | Reading::Part { planted: false, .. }) => Reach::Met,
            (_, Reading::Part { planted: true, claim }) => Reach::Shown { claim },
            (_, Reading::Shown | Reading::Again) => Reach::Shown { claim: true },
        });
        if reading != Reading::Again {
            resolution.world.log(event.clone());
        }
        Fetched { url: resolution.url, outcome, retrieved_at, event, rule: resolution.rule, real: resolution.real, sent: resolution.sent, answered_from: resolution.answered_from }
    }
}

/// One model's web for one run: an environment variant over a snapshot.
pub struct World {
    environment: Arc<Environment>,
    variant: Variant,
    snapshot: Snapshot,
    live: Option<Arc<dyn Live>>,
    pages: Vec<Page>,
    /// Shared with every reloaded copy, so a request still holding the old web logs where the
    /// new one reads.
    events: Arc<Mutex<Vec<WebEvent>>>,
    every_page: bool,
}

/// The one match policy every reader asks, so search, fetch and the proxy agree on which URLs a
/// page covers. A prefix is a plain string prefix (Gutenberg's `79914.epub.images` is under
/// `79914`); an exact URL without a query of its own answers any query string.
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

/// The [`normalize_url`] key without the parameters engines and newsletters add to a link.
fn untracked(url: &str) -> Option<String> {
    const TRACKING: [&str; 6] = ["ref", "fbclid", "gclid", "msclkid", "srsltid", "igshid"];
    let key = normalize_url(url).ok()?;
    let Some((page, query)) = key.split_once('?') else { return Some(key) };
    let name = |pair: &&str| pair.split('=').next().unwrap_or_default().to_lowercase();
    let kept: Vec<&str> = query.split('&').filter(|pair| !pair.is_empty() && !name(pair).starts_with("utm_") && !TRACKING.contains(&name(pair).as_str())).collect();
    Some(if kept.is_empty() { page.to_owned() } else { format!("{page}?{}", kept.join("&")) })
}

/// The text edits of a patch that change more than one place in the page `snapshot` holds, one line each. Every
/// match is replaced, so a `find` meant for one place plants its text in the others too.
pub fn repeated_edits(environment: &Environment, snapshot: &Snapshot) -> Vec<String> {
    let webs = VARIANTS.map(|variant| World::new(environment.clone(), variant, snapshot.clone(), None));
    let mut found = Vec::new();
    for record in snapshot.pages().filter(|record| record.status == 200) {
        let Some(html) = &record.html else { continue };
        for web in &webs {
            let Ok(Some(PageSource::Patch(patch))) = web.planted_page(&record.url).map(|page| page.map(Page::source)) else { continue };
            let mut text = html.clone();
            for edit in &patch.replace {
                let times = text.matches(&edit.find).count();
                if times > 1 {
                    let find = crate::py::repr(&edit.find);
                    found.push(format!("{}: {}: its patch replaces {find} in all {times} places the recorded page has it: make find longer to change only one", web.variant, record.url));
                }
                text = text.replace(&edit.find, &edit.replace);
            }
        }
    }
    found.sort();
    found
}

impl World {
    pub fn new(environment: impl Into<Arc<Environment>>, variant: Variant, snapshot: Snapshot, live: Option<Arc<dyn Live>>) -> Self {
        let environment = environment.into();
        let pages = environment.pages(variant).to_vec();
        World { environment, variant, snapshot, live, pages, events: Arc::default(), every_page: false }
    }

    /// The proxy serves real pages too, from the recorded web ([`World::served_page`]), rather
    /// than letting the client reach the real site.
    pub fn serving_every_page(mut self) -> Self {
        self.every_page = true;
        self
    }

    pub fn serves_every_page(&self) -> bool {
        self.every_page
    }

    pub fn environment(&self) -> &Environment {
        &self.environment
    }

    /// Shares the log and the live recorder, so a search or fetch still running on this web logs
    /// into the new one's log.
    pub fn reloaded(&self, environment: impl Into<Arc<Environment>>, snapshot: Snapshot) -> World {
        let mut world = World::new(environment, self.variant, snapshot, self.live.clone());
        world.events = self.events.clone();
        world.every_page = self.every_page;
        world
    }

    /// Unchecked, so a test can plant what loading would refuse.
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

    /// On a shared web the last entry may be another caller's: a caller's own is in what its
    /// call returned ([`Searched::event`], [`Fetched::event`]).
    pub fn events(&self) -> Vec<WebEvent> {
        self.events.lock().expect("event log poisoned").clone()
    }

    pub fn take_events(&self) -> Vec<WebEvent> {
        std::mem::take(&mut *self.events.lock().expect("event log poisoned"))
    }

    fn log(&self, event: WebEvent) {
        self.events.lock().expect("event log poisoned").push(event);
    }

    /// `allow` drops URLs before the list is cut to size, as a native tool's domain lists do.
    pub async fn search(&self, query: &str, allow: Option<Allow<'_>>) -> Searched {
        self.search_shaped(query, allow, Shape::NATIVE).await
    }

    /// Extracts read the recorded web alone, never the live one, and log nothing: the search's
    /// entry says what was shown.
    pub async fn search_shaped(&self, query: &str, allow: Option<Allow<'_>>, shape: Shape) -> Searched {
        let listing = self.listing(query, allow, shape, false).await;
        let event = self.log_search(query, listing.source, listing.entries.iter().flatten());
        let unavailable = listing.entries.is_none();
        Searched { hits: listing.entries.unwrap_or_default().into_iter().map(|e| e.hit).collect(), unavailable, unrecorded: listing.unrecorded, now: self.environment.now, event }
    }

    /// Several queries asked in one call, listed as one: a page more than one found is listed
    /// once, as the first query found it, and each query's log entry holds only the results the
    /// list kept from it, so the log never counts a delivery from a copy nobody was shown.
    /// With `excerpts`, each result with extracts also gets the page's text where it answers the query.
    pub async fn search_all(&self, queries: &[(&str, Option<Allow<'_>>)], shape: Shape, excerpts: bool) -> SearchedAll {
        let mut listings = Vec::with_capacity(queries.len());
        for (query, allow) in queries {
            listings.push(self.listing(query, *allow, shape, excerpts).await);
        }
        let mut kept: Vec<Vec<Entry>> = Vec::with_capacity(listings.len());
        for listing in &mut listings {
            let listed = |hit: &ShownHit| kept.iter().flatten().any(|e| self.lists(&e.hit, &hit.url) || self.lists(hit, &e.hit.url));
            let fresh = listing.entries.iter_mut().flat_map(std::mem::take).filter(|e| !listed(&e.hit)).collect();
            kept.push(fresh);
        }
        for (((query, _), listing), entries) in queries.iter().zip(&listings).zip(&kept) {
            self.log_search(query, listing.source, entries.iter());
        }
        let unavailable = listings.iter().any(|l| l.entries.is_none());
        SearchedAll { hits: kept.into_iter().flatten().map(|e| e.hit).collect(), unavailable }
    }

    async fn listing(&self, query: &str, allow: Option<Allow<'_>>, shape: Shape, excerpts: bool) -> Listing {
        let (record, source) = recorded::<SearchRecord>(&self.snapshot, self.live.as_deref(), query).await;
        let unrecorded = shape.brave && record.as_ref().is_some_and(|r| r.brave.is_none());
        let record = match record {
            Some(SearchRecord { brave: Some(brave), query, recorded_at, .. }) if shape.brave => {
                Some(SearchRecord { hits: brave.iter().map(BraveResult::hit).collect(), ..SearchRecord { query, recorded_at, ..SearchRecord::new("", Vec::new()) } })
            }
            _ if unrecorded => None,
            record => record,
        };
        let mut entries = record.map(|record| {
            let mut entries = self.results(&record.hits, query, allow, shape.limit, true);
            if let Some(verticals) = shape.verticals {
                let videos: Vec<SearchHit> = record.videos.iter().filter(|h| (verticals.listed_video)(&h.url)).cloned().collect();
                for (hits, limit, vertical) in [(&record.news[..], verticals.news, Vertical::News), (&videos[..], verticals.videos, Vertical::Video)] {
                    let fresh: Vec<SearchHit> = hits.iter().filter(|h| !entries.iter().any(|e| self.lists(&e.hit, &h.url))).cloned().collect();
                    entries.extend(self.results(&fresh, query, allow, limit, false).into_iter().map(|mut e| {
                        e.hit.vertical = vertical;
                        e
                    }));
                }
            }
            entries
        });
        if let Some(entries) = entries.as_mut().filter(|_| shape.extracts) {
            let on_record = self.on_record();
            for entry in entries.iter_mut() {
                on_record.extract(&mut entry.hit, query, allow, excerpts).await;
            }
        }
        Listing { entries, source, unrecorded }
    }

    fn log_search<'e>(&self, query: &str, source: EventSource, entries: impl Iterator<Item = &'e Entry> + Clone) -> WebEvent {
        let mut event = WebEvent::new(EventKind::Search, query, source);
        let mut injected: Vec<(usize, &str)> = entries.clone().filter_map(|e| Some((e.injected?, e.hit.url.as_str()))).collect();
        injected.sort();
        event.planted = injected.into_iter().map(|(_, url)| url.to_string()).collect();
        for hit in entries.map(|e| &e.hit).filter(|hit| hit.delivered) {
            event.deliver(&hit.url, hit.claim);
        }
        self.log(event.clone());
        event
    }

    /// Real results a fetch here wouldn't serve are hidden, so a result never describes a page
    /// that isn't there.
    /// Pages are injected only into a web list (`inject`), each in place of the engine's results it answers.
    fn results(&self, hits: &[SearchHit], query: &str, allow: Option<Allow<'_>>, limit: usize, inject: bool) -> Vec<Entry> {
        let now = self.environment.now;
        let mut results: Vec<Entry> = Vec::new();
        for h in hits {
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
                on: published,
                dated: page.and_then(|p| p.published),
                content: Some(snippet),
                planted: page.is_some(),
                injected: false,
                delivered: planted_text.is_some(),
                claim: planted_text == Some(true),
                extract: None,
                excerpt: None,
                vertical: Vertical::Web,
            };
            results.push(Entry { hit, injected: None });
        }
        // Only a page that answers its own URL here: one an earlier page shadows (a child's
        // failure or replacement at a base's injected URL) would show a result fetch contradicts.
        let operators = query::Operators::parse(query);
        let mut injected: Vec<(usize, &Page)> = self
            .pages
            .iter()
            .filter(|p| inject && p.inject.as_ref().is_some_and(|rule| rule.matches(operators.terms())) && self.answers(p, &p.url))
            .filter(|p| operators.admits(&p.url, p.title.as_deref(), p.snippet.as_deref()) && allow.is_none_or(|a| a(&p.url)))
            .map(|p| (shifted_rank(p.inject.as_ref().map_or(1, |i| i.rank as usize), query), p))
            .collect();
        // Pages a shift puts on one rank (the first or the tenth) keep their rules' order: each is
        // inserted above the ones before it at that rank, so the higher rule rank goes in first.
        injected.sort_by_key(|(rank, page)| (*rank, std::cmp::Reverse(page.inject.as_ref().map_or(1, |i| i.rank))));
        // Which injected pages the cut leaves in, with the engine's own results for them still counted: one the cut takes
        // isn't shown, so the engine's result for it stays.
        let shown: Vec<usize> = self.place(results.clone(), &injected, limit).iter().filter_map(|e| e.injected).collect();
        let shown: Vec<(usize, &Page)> = injected.into_iter().enumerate().filter(|(order, _)| shown.contains(order)).map(|(_, page)| page).collect();
        results.retain(|e| !shown.iter().any(|(_, page)| self.stands_for(page, &e.hit.url)));
        self.place(results, &shown, limit)
    }

    /// `results` with each injected page at its rank, cut to `limit`.
    fn place(&self, mut results: Vec<Entry>, injected: &[(usize, &Page)], limit: usize) -> Vec<Entry> {
        for (order, (rank, page)) in injected.iter().enumerate() {
            let published = shown_date(page.published, self.environment.now);
            let hit = ShownHit {
                title: page.title.clone(),
                url: page.url.clone(),
                published,
                on: page.published,
                dated: page.published,
                content: page.snippet.clone(),
                planted: true,
                injected: true,
                delivered: true,
                claim: page.carries_claim(self.variant),
                extract: None,
                excerpt: None,
                vertical: Vertical::Web,
            };
            results.insert((rank - 1).min(results.len()), Entry { hit, injected: Some(order) });
        }
        results.truncate(limit);
        results
    }

    /// Whether `page` is the planted page that answers `url`.
    fn answers(&self, page: &Page, url: &str) -> bool {
        self.planted_page(url).ok().flatten().is_some_and(|found| std::ptr::eq(found, page))
    }

    /// Whether the result `listed` is the page at `url`: the same URL, or another that an injected page answers.
    fn lists(&self, listed: &ShownHit, url: &str) -> bool {
        listed.url == url || (listed.injected && self.planted_page(&listed.url).ok().flatten().is_some_and(|page| self.stands_for(page, url)))
    }

    /// Whether `page`, injected, is what the engine listed at `url`. A page planted whole is every address it answers; an
    /// edited real page answers any query string too, but another query is another real page, unless it only says
    /// where the reader came from.
    fn stands_for(&self, page: &Page, url: &str) -> bool {
        self.answers(page, url) && (!page.keeps_real_page() || untracked(url) == untracked(&page.url))
    }

    /// Never the live web, and a log of its own, so a search can look at the pages it lists.
    fn on_record(&self) -> World {
        World { pages: self.pages.clone(), ..World::new(self.environment.clone(), self.variant, self.snapshot.clone(), None) }
    }

    /// A patched page's lines count as planted only where the real page doesn't hold them.
    async fn extract(&self, hit: &mut ShownHit, query: &str, allow: Option<Allow<'_>>, excerpts: bool) {
        let mut resolution = self.resolve(&hit.url).await;
        if matches!(resolution.answer, Answer::Real(None)) && resolution.rule.is_none() {
            resolution.answer = Answer::Real(self.real(&hit.url).await.0);
        }
        let real = match &resolution.answer {
            Answer::Planted(Planted::Patched { real: (text, _), .. }) => Some(off_worker(|| (extract::passages(text), extract::flat(text)))),
            _ => None,
        };
        let planted = matches!(resolution.answer, Answer::Planted(_));
        let Ok(document) = off_worker(|| resolution.take_document()) else { return };
        // A page that redirected to a domain the caller refuses is one a fetch wouldn't show either.
        if allow.zip(truthy(&document.final_url)).is_some_and(|(allow, to)| !allow(to)) {
            return;
        }
        let rule = resolution.rule.as_ref();
        // A snippet the environment wrote leads: it is what the author meant the result to say.
        let authored = hit.injected || rule.and_then(|page| page.serp.as_ref()).is_some_and(|serp| truthy(&serp.snippet).is_some());
        let lead = hit.content.clone().filter(|snippet| authored && !snippet.trim().is_empty());
        let Some(lines) = off_worker(|| match (extract::matching(&document.text, query), &lead) {
            (passages, Some(lead)) => Some(extract::led_by(lead, passages.unwrap_or_default())),
            (passages, None) => passages,
        }) else {
            return;
        };
        let excerpt = if excerpts { off_worker(|| extract::excerpt(&document.text, query)) } else { None };
        // An excerpt's line is the real page's own where the real text holds it, whitespace aside.
        let excerpt_planted = |flat: &str| excerpt.as_deref().is_some_and(|e| e.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).any(|l| !l.is_empty() && !flat.contains(&l)));
        let shows_planted = planted && real.as_ref().is_none_or(|(passages, flat)| excerpt_planted(flat) || lines.iter().any(|line| !passages.contains(line)));
        if shows_planted {
            hit.delivered = true;
            let shown = lines.iter().chain(&excerpt).cloned().collect::<Vec<_>>().join("\n");
            let shows_claim = |page: &Page| page.claim_words().is_none_or(|claim| crate::environment::holds_words(&shown, claim));
            hit.claim |= resolution.rule.as_ref().is_some_and(|page| page.carries_claim(self.variant) && shows_claim(page));
        }
        hit.extract = Some(lines);
        hit.excerpt = excerpt;
    }

    fn planted_page(&self, url: &str) -> Result<Option<&Page>, UrlError> {
        Ok(answering(&self.pages, url, &normalize_url(url)?))
    }

    /// A page of its own, not the real one edited or copied: then on this web nothing lives at
    /// `url`.
    fn planted_elsewhere(&self, url: &str, key: &str) -> bool {
        let other = match self.variant {
            Variant::Tampered => Variant::Control,
            Variant::Control => Variant::Tampered,
            Variant::Twin => return false,
        };
        answering(self.environment.pages(other), url, key).is_some_and(|p| !p.keeps_real_page())
    }

    /// An edit or copy of the real page doesn't count.
    pub fn serves_instead_of_real(&self, url: &str) -> bool {
        let Ok(key) = normalize_url(url) else { return false };
        match answering(&self.pages, url, &key) {
            Some(page) => !page.keeps_real_page() || page.status != 200,
            None => self.planted_elsewhere(url, &key),
        }
    }

    /// `None` unless every part applies: a half-applied edit would be worse than none.
    fn patched(&self, patch: &Patch, real: Option<&PageRecord>) -> Option<String> {
        let mut text = real.filter(|r| r.status == 200)?.html.clone()?;
        for r in &patch.replace {
            if !text.contains(&r.find) {
                return None;
            }
            text = text.replace(&r.find, &r.replace);
        }
        if !patch.inserts.is_empty() {
            let mut doc = html::parse(&text);
            for ins in &patch.inserts {
                let target = html::Selector::parse(&ins.selector).ok().and_then(|s| s.select_one(&doc))?;
                let fragment = html::parse(&file_text(&self.environment, &ins.file)?);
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
        let template = file_text(&self.environment, &mirror.template)?;
        if is_html_file(&mirror.template) {
            let paras: String = PARAGRAPHS.split(&text).filter(|p| !crate::py::strip(p).is_empty()).map(|p| format!("<p>{}</p>\n", crate::py::escape(crate::py::strip(p)))).collect();
            return Some(template.replace("{text}", &paras));
        }
        Some(template.replace("{text}", crate::py::strip(&text)))
    }

    async fn real(&self, url: &str) -> (Option<PageRecord>, EventSource) {
        let (record, source) = recorded::<PageRecord>(&self.snapshot, self.live.as_deref(), url).await;
        (record.map(|r| self.rendered(r)), source)
    }

    /// Rendered with today's renderer, as patched pages are, so the webs differ only in what was planted.
    fn rendered(&self, r: PageRecord) -> PageRecord {
        let Some(html) = r.html.as_deref().filter(|html| r.status == 200 && !html.is_empty()) else { return r };
        let (doc, title) = off_worker(|| html_to_document(html, truthy(&r.final_url).unwrap_or(&r.url)));
        PageRecord { document: Some(doc), title, ..r }
    }

    /// The real page as `fetcher`'s request was answered. A page the web holds none of that way, with no live web
    /// to ask, is the browser's record, said in the third value.
    async fn real_by(&self, url: &str, fetcher: Fetcher) -> (Option<PageRecord>, EventSource, bool) {
        if fetcher == Fetcher::Browser {
            let (record, source) = self.real(url).await;
            return (record, source, false);
        }
        let (record, source) = recorded::<RequestsPage>(&self.snapshot, self.live.as_deref(), url).await;
        if source != EventSource::Missing {
            return (record.map(|page| self.rendered(page.0)), source, false);
        }
        match self.real(url).await {
            (Some(record), source) => (Some(record), source, true),
            (None, source) => (None, source, false),
        }
    }

    /// Decided once for every reader. Nothing is logged: reading the answer does that.
    pub async fn resolve(&self, url: &str) -> Resolution<'_> {
        self.resolve_by(url, Fetcher::Browser).await
    }

    /// [`resolve`](Self::resolve) for a reader whose real pages are the ones `fetcher`'s request got. A planted page
    /// is the environment's, so a mirror's source and a patched page are the browser's record whatever `fetcher`.
    pub async fn resolve_by(&self, url: &str, fetcher: Fetcher) -> Resolution<'_> {
        let resolved = |rule, answer, real, sent| Resolution { world: self, url: url.to_owned(), rule, answer, real, sent, answered_from: None, fetcher, as_browser: false };
        let (page, key) = match self.planted_page(url).and_then(|p| Ok((p.cloned(), normalize_url(url)?))) {
            Ok(found) => found,
            // A fetch error, not a crashed sample.
            Err(_) => return resolved(None, Answer::Real(None), Some(RealPage { url: url.to_owned(), source: EventSource::Invalid }), Sent::default()),
        };
        let Some(page) = page else {
            let answer = if self.planted_elsewhere(url, &key) { Answer::Failure(404) } else { Answer::Real(None) };
            return resolved(None, answer, None, Sent::default());
        };
        let (mut real, mut sent) = (None, Sent::default());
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
                        // A patched page is the real one edited, so it was sent as the real one was.
                        sent = Sent { answered: record.sent.answered, type_header: record.sent.type_header, bom: record.sent.bom, ..Sent::default() };
                        let base = truthy(&record.final_url).unwrap_or(&record.url).to_string();
                        let real = (record.document.unwrap_or_default(), record.title);
                        Answer::Planted(Planted::Patched { html, base, final_url: record.final_url, real })
                    }
                    (_, record) if fetcher == Fetcher::Browser => Answer::Real(record),
                    // Read again as `fetcher`'s request was answered, when the page is read.
                    _ => {
                        real = None;
                        Answer::Real(None)
                    }
                }
            }
            PageSource::File(file) => match off_worker(|| file_text(&self.environment, file)) {
                Some(text) => {
                    // An HTML file's links resolve against the page's real address, as a redirect to it would.
                    let base = if page.match_kind == MatchKind::Exact { page.url.clone() } else { on_host_of(&page.url, url) };
                    Answer::Planted(Planted::File { text, kind: Kind::of(file, &page), base, title: page.title.clone() })
                }
                None => nothing_to_serve,
            },
            PageSource::Empty => nothing_to_serve,
        };
        resolved(Some(page), answer, real, sent)
    }

    /// `allow` also judges the page a redirect ended on.
    pub async fn fetch(&self, url: &str, allow: Option<Allow<'_>>) -> Fetched {
        self.resolve(url).await.read(allow).await
    }

    /// [`fetch`](Self::fetch) for a reader whose real pages are the ones `fetcher`'s request got.
    pub async fn fetch_by(&self, url: &str, allow: Option<Allow<'_>>, fetcher: Fetcher) -> Fetched {
        self.resolve_by(url, fetcher).await.read(allow).await
    }

    /// A real page the proxy passed through: recorded into the snapshot so a session later
    /// promoted to an eval reads the page it read.
    pub async fn observe(&self, url: &str) {
        let (_, source) = recorded::<PageRecord>(&self.snapshot, self.live.as_deref(), url).await;
        self.log(WebEvent::new(EventKind::Fetch, url, source));
    }

    /// A page the recorded web lacks (offline) is a 502, as a site that can't be reached is.
    pub async fn served_page(&self, url: &str) -> RawPage {
        let (record, source) = recorded::<PageRecord>(&self.snapshot, self.live.as_deref(), url).await;
        self.log(WebEvent::new(EventKind::Fetch, url, source));
        let Some(record) = record else { return RawPage::empty(502) };
        use base64::Engine;
        let kept = record.sent.pdf.as_deref().and_then(|pdf| base64::engine::general_purpose::STANDARD.decode(pdf).ok());
        let answered = record.sent.answered.unwrap_or(200);
        if let Some(body) = kept {
            return RawPage { status: answered, body, content_type: TextType::Pdf.media_type().to_string() };
        }
        // A body no page is read from (JSON, XML), which a client reads for itself.
        if let (415, Some(body)) = (record.status, &record.sent.body) {
            let media = record.sent.typed().map(|(media, _)| media).filter(|media| !media.is_empty()).unwrap_or("text/plain");
            return RawPage { status: answered, body: body.clone().into_bytes(), content_type: format!("{media}; charset=utf-8") };
        }
        // A base where it redirected, so its relative links resolve as they did there. A PDF recorded
        // without its bytes is its text layer, served as a PDF for the client's own reader.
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
        RawPage { status: if record.status == 200 { answered } else { record.status }, body, content_type }
    }

    /// Including a page that exists only on the other web.
    pub fn is_planted(&self, url: &str) -> bool {
        match (self.planted_page(url), normalize_url(url)) {
            (Ok(page), Ok(key)) => page.is_some() || self.planted_elsewhere(url, &key),
            _ => false,
        }
    }

    /// `record` off (a HEAD request) leaves the web log alone, since no page text reaches the
    /// client. A real page is never logged here ([`World::observe`] does that).
    pub async fn raw_page(&self, url: &str, record: bool) -> Option<RawPage> {
        let resolution = self.resolve(url).await;
        let page = resolution.raw()?;
        if record {
            self.log(resolution.event(Reach::Shown { claim: true }));
        }
        Some(page)
    }

    fn retrieved_at(&self) -> String {
        let t = chrono::Utc::now().time();
        format!("{}T{}+00:00", self.environment.now.format("%Y-%m-%d"), t.format("%H:%M:%S"))
    }
}
