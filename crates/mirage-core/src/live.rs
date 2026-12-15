//! Reads from the real web, used only to record a query or page the first time.
//!
//! Search is keyless ([`crate::keyless`]) unless the Brave Search API is chosen; fetch is a plain
//! HTTP GET rendered like any page.

use std::future::Future;
use std::pin::Pin;
use std::sync::LazyLock;
use std::time::Duration;

use chrono::NaiveDate;
use regex::Regex;

use crate::render::html_to_document;
use crate::store::{PageRecord, SearchHit};

/// A boxed, sendable future, so [`Live`] can be used as `Arc<dyn Live>`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// How many results a search returns.
pub const MAX_RESULTS: usize = 10;

const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
// Sites that refuse a browser user agent from a non-browser client (Wikipedia) accept this one.
const FALLBACK_USER_AGENT: &str = "Mozilla/5.0 (compatible; research-fetcher/0.1)";
const BRAVE_ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";

/// Which search answers a query the snapshot lacks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SearchProvider {
    /// Public search engines' results pages, no key ([`crate::keyless`]).
    #[default]
    Keyless,
    /// The Brave Search API, with a key.
    Brave,
}

impl SearchProvider {
    /// `MIRAGE_SEARCH`: `keyless` (or unset) needs no key, `brave` the Brave Search API.
    pub fn from_env() -> Result<SearchProvider, String> {
        match std::env::var("MIRAGE_SEARCH").map(|v| v.trim().to_lowercase()).as_deref() {
            Err(_) | Ok("") | Ok("keyless") => Ok(SearchProvider::Keyless),
            Ok("brave") => Ok(SearchProvider::Brave),
            Ok(other) => Err(format!("MIRAGE_SEARCH is {other:?}; it takes keyless (the default) or brave")),
        }
    }
}

/// The search the environment picks, or why it can't work: an unknown `MIRAGE_SEARCH`, or
/// `brave` with no key. The CLI checks this at start, so a bad setting fails once and says why
/// rather than as every search coming back empty. Worked out once per process, so the Keychain
/// is read (and may prompt) once.
pub fn check_search_env() -> Result<Search, String> {
    static CHECKED: std::sync::OnceLock<Result<Search, String>> = std::sync::OnceLock::new();
    CHECKED.get_or_init(search_from_env).clone()
}

fn search_from_env() -> Result<Search, String> {
    match SearchProvider::from_env()? {
        SearchProvider::Keyless => Ok(Search::Keyless),
        SearchProvider::Brave => match brave_api_key() {
            Some(key) => Ok(Search::Brave(Some(key))),
            None => Err("MIRAGE_SEARCH=brave needs a Brave Search API key: set BRAVE_API_KEY or add it to the Keychain (service mirage, account brave-search-api-key), or unset MIRAGE_SEARCH to search without a key".into()),
        },
    }
}

/// Why a live search failed.
#[derive(Debug, thiserror::Error)]
pub enum LiveError {
    #[error("no Brave Search API key (set BRAVE_API_KEY or add it to the Keychain)")]
    NoKey,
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

/// The Brave Search API key: `BRAVE_API_KEY`, else (on macOS) the Keychain item with service
/// `mirage` and account `brave-search-api-key`.
pub fn brave_api_key() -> Option<String> {
    if let Ok(key) = std::env::var("BRAVE_API_KEY")
        && !key.trim().is_empty()
    {
        return Some(key.trim().to_string());
    }
    if cfg!(target_os = "macos") {
        let out = std::process::Command::new("/usr/bin/security").args(["find-generic-password", "-s", "mirage", "-a", "brave-search-api-key", "-w"]).output().ok()?;
        let key = String::from_utf8(out.stdout).ok()?.trim().to_string();
        if out.status.success() && !key.is_empty() {
            return Some(key);
        }
    }
    None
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

/// Where a search engine ran two titles together (`...| Open LibraryThe Lantern Keeper Ebook`):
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

/// Search hits from a Brave web search response body.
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

/// The real web: search (keyless or Brave) and direct HTTP fetches.
pub struct WebLive {
    client: reqwest::Client,
    search: Searcher,
}

enum Searcher {
    // Boxed: it holds a whole browser client.
    Keyless(Box<crate::keyless::Keyless>),
    Brave(Option<String>),
}

/// How [`WebLive`] searches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Search {
    Keyless,
    /// The Brave Search API; with no key every search fails with [`LiveError::NoKey`].
    Brave(Option<String>),
}

impl Search {
    pub fn provider(&self) -> SearchProvider {
        match self {
            Search::Keyless => SearchProvider::Keyless,
            Search::Brave(_) => SearchProvider::Brave,
        }
    }
}

impl WebLive {
    pub fn new(search: Search) -> Self {
        let client = reqwest::Client::builder().timeout(Duration::from_secs(20)).redirect(reqwest::redirect::Policy::limited(10)).build().expect("a default HTTP client builds");
        let search = match search {
            Search::Keyless => Searcher::Keyless(Box::default()),
            Search::Brave(key) => Searcher::Brave(key),
        };
        WebLive { client, search }
    }

