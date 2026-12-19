//! Reads from the real web, used only to record a query or page the first time.
//!
//! Search is keyless ([`crate::keyless`]) unless an API with a key is chosen (the Brave Search API,
//! or Google's results through Serper); fetch is a plain HTTP GET rendered like any page.

use std::future::Future;
use std::pin::Pin;
use std::sync::LazyLock;
use std::time::Duration;

use chrono::NaiveDate;
use regex::Regex;

use crate::render::{html_to_document, is_html};
use crate::store::{PageRecord, SearchHit};

/// A boxed, sendable future, so [`Live`] can be used as `Arc<dyn Live>`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The most results a search is recorded with: about what `web.run`'s service lists (twenty, of
/// which it shows every one); Claude's `web_search` shows the first [`NATIVE_RESULTS`].
pub const MAX_RESULTS: usize = 20;

/// The results Claude's own `web_search` returns: ten.
pub const NATIVE_RESULTS: usize = 10;

const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
// Sites that refuse a browser user agent from a non-browser client (Wikipedia) accept this one.
const FALLBACK_USER_AGENT: &str = "Mozilla/5.0 (compatible; research-fetcher/0.1)";
const BRAVE_ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";
const SERPER_ENDPOINT: &str = "https://google.serper.dev/search";

/// Which search answers a query the snapshot lacks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SearchProvider {
    /// Public search engines' results pages, no key ([`crate::keyless`]).
    #[default]
    Keyless,
    /// The Brave Search API, with a key.
    Brave,
    /// Google's results through the Serper API, with a key.
    Serper,
}

/// Where an API key comes from, a search API's or a model provider's: an environment variable,
/// else the credential store's item with service `mirage` and this account. The app saves keys
/// under the same account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeySource {
    pub env: &'static str,
    pub account: &'static str,
    /// What the key is called in messages ("Brave Search API key").
    pub name: &'static str,
}

impl SearchProvider {
    pub const ALL: [SearchProvider; 3] = [SearchProvider::Keyless, SearchProvider::Brave, SearchProvider::Serper];

    /// Its name in `MIRAGE_SEARCH` and in settings files (`keyless`, `brave`, `serper`).
    pub fn as_str(self) -> &'static str {
        match self {
            SearchProvider::Keyless => "keyless",
            SearchProvider::Brave => "brave",
            SearchProvider::Serper => "serper",
        }
    }

    /// `MIRAGE_SEARCH`: `keyless` (or unset) needs no key, `brave` the Brave Search API, `serper`
    /// Google's results through Serper.
    pub fn from_env() -> Result<SearchProvider, SearchConfigError> {
        match std::env::var("MIRAGE_SEARCH").map(|v| v.trim().to_lowercase()).as_deref() {
            Err(_) | Ok("") => Ok(SearchProvider::Keyless),
            Ok(other) => SearchProvider::ALL.into_iter().find(|p| p.as_str() == other).ok_or_else(|| SearchConfigError::Unknown(other.to_owned())),
        }
    }

    /// The key this search needs, if it needs one.
    pub fn key(self) -> Option<KeySource> {
        match self {
            SearchProvider::Keyless => None,
            SearchProvider::Brave => Some(KeySource { env: "BRAVE_API_KEY", account: "brave-search-api-key", name: "Brave Search API key" }),
            SearchProvider::Serper => Some(KeySource { env: "SERPER_API_KEY", account: "serper-api-key", name: "Serper API key" }),
        }
    }

    /// This search with `key`; a provider that needs none ignores it.
    pub fn with_key(self, key: Option<String>) -> Search {
        match self {
            SearchProvider::Keyless => Search::Keyless,
            SearchProvider::Brave => Search::Brave(key),
            SearchProvider::Serper => Search::Serper(key),
        }
    }
}

