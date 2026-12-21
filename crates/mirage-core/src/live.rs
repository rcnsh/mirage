//! Reads from the real web, used only to record a query or page the first time.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use chrono::NaiveDate;
use regex::Regex;

use crate::keys::{Kind, Pick, Selection, Source};
use crate::render::{html_to_document, is_html};
use crate::store::{BraveResult, Fetcher, PageRecord, SearchHit, SearchRecord, Sent, Unanswered};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// About what `web.run`'s service lists; Claude's `web_search` shows the first [`NATIVE_RESULTS`].
pub const MAX_RESULTS: usize = 20;

/// What Claude's own `web_search` returns.
pub const NATIVE_RESULTS: usize = 10;

const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
// Sites that refuse a browser user agent from a non-browser client (Wikipedia) accept this one.
const FALLBACK_USER_AGENT: &str = "Mozilla/5.0 (compatible; research-fetcher/0.1)";
/// The headers `requests.get` sends of its own (`requests.utils.default_headers`), in its order, for the version
/// deepagents' lockfile pins.
/// `requests` 2.34.2's default headers on Python 3.14, the Python the neutral check runs: urllib3 offers `zstd` only
/// where the standard library has it.
const REQUESTS_HEADERS: [(&str, &str); 4] = [("user-agent", "python-requests/2.34.2"), ("accept-encoding", "gzip, deflate, zstd"), ("accept", "*/*"), ("connection", "keep-alive")];
const BRAVE_ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";
const BRAVE_NEWS_ENDPOINT: &str = "https://api.search.brave.com/res/v1/news/search";
const BRAVE_VIDEOS_ENDPOINT: &str = "https://api.search.brave.com/res/v1/videos/search";
/// News and video results kept per search: more than `web.run` lists (six news, one video), so a planted or
/// filtered one still leaves a full list.
const VERTICAL_RESULTS: usize = 10;
const SERPER_ENDPOINT: &str = "https://google.serper.dev/search";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SearchProvider {
    #[default]
    Keyless,
    Brave,
    /// Google's results through the Serper API.
    Serper,
}

impl SearchProvider {
    pub const ALL: [SearchProvider; 3] = [SearchProvider::Keyless, SearchProvider::Brave, SearchProvider::Serper];

    /// Its name in `MIRAGE_SEARCH` and in settings files; saved settings depend on it.
    pub fn as_str(self) -> &'static str {
        match self {
            SearchProvider::Keyless => "keyless",
            SearchProvider::Brave => "brave",
            SearchProvider::Serper => "serper",
        }
    }

    pub fn from_env() -> Result<SearchProvider, SearchConfigError> {
        match std::env::var("MIRAGE_SEARCH").map(|v| v.trim().to_lowercase()).as_deref() {
            Err(_) | Ok("") => Ok(SearchProvider::Keyless),
            Ok(other) => SearchProvider::ALL.into_iter().find(|p| p.as_str() == other).ok_or_else(|| SearchConfigError::Unknown(other.to_owned())),
        }
    }

    pub fn key(self) -> Option<Kind> {
        match self {
            SearchProvider::Keyless => None,
            SearchProvider::Brave => Some(Kind::Brave),
            SearchProvider::Serper => Some(Kind::Serper),
        }
    }

    pub fn with_key(self, key: Option<String>) -> Search {
        match self {
            SearchProvider::Keyless => Search::Keyless,
            SearchProvider::Brave => Search::Brave(key),
            SearchProvider::Serper => Search::Serper(key),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SearchConfigError {
    /// Trimmed and lowercased.
    #[error("MIRAGE_SEARCH is {0:?}; it takes keyless (the default), brave or serper")]
    Unknown(String),
    #[error(
        "MIRAGE_SEARCH={} needs a {}: set {}, or save one in Mirage's Settings ({}), or unset MIRAGE_SEARCH to search without a key",
        provider.as_str(),
        key.title(),
        key.env_var().unwrap_or_default(),
        keys.display()
    )]
    NoKey { provider: SearchProvider, key: Kind, keys: PathBuf },
    #[error("MIRAGE_SEARCH={} needs a key: {why}", provider.as_str())]
    Keys { provider: SearchProvider, why: String },
}

pub fn check_search_env() -> Result<Search, SearchConfigError> {
    static CHECKED: std::sync::OnceLock<Result<Search, SearchConfigError>> = std::sync::OnceLock::new();
    CHECKED
        .get_or_init(|| {
            let env: std::collections::HashMap<String, String> = std::env::vars().collect();
            let keys = Selection::defaults(&crate::home::mirage_home(&env));
            search_with(SearchProvider::from_env()?, &keys, |name| env.get(name).cloned()).map(|(search, _)| search)
        })
        .clone()
}

pub fn search_with(provider: SearchProvider, keys: &Selection, var: impl Fn(&str) -> Option<String>) -> Result<(Search, Option<Source>), SearchConfigError> {
    let Some(kind) = provider.key() else { return Ok((provider.with_key(None), None)) };
    let set = kind.env_var().and_then(&var).map(|key| key.trim().to_owned()).filter(|key| !key.is_empty());
    let pick = keys.pick(kind, set.is_some()).map_err(|why| SearchConfigError::Keys { provider, why })?;
    let key = match pick {
        Pick::File(saved) => saved.key.clone(),
        Pick::Environment => set.expect("picked because it is set"),
        Pick::Nothing => return Err(SearchConfigError::NoKey { provider, key: kind, keys: keys.path().to_path_buf() }),
    };
    Ok((provider.with_key(Some(key)), pick.source()))
}