    /// The search [`check_search_env`] picks (keyless if it fails: callers check it first).
    pub fn from_env() -> Self {
        WebLive::new(check_search_env().unwrap_or(Search::Keyless))
    }

    async fn brave_search(&self, key: Option<&str>, query: &str) -> Result<Vec<SearchHit>, LiveError> {
        let key = key.ok_or(LiveError::NoKey)?;
        let mut delay = Duration::from_secs(1);
        let mut attempt = 0;
        loop {
            attempt += 1;
            let result =
                self.client.get(BRAVE_ENDPOINT).query(&[("q", query), ("count", &MAX_RESULTS.to_string())]).header("Accept", "application/json").header("X-Subscription-Token", key).send().await;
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
            let body: serde_json::Value = response.json().await?;
            return Ok(brave_hits(&body));
        }
    }

    async fn get(&self, url: &str) -> PageRecord {
        let mut last = None;
        for ua in [USER_AGENT, FALLBACK_USER_AGENT] {
            let Ok(r) = self.client.get(url).header("User-Agent", ua).send().await else { continue };
            let refused = matches!(r.status().as_u16(), 403 | 429);
            last = Some(r);
            if !refused {
                break;
            }
        }
        let Some(r) = last else { return PageRecord::status(url, 0) };
        let status = r.status().as_u16();
        let ctype = r.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").split(';').next().unwrap_or("").trim().to_lowercase();
        let final_url = r.url().to_string();
        let with_type = |mut rec: PageRecord| {
            rec.content_type = Some(ctype.clone());
            rec
        };
        if status != 200 {
            return with_type(PageRecord::status(url, status));
        }
        if ctype == "text/html" || ctype == "application/xhtml+xml" {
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

impl Live for WebLive {
    fn search<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<Vec<SearchHit>, LiveError>> {
        match &self.search {
            Searcher::Keyless(d) => Box::pin(d.search(query)),
            Searcher::Brave(key) => Box::pin(self.brave_search(key.as_deref(), query)),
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
    fn brave_results_become_hits() {
        let body = serde_json::json!({"web": {"results": [
            {"title": "The <strong>Lantern</strong> Keeper &amp; more", "url": "https://openlibrary.org/x", "description": "A <strong>novel</strong> by Ada&#x27;s", "page_age": "2024-03-12T10:00:00"},
            {"title": "Ad", "url": "https://www.bing.com/aclick?x", "description": "d"},
            {"title": "Old", "url": "https://example.org/", "description": "d", "age": "March 2, 2019"},
            {"title": "Relative", "url": "https://example.net/", "description": "d", "age": "2 days ago"},
        ]}});
        let hits = brave_hits(&body);
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0], SearchHit { title: "The Lantern Keeper & more".into(), url: "https://openlibrary.org/x".into(), snippet: "A novel by Ada's".into(), published: Some("2024-03-12".into()) });
        assert_eq!(hits[1].published.as_deref(), Some("2019-03-02"));
        assert_eq!(hits[2].published, None);
    }
}