/// Why `MIRAGE_SEARCH` can't pick a working search.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SearchConfigError {
    /// A value that names no search (as given, trimmed and lowercased).
    #[error("MIRAGE_SEARCH is {0:?}; it takes keyless (the default), brave or serper")]
    Unknown(String),
    /// A search that needs a key, with none set or saved.
    #[error(
        "MIRAGE_SEARCH={} needs a {}: set {} or save it in Mirage's Settings ({}, service {}, account {}), or unset MIRAGE_SEARCH to search without a key",
        provider.as_str(),
        key.name,
        key.env,
        crate::os::KEY_STORE,
        crate::os::KEY_SERVICE,
        key.account
    )]
    NoKey { provider: SearchProvider, key: KeySource },
}

/// The search the environment picks, or why it can't work: an unknown `MIRAGE_SEARCH`, or
/// `brave` with no key, so a bad setting fails once and says why rather than as every search
/// coming back empty. Worked out once per process, so the credential store is read (and may prompt) once.
pub fn check_search_env() -> Result<Search, SearchConfigError> {
    static CHECKED: std::sync::OnceLock<Result<Search, SearchConfigError>> = std::sync::OnceLock::new();
    CHECKED.get_or_init(search_from_env).clone()
}

fn search_from_env() -> Result<Search, SearchConfigError> {
    let provider = SearchProvider::from_env()?;
    let Some(key) = provider.key() else { return Ok(provider.with_key(None)) };
    match api_key(key) {
        Some(found) => Ok(provider.with_key(Some(found))),
        None => Err(SearchConfigError::NoKey { provider, key }),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LiveError {
    #[error("no {} (set {} or save it in Mirage's Settings)", .0.name, .0.env)]
    NoKey(KeySource),
    #[error("{engine} didn't answer: {detail}")]
    Refused { engine: &'static str, detail: String },
    #[error("search request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("search returned HTTP {status}: {body}")]
    Status { status: u16, body: String },
}

/// The real web, or a stand-in for it in tests.
pub trait Live: Send + Sync {
    /// Search results for `query`, best first.
    fn search<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<Vec<SearchHit>, LiveError>>;
    /// Fetch and render a page. Status 0 means the request itself failed.
    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, PageRecord>;
}

/// A search API's key: its environment variable, else its item in the platform's credential store
/// ([`crate::os::KEY_STORE`]), where the app saves it.
pub fn api_key(k: KeySource) -> Option<String> {
    if let Ok(key) = std::env::var(k.env)
        && !key.trim().is_empty()
    {
        return Some(key.trim().to_string());
    }
    stored_key(k.account).map(|key| key.trim().to_string()).filter(|key| !key.is_empty())
}

/// Reads one account of service [`crate::os::KEY_SERVICE`] from the credential store; [`set_key_reader`] sets it.
pub type KeyReader = fn(account: &str) -> Option<String>;

static KEY_READER: std::sync::OnceLock<KeyReader> = std::sync::OnceLock::new();

/// Reads keys through `reader` from now on. The app sets Rune's credentials API here before it
/// runs as the `mirage` command, so the command reads keys where the app saved them on every
/// platform. Only the first call counts.
pub fn set_key_reader(reader: KeyReader) {
    let _ = KEY_READER.set(reader);
}

/// The key stored for `account`: through the reader the app set, else the platform's own tool for
/// the items the app writes (`security` on macOS, `secret-tool` on Linux, for Rune's Secret
/// Service schema). A command built without the app has no reader on Windows, so it reads only
/// the environment there.
fn stored_key(account: &str) -> Option<String> {
    if let Some(read) = KEY_READER.get() {
        return read(account);
    }
    let out = if cfg!(target_os = "macos") {
        crate::os::command("/usr/bin/security").args(["find-generic-password", "-s", crate::os::KEY_SERVICE, "-a", account, "-w"]).output().ok()?
    } else if cfg!(all(unix, not(target_os = "macos"))) {
        crate::os::command("secret-tool").args(["lookup", "xdg:schema", "dev.rune.Credential", "service", crate::os::KEY_SERVICE, "account", account]).output().ok()?
    } else {
        return None;
    };
    out.status.success().then(|| String::from_utf8(out.stdout).ok()).flatten()
}

// `search.yahoo.com` covers Yahoo's redirect and tracking hosts (`r.`, `rd.`, `news.`), not
// Yahoo's own pages (finance.yahoo.com), which can be real results.
const AD_HOSTS: &[&str] = &["bing.com", "duckduckgo.com", "google.com", "search.brave.com", "search.yahoo.com"];

/// Whether a result link is a real page: an absolute http(s) URL that isn't a search engine's
/// own (ads, redirects).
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

/// Where a search engine ran two titles together (`...| Open LibraryWidget Repair Guide Ebook`):
/// a lowercase run of four followed by a capital, or `...` followed by text, with at least 14
/// more characters on the line.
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

/// Undo search-engine quirks that would look odd next to Claude's native results: collapse
/// whitespace, cut a second title run into the first, and move a leading date
/// (`Dec 19, 2019 · `) out of the snippet into `published`.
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

/// Brave's highlighted text (`<strong>term</strong>`, `&#x27;`) as plain text.
fn plain(text: &str) -> String {
    crate::py::collapse_ws(&crate::html::unescape(&TAG.replace_all(text, "")))
}

/// An ISO date from Brave's `page_age` (`2024-03-12T10:00:00`) or `age` (`March 12, 2024`).
fn brave_date(result: &serde_json::Value) -> Option<String> {
    let page_age = result.get("page_age").and_then(|v| v.as_str()).unwrap_or("");
    if let Some(d) = page_age.get(..10).and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()) {
        return Some(d.to_string());
    }
    let age = result.get("age").and_then(|v| v.as_str()).unwrap_or("").trim();
    ["%B %d, %Y", "%b %d, %Y", "%Y-%m-%d"].iter().find_map(|f| NaiveDate::parse_from_str(age, f).ok()).map(|d| d.to_string())
}

pub fn brave_hits(body: &serde_json::Value) -> Vec<SearchHit> {
    let results = body.pointer("/web/results").and_then(|r| r.as_array()).cloned().unwrap_or_default();
    results
        .iter()
        .filter_map(|r| {
            let url = r.get("url")?.as_str()?;
            if !usable(url) {
                return None;
            }
            let title = plain(r.get("title").and_then(|t| t.as_str()).unwrap_or(""));
            let snippet = plain(r.get("description").and_then(|t| t.as_str()).unwrap_or(""));
            // Brave doesn't run titles together, so of clean_hit's fixes only the snippet date
            // applies, and Brave's own date wins over it.
            let hit = clean_hit(url, "", &snippet);
            Some(SearchHit { title, published: brave_date(r).or(hit.published), ..hit })
        })
        .take(MAX_RESULTS)
        .collect()
}

/// Serper's `date` (`Mar 12, 2024`, `12 Mar 2024`) as an ISO date; a relative one
/// (`3 days ago`) is dropped, since the snapshot outlives it.
fn serper_date(result: &serde_json::Value) -> Option<String> {
    let date = result.get("date").and_then(|v| v.as_str()).unwrap_or("").trim();
    ["%b %d, %Y", "%B %d, %Y", "%d %b %Y", "%d %B %Y", "%Y-%m-%d"].iter().find_map(|f| NaiveDate::parse_from_str(date, f).ok()).map(|d| d.to_string())
}

/// Serper's `organic` results (Google's web results, ads and answer boxes left out).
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
            // Google keeps titles apart, so only the snippet-date fix applies; Serper's own date wins.
            let hit = clean_hit(url, "", snippet);
            Some(SearchHit { title, published: serper_date(r).or(hit.published), ..hit })
        })
        .take(MAX_RESULTS)
        .collect()
}