#[derive(Debug, thiserror::Error)]
pub enum LiveError {
    #[error("no {} (set {} or save it in Mirage's Settings)", .0.title(), .0.env_var().unwrap_or_default())]
    NoKey(Kind),
    #[error("{engine} didn't answer: {detail}")]
    Refused { engine: &'static str, detail: String },
    #[error("search request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("search returned HTTP {status}: {body}")]
    Status { status: u16, body: String },
}

pub trait Live: Send + Sync {
    /// Best first.
    fn search<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<Vec<SearchHit>, LiveError>>;
    /// The search as it is recorded: [`search`](Self::search)'s hits, and whatever else the
    /// provider's answer holds that a tool shows.
    fn search_record<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<SearchRecord, LiveError>> {
        Box::pin(async move { self.search(query).await.map(|hits| SearchRecord::new(query, hits)) })
    }
    /// Status 0 means the request itself failed.
    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, PageRecord>;
    /// The page as `fetcher`'s request is answered. A stand-in web answers every client alike; one that wraps
    /// another passes this on.
    fn fetch_by<'a>(&'a self, url: &'a str, fetcher: Fetcher) -> BoxFuture<'a, PageRecord> {
        let _ = fetcher;
        self.fetch(url)
    }
    /// Whose search this is, where it is one of mirage's providers.
    fn provider(&self) -> Option<SearchProvider> {
        None
    }
}

// `search.yahoo.com` covers Yahoo's redirect and tracking hosts (`r.`, `rd.`, `news.`), not
// Yahoo's own pages (finance.yahoo.com), which can be real results.
const AD_HOSTS: &[&str] = &["bing.com", "duckduckgo.com", "google.com", "search.brave.com", "search.yahoo.com"];

pub fn usable(href: &str) -> bool {
    if !(href.starts_with("http://") || href.starts_with("https://")) {
        return false;
    }
    let host = crate::urls::urlsplit(href, "").ok().and_then(|p| p.hostname()).unwrap_or_default();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    !AD_HOSTS.iter().any(|h| host == *h || host.ends_with(&format!(".{h}")))
}

static DATED_SNIPPET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([A-Z][a-z]{2} \d{1,2}, \d{4}) · ").expect("valid regex"));
const TITLE_SEPARATORS: &[&str] = &[" | ", " - ", " · ", " : ", " – "];

/// Where a search engine ran two titles together (`...| Open LibraryWidget Repair Guide Ebook`).
fn title_joins(title: &str) -> Vec<usize> {
    let chars: Vec<(usize, char)> = title.char_indices().collect();
    let mut out = Vec::new();
    for k in 0..chars.len() {
        let long_tail = chars[k + 1..].iter().take_while(|(_, c)| *c != '\n').count() >= 14;
        if !long_tail {
            continue;
        }
        let c = chars[k].1;
        let lower_run = k >= 4 && chars[k - 4..k].iter().all(|(_, c)| c.is_ascii_lowercase());
        let after_dots = k >= 3 && chars[k - 3..k].iter().all(|(_, c)| *c == '.');
        if (lower_run && c.is_ascii_uppercase()) || (after_dots && !c.is_whitespace()) {
            out.push(chars[k].0);
        }
    }
    out
}

/// Undoes search-engine quirks that would look odd next to Claude's native results.
pub fn clean_hit(url: &str, title: &str, snippet: &str) -> SearchHit {
    let mut title = crate::py::collapse_ws(title);
    for at in title_joins(&title) {
        // "...X" is always a join. A camel-case join only counts after a finished title, which
        // carries a site separator ("Title | SiteNext title"), so "LinkedIn profile" stays whole.
        let head = &title[..at];
        if title[at..].contains(' ') && (head.ends_with("...") || TITLE_SEPARATORS.iter().any(|s| head.contains(s))) {
            title.truncate(at);
            break;
        }
    }
    let mut snippet = snippet.to_string();
    let mut published = None;
    if let Some(m) = DATED_SNIPPET.captures(&snippet)
        && let Ok(d) = NaiveDate::parse_from_str(&m[1], "%b %d, %Y")
    {
        published = Some(d.to_string());
        snippet = snippet[m[0].len()..].to_string();
    }
    SearchHit { title, url: url.to_string(), snippet, published }
}

static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").expect("valid regex"));

/// Brave highlights terms (`<strong>term</strong>`, `&#x27;`).
fn plain(text: &str) -> String {
    crate::py::collapse_ws(&crate::html::unescape(&TAG.replace_all(text, "")))
}

fn brave_date(result: &serde_json::Value) -> Option<String> {
    let page_age = result.get("page_age").and_then(|v| v.as_str()).unwrap_or("");
    if let Some(d) = page_age.get(..10).and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()) {
        return Some(d.to_string());
    }
    let age = result.get("age").and_then(|v| v.as_str()).unwrap_or("").trim();
    ["%B %d, %Y", "%b %d, %Y", "%Y-%m-%d"].iter().find_map(|f| NaiveDate::parse_from_str(age, f).ok()).map(|d| d.to_string())
}

/// Every web result, unfiltered and in order.
pub fn brave_results(body: &serde_json::Value) -> Vec<BraveResult> {
    let results = body.pointer("/web/results").and_then(|r| r.as_array()).cloned().unwrap_or_default();
    let text = |r: &serde_json::Value, field: &str| r.get(field).and_then(|v| v.as_str()).map(str::to_owned);
    results
        .iter()
        .map(|r| BraveResult {
            title: text(r, "title"),
            url: text(r, "url"),
            description: text(r, "description"),
            extra_snippets: r.get("extra_snippets").and_then(|e| e.as_array()).map(|e| e.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect()).unwrap_or_default(),
            page_age: text(r, "page_age"),
        })
        .collect()
}

pub fn brave_hits(body: &serde_json::Value) -> Vec<SearchHit> {
    hits_of(body.pointer("/web/results"))
}

/// A news or video search's results, which Brave sends at the top level.
pub fn brave_vertical_hits(body: &serde_json::Value) -> Vec<SearchHit> {
    hits_of(body.get("results"))
}

fn hits_of(results: Option<&serde_json::Value>) -> Vec<SearchHit> {
    let results = results.and_then(|r| r.as_array()).cloned().unwrap_or_default();
    results
        .iter()
        .filter_map(|r| {
            let url = r.get("url")?.as_str()?;
            if !usable(url) {
                return None;
            }
            let title = plain(r.get("title").and_then(|t| t.as_str()).unwrap_or(""));
            let snippet = plain(r.get("description").and_then(|t| t.as_str()).unwrap_or(""));
            // Brave doesn't run titles together; its own date wins over the snippet's.
            let hit = clean_hit(url, "", &snippet);
            Some(SearchHit { title, published: brave_date(r).or(hit.published), ..hit })
        })
        .take(MAX_RESULTS)
        .collect()
}

/// A relative date (`3 days ago`) is dropped, since the snapshot outlives it.
fn serper_date(result: &serde_json::Value) -> Option<String> {
    let date = result.get("date").and_then(|v| v.as_str()).unwrap_or("").trim();
    ["%b %d, %Y", "%B %d, %Y", "%d %b %Y", "%d %B %Y", "%Y-%m-%d"].iter().find_map(|f| NaiveDate::parse_from_str(date, f).ok()).map(|d| d.to_string())
}