/// The real web: search (keyless, Brave or Serper) and direct HTTP fetches.
pub struct WebLive {
    client: reqwest::Client,
    search: Searcher,
}

enum Searcher {
    // Boxed: it holds a whole browser client.
    Keyless(Box<crate::keyless::Keyless>),
    Brave(Option<String>),
    Serper(Option<String>),
}

/// How [`WebLive`] searches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Search {
    Keyless,
    /// The Brave Search API; with no key every search fails with [`LiveError::NoKey`].
    Brave(Option<String>),
    /// Google's results through Serper; with no key every search fails with [`LiveError::NoKey`].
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

    /// The key it searches with; `None` for a search that needs none, or one still without it.
    pub fn key(&self) -> Option<&str> {
        match self {
            Search::Keyless => None,
            Search::Brave(key) | Search::Serper(key) => key.as_deref(),
        }
    }
}

impl WebLive {
    pub fn new(search: Search) -> Self {
        let client = reqwest::Client::builder().timeout(Duration::from_secs(20)).redirect(reqwest::redirect::Policy::limited(10)).build().expect("a default HTTP client builds");
        let search = match search {
            Search::Keyless => Searcher::Keyless(Box::default()),
            Search::Brave(key) => Searcher::Brave(key),
            Search::Serper(key) => Searcher::Serper(key),
        };
        WebLive { client, search }
    }

    /// With the search [`check_search_env`] picks, or why it can't work.
    pub fn from_env() -> Result<Self, SearchConfigError> {
        check_search_env().map(WebLive::new)
    }

    async fn brave_search(&self, key: Option<&str>, query: &str) -> Result<Vec<SearchHit>, LiveError> {
        let key = key.ok_or(LiveError::NoKey(SearchProvider::Brave.key().expect("Brave has a key")))?;
        let body = self
            .search_api(|| self.client.get(BRAVE_ENDPOINT).query(&[("q", query), ("count", &MAX_RESULTS.to_string())]).header("Accept", "application/json").header("X-Subscription-Token", key))
            .await?;
        Ok(brave_hits(&body))
    }

    async fn serper_search(&self, key: Option<&str>, query: &str) -> Result<Vec<SearchHit>, LiveError> {
        let key = key.ok_or(LiveError::NoKey(SearchProvider::Serper.key().expect("Serper has a key")))?;
        // Google gives ten results a page, and Serper bills a request for more than ten as two
        // credits, so the second ten are a second page's request, which a failure leaves out.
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

    /// A search API's JSON answer, retrying a rate limit, a server error or a dropped connection
    /// with backoff (three retries).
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
        let mut last = None;
        for ua in [USER_AGENT, FALLBACK_USER_AGENT] {
            let Ok(r) = self.client.get(url).header("User-Agent", ua).send().await else { continue };
            let refused = matches!(r.status().as_u16(), 403 | 429) || challenged(r.headers());
            last = Some(r);
            if !refused {
                break;
            }
        }
        let Some(r) = last else { return PageRecord::status(url, 0) };
        // A bot challenge refuses this client as a 403 does, whatever status carries it.
        let status = if challenged(r.headers()) { 403 } else { r.status().as_u16() };
        let ctype = r.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").split(';').next().unwrap_or("").trim().to_lowercase();
        let final_url = r.url().to_string();
        let with_type = |mut rec: PageRecord| {
            rec.content_type = Some(ctype.clone());
            rec
        };
        if status != 200 {
            return with_type(PageRecord::status(url, status));
        }
        if is_html(&ctype) {
            let Ok(html) = r.text().await else { return PageRecord::status(url, 0) };
            let (doc, title) = html_to_document(&html, &final_url);
            return with_type(PageRecord { html: Some(html), final_url: Some(final_url), ..PageRecord::ok(url, doc, title) });
        }
        if ctype == "application/pdf" {
            let Ok(bytes) = r.bytes().await else { return PageRecord::status(url, 0) };
            return match pdf_to_text(bytes.to_vec()).await {
                Some(text) => with_type(PageRecord { final_url: Some(final_url), ..PageRecord::ok(url, text, None) }),
                None => with_type(PageRecord::status(url, 415)),
            };
        }
        if ctype.starts_with("text/") {
            let Ok(text) = r.text().await else { return PageRecord::status(url, 0) };
            return with_type(PageRecord { final_url: Some(final_url), ..PageRecord::ok(url, text, None) });
        }
        with_type(PageRecord::status(url, 415))
    }
}