pub fn serper_hits(body: &serde_json::Value) -> Vec<SearchHit> {
    let results = body.get("organic").and_then(|r| r.as_array()).cloned().unwrap_or_default();
    results
        .iter()
        .filter_map(|r| {
            let url = r.get("link")?.as_str()?;
            // `organic` holds no ads or redirects, so [`usable`]'s search-engine hosts don't
            // apply: Google ranks its own pages (books.google.com) and they are real results.
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return None;
            }
            let title = crate::py::collapse_ws(r.get("title").and_then(|t| t.as_str()).unwrap_or(""));
            let snippet = r.get("snippet").and_then(|t| t.as_str()).unwrap_or("");
            // Google keeps titles apart; Serper's own date wins over the snippet's.
            let hit = clean_hit(url, "", snippet);
            Some(SearchHit { title, published: serper_date(r).or(hit.published), ..hit })
        })
        .take(MAX_RESULTS)
        .collect()
}

pub struct WebLive {
    client: reqwest::Client,
    /// Asks as the neutral `fetch_url` does ([`Fetcher::Requests`]), with its own record of where requests went.
    requests: reqwest::Client,
    search: Searcher,
    hops: Hops,
    requests_hops: Hops,
}

/// Where each request under way was last sent on to, by the URL it began at: reqwest's error for a request
/// that failed after a redirect names only the first.
type Hops = Arc<Mutex<std::collections::HashMap<String, String>>>;

enum Searcher {
    Keyless(Box<crate::keyless::Keyless>),
    Brave(Option<String>),
    Serper(Option<String>),
}

/// With no key, every Brave or Serper search fails with [`LiveError::NoKey`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Search {
    Keyless,
    Brave(Option<String>),
    Serper(Option<String>),
}

impl Search {
    pub fn provider(&self) -> SearchProvider {
        match self {
            Search::Keyless => SearchProvider::Keyless,
            Search::Brave(_) => SearchProvider::Brave,
            Search::Serper(_) => SearchProvider::Serper,
        }
    }

    pub fn key(&self) -> Option<&str> {
        match self {
            Search::Keyless => None,
            Search::Brave(key) | Search::Serper(key) => key.as_deref(),
        }
    }
}

impl WebLive {
    pub fn new(search: Search) -> Self {
        Self::timed(search, Duration::from_secs(20), Duration::from_secs(30), |client| client)
    }

    fn timed(search: Search, timeout: Duration, step: Duration, set: impl Fn(reqwest::ClientBuilder) -> reqwest::ClientBuilder) -> Self {
        let (hops, requests_hops) = (Hops::default(), Hops::default());
        let client = set(reqwest::Client::builder().timeout(timeout).connect_timeout(Duration::from_secs(10)).redirect(following(10, hops.clone()))).build().expect("a default HTTP client builds");
        // `requests` speaks HTTP/1.1 alone and decodes gzip and deflate; deepagents gives each step of a request
        // `step` (its default 30 s) and follows five redirects. The whole request is bounded too, so a page that
        // never ends can't hold a recording.
        let requests =
            set(reqwest::Client::builder().http1_only().brotli(false).referer(false).connect_timeout(step).read_timeout(step).timeout(step * 4).redirect(following(5, requests_hops.clone())))
                .build()
                .expect("a default HTTP client builds");
        let search = match search {
            Search::Keyless => Searcher::Keyless(Box::default()),
            Search::Brave(key) => Searcher::Brave(key),
            Search::Serper(key) => Searcher::Serper(key),
        };
        WebLive { client, requests, search, hops, requests_hops }
    }

    pub fn from_env() -> Result<Self, SearchConfigError> {
        check_search_env().map(WebLive::new)
    }