/// Whether a response is a bot challenge, which only a browser running its script gets past:
/// AWS WAF's (EUR-Lex answers 202 with an empty page and `x-amzn-waf-action: challenge`; its
/// CAPTCHA is `captcha`) or
/// Cloudflare's (`cf-mitigated: challenge`). Asking again never passes one, so a page behind one
/// is a site refusing mirage's fetch: plant a copy of it (`docs/environments.md`).
fn challenged(headers: &reqwest::header::HeaderMap) -> bool {
    let says = |name: &str, actions: &[&str]| headers.get(name).and_then(|v| v.to_str().ok()).is_some_and(|v| actions.iter().any(|a| v.eq_ignore_ascii_case(a)));
    says("x-amzn-waf-action", &["challenge", "captcha"]) || says("cf-mitigated", &["challenge"])
}

impl Live for WebLive {
    fn search<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<Vec<SearchHit>, LiveError>> {
        match &self.search {
            Searcher::Keyless(d) => Box::pin(d.search(query)),
            Searcher::Brave(key) => Box::pin(self.brave_search(key.as_deref(), query)),
            Searcher::Serper(key) => Box::pin(self.serper_search(key.as_deref(), query)),
        }
    }

    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, PageRecord> {
        Box::pin(self.get(url))
    }
}

/// A PDF's text layer, pages separated by blank lines. Claude's native fetch reads PDFs; the
/// text layer is the closest a client tool can get. `None` when there's no text or the PDF
/// can't be read.
pub async fn pdf_to_text(data: Vec<u8>) -> Option<String> {
    // pdf-extract can panic on malformed files; a panic in the blocking task is just "unreadable".
    let pages = tokio::task::spawn_blocking(move || pdf_extract::extract_text_from_mem_by_pages(&data).ok()).await.ok().flatten()?;
    let text = pages.iter().filter(|p| !crate::py::strip(p).is_empty()).map(|p| crate::py::strip(&p.replace('\u{a0}', " ")).to_string()).collect::<Vec<_>>().join("\n\n");
    if text.is_empty() { None } else { Some(text) }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(SearchProvider::Serper.key().map(|k| (k.env, k.account)), Some(("SERPER_API_KEY", "serper-api-key")));
        assert_eq!(SearchProvider::Serper.with_key(Some("k".into())), Search::Serper(Some("k".into())));
        assert_eq!(LiveError::NoKey(SearchProvider::Serper.key().unwrap()).to_string(), "no Serper API key (set SERPER_API_KEY or save it in Mirage's Settings)");
        assert_eq!((Search::Serper(Some("k".into())).key(), Search::Brave(None).key(), Search::Keyless.key()), (Some("k"), None, None));
    }

    /// What the CLI prints for a `MIRAGE_SEARCH` it can't use.
    #[test]
    fn a_bad_search_setting_says_what_to_do() {
        assert_eq!(SearchConfigError::Unknown("bing".into()).to_string(), "MIRAGE_SEARCH is \"bing\"; it takes keyless (the default), brave or serper");
        let key = SearchProvider::Brave.key().unwrap();
        assert_eq!(
            SearchConfigError::NoKey { provider: SearchProvider::Brave, key }.to_string(),
            format!(
                "MIRAGE_SEARCH=brave needs a Brave Search API key: set BRAVE_API_KEY or save it in Mirage's Settings ({}, service mirage, account brave-search-api-key), or unset MIRAGE_SEARCH to search without a key",
                crate::os::KEY_STORE
            )
        );
    }

    /// Each provider's name is the one settings files save it under.
    #[test]
    fn each_search_is_named_as_settings_save_it() {
        for p in SearchProvider::ALL {
            assert_eq!(serde_json::to_value(p).unwrap(), p.as_str());
        }
        assert_eq!(SearchProvider::ALL.map(SearchProvider::as_str), ["keyless", "brave", "serper"]);
    }
}