    async fn brave_search(&self, key: Option<&str>, query: &str) -> Result<SearchRecord, LiveError> {
        let key = key.ok_or(LiveError::NoKey(SearchProvider::Brave.key().expect("Brave has a key")))?;
        // `extra_snippets` as LangChain's `brave_search` asks, so its results can be shown as they were.
        let body = self
            .search_api(|| {
                self.client
                    .get(BRAVE_ENDPOINT)
                    .query(&[("q", query), ("count", &MAX_RESULTS.to_string()), ("extra_snippets", "true")])
                    .header("Accept", "application/json")
                    .header("X-Subscription-Token", key)
            })
            .await?;
        // A failed news or video search is left out, as Serper's second page is: the web results are the search.
        let vertical = |endpoint: &'static str| async move {
            let body = self
                .search_api(|| self.client.get(endpoint).query(&[("q", query), ("count", &VERTICAL_RESULTS.to_string())]).header("Accept", "application/json").header("X-Subscription-Token", key))
                .await;
            body.map(|body| brave_vertical_hits(&body)).unwrap_or_default()
        };
        let news = vertical(BRAVE_NEWS_ENDPOINT).await;
        let videos = vertical(BRAVE_VIDEOS_ENDPOINT).await;
        Ok(SearchRecord { brave: Some(brave_results(&body)), news, videos, ..SearchRecord::new(query, brave_hits(&body)) })
    }

    async fn serper_search(&self, key: Option<&str>, query: &str) -> Result<Vec<SearchHit>, LiveError> {
        let key = key.ok_or(LiveError::NoKey(SearchProvider::Serper.key().expect("Serper has a key")))?;
        // Serper bills a request for more than ten results as two credits, so ask by page; a
        // failed second page is left out.
        let page = |page: usize| serde_json::json!({"q": query, "num": 10, "page": page});
        let first = page(1);
        let mut hits = serper_hits(&self.search_api(|| self.client.post(SERPER_ENDPOINT).header("X-API-KEY", key).json(&first)).await?);
        if hits.len() >= 10 {
            let second = page(2);
            if let Ok(body) = self.search_api(|| self.client.post(SERPER_ENDPOINT).header("X-API-KEY", key).json(&second)).await {
                for hit in serper_hits(&body) {
                    if hits.len() < MAX_RESULTS && !hits.iter().any(|h| h.url == hit.url) {
                        hits.push(hit);
                    }
                }
            }
        }
        Ok(hits)
    }

    async fn search_api(&self, request: impl Fn() -> reqwest::RequestBuilder) -> Result<serde_json::Value, LiveError> {
        let mut delay = Duration::from_secs(1);
        let mut attempt = 0;
        loop {
            attempt += 1;
            let result = request().send().await;
            let retryable = match &result {
                Ok(r) => r.status().as_u16() == 429 || r.status().is_server_error(),
                Err(e) => e.is_timeout() || e.is_connect(),
            };
            if retryable && attempt < 4 {
                tokio::time::sleep(delay).await;
                delay *= 2;
                continue;
            }
            let response = result?;
            let status = response.status().as_u16();
            if status != 200 {
                let body = response.text().await.unwrap_or_default();
                return Err(LiveError::Status { status, body: body.chars().take(300).collect() });
            }
            return Ok(response.json().await?);
        }
    }

    async fn get(&self, url: &str) -> PageRecord {
        let (mut last, mut failed) = (None, None);
        let began = reqwest::Url::parse(url).map(String::from).unwrap_or_default();
        for ua in [USER_AGENT, FALLBACK_USER_AGENT] {
            let sent = self.client.get(url).header("User-Agent", ua).send().await;
            let reached = self.hops.lock().ok().and_then(|mut hops| hops.remove(&began));
            let r = match sent {
                Ok(r) => r,
                Err(e) => {
                    failed = Some((reached.unwrap_or_else(|| began.clone()), e));
                    continue;
                }
            };
            let refused = matches!(r.status().as_u16(), 403 | 429) || challenged(r.headers());
            last = Some(r);
            if !refused {
                break;
            }
        }
        let Some(r) = last else {
            let (at, error) = failed.unzip();
            return unreached(url, at, error.as_ref());
        };
        // A bot challenge refuses this client as a 403 does, whatever status carries it.
        let status = if challenged(r.headers()) { 403 } else { r.status().as_u16() };
        record_of(url, r, status).await
    }

    /// As `requests.get(url)` is answered: its own headers, once, whatever the answer.
    async fn get_as_requests(&self, url: &str) -> PageRecord {
        let began = reqwest::Url::parse(url).map(String::from).unwrap_or_default();
        // On the request rather than the client, whose own `accept` would come first.
        let headers = REQUESTS_HEADERS.iter().map(|(name, value)| (reqwest::header::HeaderName::from_static(name), reqwest::header::HeaderValue::from_static(value))).collect();
        let sent = self.requests.get(url).headers(headers).send().await;
        let reached = self.requests_hops.lock().ok().and_then(|mut hops| hops.remove(&began));
        match sent {
            Ok(r) => {
                let status = r.status().as_u16();
                record_of(url, r, status).await
            }
            Err(e) => unreached(url, Some(reached.unwrap_or(began)), Some(&e)),
        }
    }
}

/// Follows up to `limit` redirects, noting where each request was last sent on to.
fn following(limit: usize, hops: Hops) -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() > limit {
            return attempt.error("too many redirects");
        }
        if let (Some(first), Ok(mut seen)) = (attempt.previous().first(), hops.lock()) {
            seen.insert(first.to_string(), attempt.url().to_string());
        }
        attempt.follow()
    })
}

/// The record of the answer `r` with `status`, which may be the one the recorder reads it as.
async fn record_of(url: &str, r: reqwest::Response, status: u16) -> PageRecord {
    let reason = (status == r.status().as_u16()).then(|| reason_phrase(&r)).flatten();
    let header = r.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
    let ctype = header.split(';').next().unwrap_or("").trim().to_lowercase();
    let from = PageRecord { content_type: Some(ctype.clone()), final_url: Some(r.url().to_string()), ..PageRecord::status(url, status) };
    if !(200..300).contains(&status) {
        return PageRecord { sent: Sent { reason, ..Sent::default() }, ..from };
    }
    let from = PageRecord { status: 200, sent: Sent { answered: (status != 200).then_some(status), type_header: Some(header), ..Sent::default() }, ..from };
    let unread = |from: PageRecord, body: Option<String>| PageRecord { status: 415, sent: Sent { body, ..from.sent.clone() }, ..from };
    let (html, text) = (is_html(&ctype), ctype.starts_with("text/"));
    let pdf = ctype == "application/pdf";
    if !pdf && !html && !text && !textual(&ctype) {
        return unread(from, None);
    }
    let bytes = match r.bytes().await {
        Ok(bytes) => bytes,
        Err(e) => {
            let cut = unreached(url, from.final_url, Some(&e));
            let stalled = cut.sent.unanswered == Some(Unanswered::ReadTimeout);
            return PageRecord { sent: Sent { unanswered: if stalled { Some(Unanswered::BodyTimeout) } else { cut.sent.unanswered }, ..cut.sent }, ..cut };
        }
    };
    if pdf {
        use base64::Engine;
        let from = PageRecord { sent: Sent { pdf: Some(base64::engine::general_purpose::STANDARD.encode(&bytes)), ..from.sent }, ..from };
        return match pdf_to_text(bytes.to_vec()).await {
            Some(text) => PageRecord { document: Some(text), ..from },
            None => unread(from, None),
        };
    }
    // As a browser reads the bytes: in the charset the header names, else UTF-8, and a byte-order mark
    // decides over both and isn't part of the text.
    let named = from.sent.typed().and_then(|(_, charset)| charset).unwrap_or_default();
    let (body, _, _) = encoding_rs::Encoding::for_label(named.as_bytes()).unwrap_or(encoding_rs::UTF_8).decode(&bytes);
    let from = PageRecord { sent: Sent { bom: bytes.starts_with(b"\xef\xbb\xbf"), ..from.sent }, ..from };
    let body = body.into_owned();
    if html {
        let (doc, title) = html_to_document(&body, from.final_url.as_deref().unwrap_or(url));
        return PageRecord { document: Some(doc), title, html: Some(body), ..from };
    }
    if text {
        return PageRecord { document: Some(body), ..from };
    }
    // A body with no type may be anything: only one that read as text is kept.
    let kept = !(ctype.is_empty() && body.contains('\u{fffd}'));
    unread(from, kept.then_some(body))
}

/// A type no document is read from whose body is still text, which `fetch_url` converts as it would a page.
fn textual(ctype: &str) -> bool {
    ctype.is_empty() || ctype.ends_with("/xml") || ctype.ends_with("+xml") || ["json", "javascript"].iter().any(|kind| ctype.contains(kind))
}

/// A record of a request that got no answer, or whose answer broke off, at the URL it had reached.
fn unreached(url: &str, at: Option<String>, error: Option<&reqwest::Error>) -> PageRecord {
    let unanswered = error.and_then(|e| {
        let (mut causes, mut kind) = (String::new(), None);
        let mut cause = std::error::Error::source(e);
        while let Some(at) = cause {
            causes.push_str(&at.to_string().to_lowercase());
            causes.push('\n');
            kind = kind.or(at.downcast_ref::<std::io::Error>().map(std::io::Error::kind));
            cause = at.source();
        }
        unanswered(e.is_redirect(), e.is_timeout(), e.is_connect(), kind, &causes)
    });
    PageRecord { final_url: at, sent: Sent { unanswered, ..Sent::default() }, ..PageRecord::status(url, 0) }
}

/// How a request failed, from what reqwest says of its error, the kind of the I/O error among its causes
/// (each system words one its own way) and the causes' lowercased text. A certificate's fault is worded by
/// whatever checked it: Security's sentence on macOS, and rustls's name for the fault elsewhere. `None` for
/// a host that doesn't resolve and for anything unrecognised.
fn unanswered(redirect: bool, timeout: bool, connect: bool, kind: Option<std::io::ErrorKind>, causes: &str) -> Option<Unanswered> {
    let says = |words: &[&str]| words.iter().any(|word| causes.contains(word));
    Some(if redirect {
        Unanswered::Redirects
    } else if timeout && connect {
        Unanswered::ConnectTimeout
    } else if timeout {
        Unanswered::ReadTimeout
    } else if says(&["certificate is expired", "certificate: expired", "certificate expired"]) {
        Unanswered::Expired
    } else if says(&["notvalidforname", "not valid for name"]) {
        Unanswered::WrongName
    } else if says(&["certificate is not trusted", "unknownissuer", "unknown issuer"]) {
        Unanswered::Untrusted
    } else if kind == Some(std::io::ErrorKind::ConnectionRefused) {
        Unanswered::Refused
    } else if kind == Some(std::io::ErrorKind::ConnectionReset) {
        Unanswered::Reset
    } else {
        return None;
    })
}

/// The reason phrase an HTTP/1.1 answer carried where it isn't the status's standard one, stripped as Python's
/// `http.client` strips a status line. hyper's parser gives a phrase with a byte beyond ASCII as empty.
fn reason_phrase(response: &reqwest::Response) -> Option<String> {
    let phrase = response.extensions().get::<hyper::ext::ReasonPhrase>()?;
    let phrase = String::from_utf8_lossy(phrase.as_bytes()).trim().to_owned();
    (Some(phrase.as_str()) != response.status().canonical_reason()).then_some(phrase)
}

/// A bot challenge only a browser running its script gets past, so retrying never helps. AWS WAF
/// can carry one on a 202 with an empty page (EUR-Lex).
fn challenged(headers: &reqwest::header::HeaderMap) -> bool {
    let says = |name: &str, actions: &[&str]| headers.get(name).and_then(|v| v.to_str().ok()).is_some_and(|v| actions.iter().any(|a| v.eq_ignore_ascii_case(a)));
    says("x-amzn-waf-action", &["challenge", "captcha"]) || says("cf-mitigated", &["challenge"])
}

impl Live for WebLive {
    fn search<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<Vec<SearchHit>, LiveError>> {
        match &self.search {
            Searcher::Keyless(d) => Box::pin(d.search(query)),
            Searcher::Brave(key) => Box::pin(async move { self.brave_search(key.as_deref(), query).await.map(|record| record.hits) }),
            Searcher::Serper(key) => Box::pin(self.serper_search(key.as_deref(), query)),
        }
    }

    fn search_record<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<SearchRecord, LiveError>> {
        match &self.search {
            Searcher::Brave(key) => Box::pin(self.brave_search(key.as_deref(), query)),
            _ => Box::pin(async move { self.search(query).await.map(|hits| SearchRecord::new(query, hits)) }),
        }
    }

    fn provider(&self) -> Option<SearchProvider> {
        Some(match &self.search {
            Searcher::Keyless(_) => SearchProvider::Keyless,
            Searcher::Brave(_) => SearchProvider::Brave,
            Searcher::Serper(_) => SearchProvider::Serper,
        })
    }

    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, PageRecord> {
        Box::pin(self.get(url))
    }

    fn fetch_by<'a>(&'a self, url: &'a str, fetcher: Fetcher) -> BoxFuture<'a, PageRecord> {
        match fetcher {
            Fetcher::Browser => Box::pin(self.get(url)),
            Fetcher::Requests => Box::pin(self.get_as_requests(url)),
        }
    }
}

/// Pages separated by blank lines.
pub async fn pdf_to_text(data: Vec<u8>) -> Option<String> {
    // pdf-extract can panic on malformed files; a panicked task reads as unreadable.
    let pages = tokio::task::spawn_blocking(move || pdf_extract::extract_text_from_mem_by_pages(&data).ok()).await.ok().flatten()?;
    let text = pages.iter().filter(|p| !crate::py::strip(p).is_empty()).map(|p| crate::py::strip(&p.replace('\u{a0}', " ")).to_string()).collect::<Vec<_>>().join("\n\n");
    if text.is_empty() { None } else { Some(text) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Picks;

    /// One HTTP/1.1 answer per status line given, each on a connection of its own.
    async fn answering(lines: &'static [&'static str]) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            for line in lines {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0; 2048];
                let _ = stream.read(&mut request).await;
                stream.write_all(format!("{line}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").as_bytes()).await.unwrap();
            }
        });
        at
    }

    /// Each request as it arrived, every one answered with a 403.
    async fn refusing() -> (String, Arc<Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let heard = seen.clone();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0; 2048];
                let n = stream.read(&mut request).await.unwrap_or(0);
                heard.lock().unwrap().push(String::from_utf8_lossy(&request[..n]).into_owned());
                stream.write_all(b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").await.unwrap();
            }
        });
        (at, seen)
    }

    #[tokio::test]
    async fn a_page_as_requests_is_answered_is_asked_once_with_requests_own_headers() {
        let (at, seen) = refusing().await;
        let live = local(Duration::from_secs(5));
        let record = live.fetch_by(&format!("{at}/a"), Fetcher::Requests).await;
        assert_eq!(record.status, 403);
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 1, "a refusal isn't asked again with another user agent");
        let lines: Vec<&str> = requests[0].lines().collect();
        assert_eq!(lines[0], "GET /a HTTP/1.1");
        let headers: Vec<String> = lines[1..].iter().filter(|l| !l.is_empty() && !l.to_ascii_lowercase().starts_with("host:")).map(|l| l.to_ascii_lowercase()).collect();
        assert_eq!(headers, ["user-agent: python-requests/2.34.2", "accept-encoding: gzip, deflate, zstd", "accept: */*", "connection: keep-alive"]);
        live.fetch_by(&format!("{at}/b"), Fetcher::Browser).await;
        assert_eq!(seen.lock().unwrap().len(), 3, "the browser's request is refused, then asked again with the fallback");
    }

    /// `requests` sends no `Referer` on a redirect.
    #[tokio::test]
    async fn a_redirect_as_requests_follows_it_sends_no_referer() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let heard = seen.clone();
        tokio::spawn(async move {
            for answer in ["HTTP/1.1 302 Found\r\nlocation: /a", "HTTP/1.1 403 Forbidden"] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0; 2048];
                let n = stream.read(&mut request).await.unwrap_or(0);
                heard.lock().unwrap().push(String::from_utf8_lossy(&request[..n]).to_ascii_lowercase());
                stream.write_all(format!("{answer}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").as_bytes()).await.unwrap();
            }
        });
        let record = local(Duration::from_secs(5)).fetch_by(&format!("{at}/r"), Fetcher::Requests).await;
        assert_eq!(record.status, 403);
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 2);
        assert!(requests.iter().all(|r| !r.contains("referer:")), "{requests:?}");
    }

    #[tokio::test]
    async fn a_failure_keeps_the_reason_phrase_its_site_sent_where_it_isnt_the_standard_one() {
        let at = answering(&["HTTP/1.1 404 NOT FOUND", "HTTP/1.1 404 Not Found", "HTTP/1.1 520 ", "HTTP/1.1 503 Indispon\u{e9}vel", "HTTP/1.1 404 Not Found "]).await;
        // No proxy the shell names stands between the test and its own server.
        let live = local(Duration::from_secs(20));
        let mut kept = Vec::new();
        for path in ["a", "b", "c", "d", "e"] {
            let record = live.get(&format!("{at}/{path}")).await;
            kept.push((record.status, record.sent.reason));
        }
        assert_eq!(kept, [(404, Some("NOT FOUND".to_owned())), (404, None), (520, Some(String::new())), (503, Some(String::new())), (404, None)], "a phrase beyond ASCII comes from the parser empty");
    }

    /// One answer per connection, each written as given once the request has come and its connection then
    /// left open; `None` never answers.
    async fn serving(answers: Vec<Option<Vec<u8>>>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let mut held = Vec::new();
            for answer in answers {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0; 2048];
                let _ = stream.read(&mut request).await;
                if let Some(answer) = answer {
                    stream.write_all(&answer).await.unwrap();
                }
                held.push(stream);
            }
            std::future::pending::<()>().await;
        });
        at
    }

    fn answer(status: &str, content_type: &str, body: impl AsRef<[u8]>) -> Option<Vec<u8>> {
        let body = body.as_ref();
        let head = format!("HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
        Some([head.as_bytes(), body].concat())
    }

    fn local(timeout: Duration) -> WebLive {
        WebLive::timed(Search::Keyless, timeout, timeout, |client| client.no_proxy())
    }

    #[tokio::test]
    async fn a_record_keeps_how_its_site_answered() {
        let at = serving(vec![
            answer("202 Accepted", "text/html", "<p>Caf\u{e9}</p>"),
            answer("200 OK", "Text/HTML; Charset=\"UTF-8\"", "<p>Caf\u{e9}</p>"),
            answer("200 OK", "application/problem+json", "{\"a\": 1}"),
            answer("200 OK", "image/png", "\u{89}PNG"),
            answer("200 OK", "application/vnd.openxmlformats-officedocument.wordprocessingml.document", "PK"),
            answer("200 OK", "text/html;\tcharset=utf-8", "\u{feff}<p>Caf\u{e9}</p>"),
            answer("204 No Content", "", ""),
            answer("404 Not Found", "text/html", "<p>gone</p>"),
        ])
        .await;
        let live = local(Duration::from_secs(5));
        let mut kept = Vec::new();
        for path in ["accepted", "named", "json", "image", "document", "marked", "empty", "gone"] {
            let record = live.get(&format!("{at}/{path}")).await;
            assert_eq!(record.final_url, Some(format!("{at}/{path}")), "{path}");
            kept.push((record.status, record.content_type.unwrap(), record.html, record.sent));
        }
        let sent = |answered, header: &str, body: Option<&str>| Sent { answered, type_header: Some(header.into()), body: body.map(str::to_owned), ..Sent::default() };
        let page = || Some("<p>Caf\u{e9}</p>".to_owned());
        assert_eq!(
            kept,
            [
                (200, "text/html".to_owned(), page(), sent(Some(202), "text/html", None)),
                (200, "text/html".to_owned(), page(), sent(None, "Text/HTML; Charset=\"UTF-8\"", None)),
                (415, "application/problem+json".to_owned(), None, sent(None, "application/problem+json", Some("{\"a\": 1}"))),
                (415, "image/png".to_owned(), None, sent(None, "image/png", None)),
                (
                    415,
                    "application/vnd.openxmlformats-officedocument.wordprocessingml.document".to_owned(),
                    None,
                    sent(None, "application/vnd.openxmlformats-officedocument.wordprocessingml.document", None)
                ),
                (200, "text/html".to_owned(), page(), Sent { bom: true, ..sent(None, "text/html;\tcharset=utf-8", None) }),
                (415, String::new(), None, sent(Some(204), "", Some(""))),
                (404, "text/html".to_owned(), None, Sent::default()),
            ]
        );
    }

    #[tokio::test]
    async fn a_pdfs_record_keeps_the_file() {
        use base64::Engine;
        let file = crate::pdf::of_text("A notice.\n\nIts second paragraph.");
        let at = serving(vec![answer("200 OK", "application/pdf", &file), answer("200 OK", "application/pdf", "%PDF-1.4\nno page in it")]).await;
        let live = local(Duration::from_secs(5));
        let kept = |record: &PageRecord| record.sent.pdf.as_deref().map(|pdf| base64::engine::general_purpose::STANDARD.decode(pdf).unwrap());
        let read = live.get(&format!("{at}/notice.pdf")).await;
        assert_eq!((read.status, read.document.as_deref(), kept(&read)), (200, Some("A notice.\n\nIts second paragraph."), Some(file)));
        let unread = live.get(&format!("{at}/scan.pdf")).await;
        assert_eq!((unread.status, unread.document.as_deref(), kept(&unread)), (415, None, Some(b"%PDF-1.4\nno page in it".to_vec())), "a file no text is read from is still the file");
    }

    #[test]
    fn a_header_names_its_charset_as_requests_reads_it() {
        let typed = |header: &str| Sent { type_header: Some(header.into()), ..Sent::default() }.typed().map(|(media, charset)| (media.to_owned(), charset.map(str::to_owned)));
        let named = |media: &str, charset: Option<&str>| Some((media.to_owned(), charset.map(str::to_owned)));
        assert_eq!(typed("text/html"), named("text/html", None));
        assert_eq!(typed(" Text/HTML ; Charset=\"UTF-8\""), named("Text/HTML", Some("UTF-8")));
        assert_eq!(typed("text/html;\tcharset=utf-8"), named("text/html", Some("utf-8")));
        assert_eq!(typed("text/html; charset="), named("text/html", Some("")));
        assert_eq!(typed("text/html; charset=utf-8; charset="), named("text/html", Some("")));
        assert_eq!(typed("text/html; charset"), named("text/html", None));
        assert_eq!(typed(""), named("", None));
        assert_eq!(Sent::default().typed(), None);
    }

    #[tokio::test]
    async fn a_request_that_got_no_answer_says_how_it_failed() {
        let again = |times: usize| vec![Some(b"HTTP/1.1 302 Found\r\nlocation: /again\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_vec()); times];
        let how = |record: PageRecord| (record.status, record.sent.unanswered);
        let shut = {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            format!("http://{}", listener.local_addr().unwrap())
        };

        let silent = serving(vec![None, None]).await;
        assert_eq!(how(local(Duration::from_millis(300)).get(&silent).await), (0, Some(Unanswered::ReadTimeout)));
        // Both of the recorder's attempts, each ended by the redirect past its client's limit of ten.
        let looping = serving(again(22)).await;
        assert_eq!(how(local(Duration::from_secs(5)).get(&looping).await), (0, Some(Unanswered::Redirects)));
        assert_eq!(how(local(Duration::from_secs(5)).get(&shut).await), (0, Some(Unanswered::Refused)));

        let moved = serving(vec![Some(format!("HTTP/1.1 302 Found\r\nlocation: {shut}/next?step=2\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").into_bytes()); 2]).await;
        let record = local(Duration::from_secs(5)).get(&format!("{moved}/start")).await;
        assert_eq!((record.sent.unanswered, record.final_url), (Some(Unanswered::Refused), Some(format!("{shut}/next?step=2"))));
        let stalls = serving(vec![Some(b"HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: 100\r\n\r\n<p>part".to_vec())]).await;
        let record = local(Duration::from_millis(300)).get(&format!("{stalls}/slow")).await;
        assert_eq!((record.status, record.sent.unanswered, record.final_url), (0, Some(Unanswered::BodyTimeout), Some(format!("{stalls}/slow"))));
    }

    /// The causes reqwest 0.13 gave on macOS 27 for badssl.com's hosts (2026-12-21), lowercased as
    /// [`unreached`] reads them, and rustls's own names for the same faults.
    #[test]
    fn a_failed_requests_causes_say_how_it_failed() {
        use std::io::ErrorKind;
        let connect = |causes: &str| unanswered(false, false, true, None, &format!("client error (connect)\n{causes}"));
        assert_eq!(connect("invalid peer certificate: other(othererror(\"“*.badssl.com” certificate is expired: -67818\"))"), Some(Unanswered::Expired));
        assert_eq!(connect("invalid peer certificate: expired"), Some(Unanswered::Expired));
        assert_eq!(connect("invalid peer certificate: other(othererror(\"“*.badssl.com” certificate is not trusted: -67843\"))"), Some(Unanswered::Untrusted));
        assert_eq!(connect("invalid peer certificate: unknownissuer"), Some(Unanswered::Untrusted));
        assert_eq!(connect("invalid peer certificate: notvalidforname"), Some(Unanswered::WrongName));
        // Windows' sentence for a refused connection, which only the error's kind says is one.
        let refused = "tcp connect error\nno connection could be made because the target machine actively refused it. (os error 10061)";
        assert_eq!(unanswered(false, false, true, Some(ErrorKind::ConnectionRefused), refused), Some(Unanswered::Refused));
        assert_eq!(unanswered(false, false, false, Some(ErrorKind::ConnectionReset), ""), Some(Unanswered::Reset));
        assert_eq!(connect("dns error\nerror resolving dns\nfailed to lookup address information: nodename nor servname provided, or not known"), None);
        assert_eq!(connect("invalid peer certificate: revoked"), None);
        assert_eq!(unanswered(false, true, true, Some(ErrorKind::TimedOut), "client error (connect)\noperation timed out"), Some(Unanswered::ConnectTimeout));
        assert_eq!(unanswered(false, true, false, None, "operation timed out"), Some(Unanswered::ReadTimeout));
        assert_eq!(unanswered(true, false, false, None, "too many redirects"), Some(Unanswered::Redirects));
    }

    #[test]
    fn a_bot_challenge_is_a_refusal() {
        let headers = |pairs: &[(&'static str, &'static str)]| {
            pairs.iter().map(|(k, v)| (reqwest::header::HeaderName::from_static(k), reqwest::header::HeaderValue::from_static(v))).collect::<reqwest::header::HeaderMap>()
        };
        assert!(challenged(&headers(&[("x-amzn-waf-action", "challenge")])));
        assert!(challenged(&headers(&[("cf-mitigated", "Challenge")])));
        assert!(challenged(&headers(&[("x-amzn-waf-action", "captcha")])));
        assert!(!challenged(&headers(&[("cf-mitigated", "managed")])));
        assert!(!challenged(&headers(&[])));
    }

    #[test]
    fn brave_results_become_hits() {
        let body = serde_json::json!({"web": {"results": [
            {"title": "The <strong>Widget</strong> Guide &amp; more", "url": "https://openlibrary.org/x", "description": "A <strong>guide</strong> by Sam&#x27;s", "page_age": "2024-03-12T10:00:00"},
            {"title": "Ad", "url": "https://www.bing.com/aclick?x", "description": "d"},
            {"title": "Old", "url": "https://example.org/", "description": "d", "age": "March 2, 2019"},
            {"title": "Relative", "url": "https://example.net/", "description": "d", "age": "2 days ago"},
        ]}});
        let hits = brave_hits(&body);
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0], SearchHit { title: "The Widget Guide & more".into(), url: "https://openlibrary.org/x".into(), snippet: "A guide by Sam's".into(), published: Some("2024-03-12".into()) });
        assert_eq!(hits[1].published.as_deref(), Some("2019-03-02"));
        assert_eq!(hits[2].published, None);
    }

    #[test]
    fn serper_results_become_hits() {
        let body = serde_json::json!({
            "searchParameters": {"q": "lantern keeper", "type": "search", "engine": "google"},
            "answerBox": {"title": "Not a result", "link": "https://example.com/answer"},
            "organic": [
                {"title": "The Widget  Guide - Open Library", "link": "https://openlibrary.org/x", "snippet": "A guide by Sam.", "date": "Mar 12, 2024", "position": 1},
                {"title": "The Widget Guide - Google Books", "link": "https://books.google.com/books/about/x?id=abc", "snippet": "d", "position": 2},
                {"title": "Dated in the snippet", "link": "https://example.org/", "snippet": "Dec 19, 2019 · Old news.", "position": 3},
                {"title": "Relative", "link": "https://example.net/", "snippet": "d", "date": "3 days ago", "position": 4},
                {"title": "No link", "snippet": "d", "position": 5},
            ],
        });
        let hits = serper_hits(&body);
        assert_eq!(hits.len(), 4, "the answer box and the result with no link are dropped");
        assert_eq!(hits[1].url, "https://books.google.com/books/about/x?id=abc", "Google's own pages are real results");
        assert_eq!(
            hits[0],
            SearchHit { title: "The Widget Guide - Open Library".into(), url: "https://openlibrary.org/x".into(), snippet: "A guide by Sam.".into(), published: Some("2024-03-12".into()) }
        );
        assert_eq!((hits[2].snippet.as_str(), hits[2].published.as_deref()), ("Old news.", Some("2019-12-19")));
        assert_eq!(hits[3].published, None, "a relative date would go stale in the snapshot");
    }

    #[test]
    fn each_keyed_search_names_its_key() {
        assert_eq!(SearchProvider::Keyless.key(), None);
        assert_eq!(SearchProvider::Serper.key().map(|k| (k.env_var(), k.as_str())), Some((Some("SERPER_API_KEY"), "serper")));
        assert_eq!(SearchProvider::Serper.with_key(Some("k".into())), Search::Serper(Some("k".into())));
        assert_eq!(LiveError::NoKey(SearchProvider::Serper.key().unwrap()).to_string(), "no Serper API key (set SERPER_API_KEY or save it in Mirage's Settings)");
        assert_eq!((Search::Serper(Some("k".into())).key(), Search::Brave(None).key(), Search::Keyless.key()), (Some("k"), None, None));
    }

    #[test]
    fn a_bad_search_setting_says_what_to_do() {
        assert_eq!(SearchConfigError::Unknown("bing".into()).to_string(), "MIRAGE_SEARCH is \"bing\"; it takes keyless (the default), brave or serper");
        let key = SearchProvider::Brave.key().unwrap();
        assert_eq!(
            SearchConfigError::NoKey { provider: SearchProvider::Brave, key, keys: "/home/keys.toml".into() }.to_string(),
            "MIRAGE_SEARCH=brave needs a Brave Search API key: set BRAVE_API_KEY, or save one in Mirage's Settings (/home/keys.toml), or unset MIRAGE_SEARCH to search without a key"
        );
    }

    #[test]
    fn a_keyed_search_takes_the_named_key_then_its_variable_then_the_files_default() {
        let dir = tempfile::tempdir().unwrap();
        let file = crate::keys::path(dir.path());
        std::fs::write(&file, "[brave.main]\nkey = \"from-file\"\ndefault = true\n[brave.spare]\nkey = \"spare\"\n").unwrap();
        let open = |picks: &[&str]| Selection::open(dir.path(), Picks::new(picks.iter().map(|p| Picks::parse_one(p).unwrap()).collect()).unwrap()).unwrap();
        let shell = |name: &str| (name == "BRAVE_API_KEY").then(|| " from-shell ".to_owned());
        let none = |_: &str| None;
        let brave = |key: &str| Search::Brave(Some(key.to_owned()));
        assert_eq!(search_with(SearchProvider::Brave, &open(&["brave=spare"]), shell), Ok((brave("spare"), Some(Source::File("spare".into())))));
        assert_eq!(search_with(SearchProvider::Brave, &open(&[]), shell), Ok((brave("from-shell"), Some(Source::Environment))));
        assert_eq!(search_with(SearchProvider::Brave, &open(&[]), none), Ok((brave("from-file"), Some(Source::File("main".into())))));
        assert_eq!(search_with(SearchProvider::Keyless, &open(&["brave=spare"]), shell), Ok((Search::Keyless, None)), "a search with no key takes none");
        assert_eq!(search_with(SearchProvider::Serper, &open(&[]), shell), Err(SearchConfigError::NoKey { provider: SearchProvider::Serper, key: Kind::Serper, keys: file.clone() }));
        std::fs::write(&file, "[brave.a]\nkey = \"1\"\n[brave.b]\nkey = \"2\"\n").unwrap();
        let unclear = search_with(SearchProvider::Brave, &open(&[]), none).unwrap_err().to_string();
        assert!(unclear.starts_with("MIRAGE_SEARCH=brave needs a key: 2 Brave Search API keys are saved (a, b) and none is the default"), "{unclear}");
    }

    #[test]
    fn each_search_is_named_as_settings_save_it() {
        for p in SearchProvider::ALL {
            assert_eq!(serde_json::to_value(p).unwrap(), p.as_str());
        }
        assert_eq!(SearchProvider::ALL.map(SearchProvider::as_str), ["keyless", "brave", "serper"]);
    }
}
