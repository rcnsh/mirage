//! Keyless search, the way the Python version's `ddgs` did it: read a public search engine's
//! results page as a browser would, with no API key.
//!
//! Search engines answer a client whose TLS handshake isn't a browser's with a challenge or an
//! error, whatever its headers say, so requests go through `wreq` with Chrome's handshake (what
//! `ddgs` gets from `primp`). Of `ddgs`'s engines, only Yahoo answers reliably (December 2026):
//! DuckDuckGo's HTML endpoint challenges, Mojeek refuses, Brave's HTML page wraps every link in
//! a `/go/v1/` redirect, and Bing and Google are disabled in `ddgs` itself. Another engine is one
//! more entry in `ENGINES`.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use chrono::NaiveDateTime;
use regex::Regex;

use crate::html::{self, Document, NodeId, Selector};
use crate::live::{LiveError, MAX_RESULTS, clean_hit, usable};
use crate::store::SearchHit;

/// The most results pages one query reads.
const PAGES: usize = 3;

struct Engine {
    name: &'static str,
    /// The results page URL for a query, and for a later page given how many results the
    /// pages before it listed, which holds the results after those.
    url: fn(&str) -> String,
    next: fn(&str, usize) -> String,
    /// The hits on a results page, in order (unfiltered: [`results`] applies [`usable`] and the
    /// cap, and counts them first, for the next page's offset).
    parse: fn(&str) -> Vec<SearchHit>,
}

const ENGINES: &[Engine] = &[Engine { name: "Yahoo", url: yahoo_url, next: yahoo_next, parse: yahoo_hits }];

/// Keyless search across `ENGINES`, starting with the last one that answered.
pub struct Keyless {
    client: wreq::Client,
    start: AtomicUsize,
}

impl Default for Keyless {
    fn default() -> Self {
        Keyless::new()
    }
}

impl Keyless {
    pub fn new() -> Self {
        let client = wreq::Client::builder()
            .emulation(wreq_util::Emulation::Chrome137)
            // Yahoo sets a consent cookie on a redirect and wants it back.
            .cookie_store(true)
            .redirect(wreq::redirect::Policy::limited(10))
            .timeout(Duration::from_secs(20))
            .build()
            .expect("a default browser client builds");
        Keyless { client, start: AtomicUsize::new(0) }
    }

    /// Up to [`MAX_RESULTS`] hits for `query`. Every engine is tried, twice with a pause
    /// between rounds (a refusal is usually a rate limit); the first that returns a results page
    /// wins, even an empty one, since that is an answer. The error is the last engine's refusal.
    pub async fn search(&self, query: &str) -> Result<Vec<SearchHit>, LiveError> {
        let first = self.start.load(Ordering::Relaxed);
        let mut last = None;
        for round in 0..2 {
            if round > 0 {
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            for i in 0..ENGINES.len() {
                let at = (first + i) % ENGINES.len();
                match self.ask(&ENGINES[at], query).await {
                    Ok(hits) => {
                        self.start.store(at, Ordering::Relaxed);
                        return Ok(hits);
                    }
                    Err(e) => last = Some(e),
                }
            }
        }
        Err(last.unwrap_or(LiveError::Refused { engine: "every engine", detail: "none configured".into() }))
    }

    /// The first page's results, and the next pages' after them while there is room, up to
    /// [`PAGES`]: a page holds about seven, and a query is recorded with up to [`MAX_RESULTS`].
    /// A later page that fails, or adds nothing, ends it with the results so far.
    async fn ask(&self, engine: &Engine, query: &str) -> Result<Vec<SearchHit>, LiveError> {
        let refused = |detail: String| LiveError::Refused { engine: engine.name, detail };
        let (mut listed, mut hits) = self.page(engine, &(engine.url)(query)).await.map_err(refused)?;
        for _ in 1..PAGES {
            if hits.is_empty() || hits.len() >= MAX_RESULTS {
                break;
            }
            let Ok((more, next)) = self.page(engine, &(engine.next)(query, listed)).await else { break };
            let before = hits.len();
            for hit in next {
                if hits.len() < MAX_RESULTS && !hits.iter().any(|h| h.url == hit.url) {
                    hits.push(hit);
                }
            }
            listed += more;
            if more == 0 || hits.len() == before {
                break;
            }
        }
        Ok(hits)
    }

    /// One results page: how many results it listed, and the usable ones.
    async fn page(&self, engine: &Engine, url: &str) -> Result<(usize, Vec<SearchHit>), String> {
        let response = self.client.get(url).send().await.map_err(|e| e.to_string())?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(format!("HTTP {status}"));
        }
        let page = response.text().await.map_err(|e| e.to_string())?;
        results(engine, &page)
    }
}

/// How many results `page` lists and the usable ones, or why it isn't a results page.
fn results(engine: &Engine, page: &str) -> Result<(usize, Vec<SearchHit>), String> {
    let hits = (engine.parse)(page);
    // A challenge or an error page has no results and no "no results" text either.
    if hits.is_empty() && !says_no_results(page) {
        return Err("not a results page (a challenge or a changed layout)".into());
    }
    Ok((hits.len(), hits.into_iter().filter(|h| usable(&h.url)).take(MAX_RESULTS).collect()))
}

/// The page's visible text says there are no results (scripts, which can carry the same
/// strings in a translation table, don't count).
fn says_no_results(page: &str) -> bool {
    let doc = html::parse(page);
    let text = doc.strings(html::ROOT).concat();
    ["We did not find results for", "No results found for", "did not match any"].iter().any(|t| text.contains(t))
}

fn yahoo_url(query: &str) -> String {
    let q: String = percent_encoding::utf8_percent_encode(query, percent_encoding::NON_ALPHANUMERIC).to_string();
    format!("https://search.yahoo.com/search?p={q}")
}

/// A later Yahoo results page, given how many results the pages before it listed: the results
/// after those (Yahoo's `b` is the first result's rank, and a page lists about seven).
fn yahoo_next(query: &str, listed: usize) -> String {
    format!("{}&b={}", yahoo_url(query), listed + 1)
}

static YAHOO_RESULT: LazyLock<Selector> = LazyLock::new(|| Selector::parse("div.relsrch").expect("valid selector"));
static YAHOO_TITLE: LazyLock<Selector> = LazyLock::new(|| Selector::parse(".compTitle h3").expect("valid selector"));
static YAHOO_LINK: LazyLock<Selector> = LazyLock::new(|| Selector::parse(".compTitle a[href]").expect("valid selector"));
static YAHOO_TEXT: LazyLock<Selector> = LazyLock::new(|| Selector::parse(".compText").expect("valid selector"));

/// Yahoo's organic results (`div.relsrch`; its ads carry that class too but no `.compTitle`
/// link, so they drop out). Links go through
/// `rd.search.yahoo.com/…/RU=<url>/RK=…`, so the real URL comes out of `RU`.
fn yahoo_hits(page: &str) -> Vec<SearchHit> {
    let doc = html::parse(page);
    YAHOO_RESULT
        .select(&doc, html::ROOT)
        .into_iter()
        .filter_map(|item| {
            let link = YAHOO_LINK.select(&doc, item).into_iter().next()?;
            let href = doc.element(link)?.get("href")?;
            let url = yahoo_target(&href).unwrap_or(href);
            let title = YAHOO_TITLE.select(&doc, item).into_iter().next().map(|n| text(&doc, n)).unwrap_or_default();
            let snippet = YAHOO_TEXT.select(&doc, item).into_iter().next().map(|n| text(&doc, n)).unwrap_or_default();
            Some(relative_date(clean_hit(&url, &title, &snippet), chrono::Local::now().naive_local()))
        })
        .collect()
}

/// The URL a Yahoo redirect link points at.
fn yahoo_target(href: &str) -> Option<String> {
    let (_, rest) = href.split_once("/RU=")?;
    let encoded = rest.split("/RK=").next()?.split("/RS=").next()?;
    // Percent-decoding only: a `+` in a URL is a `+` (a space arrives as `%20`).
    Some(percent_encoding::percent_decode_str(encoded).decode_utf8_lossy().into_owned())
}

static RELATIVE_DATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d{1,3}) (minute|hour|day|week|month|year)s? ago · ").expect("valid regex"));

/// A snippet that starts `6 days ago · ` would say so forever once frozen; the date it means
/// (from `now`, when it was recorded) goes to `published` instead, as a dated one does.
fn relative_date(mut hit: SearchHit, now: NaiveDateTime) -> SearchHit {
    let Some(m) = RELATIVE_DATE.captures(&hit.snippet) else { return hit };
    let n: u32 = m[1].parse().unwrap_or(0);
    let then = match &m[2] {
        "minute" => Some(now - chrono::Duration::minutes(n.into())),
        "hour" => Some(now - chrono::Duration::hours(n.into())),
        "day" => now.checked_sub_days(chrono::Days::new(n.into())),
        "week" => now.checked_sub_days(chrono::Days::new(u64::from(n) * 7)),
        "month" => now.checked_sub_months(chrono::Months::new(n)),
        _ => now.checked_sub_months(chrono::Months::new(n * 12)),
    };
    let Some(then) = then else { return hit };
    let len = m[0].len();
    hit.published = Some(then.date().to_string());
    hit.snippet = hit.snippet[len..].to_string();
    hit
}

/// An element's text with whitespace collapsed, as `ddgs` joins it.
fn text(doc: &Document, n: NodeId) -> String {
    crate::py::collapse_ws(&doc.strings(n).concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    const YAHOO: &str = include_str!("../../../tests/fixtures/yahoo_search.html");

    #[test]
    fn yahoo_results_become_hits() {
        let (listed, hits) = results(&ENGINES[0], YAHOO).unwrap();
        let urls: Vec<&str> = hits.iter().map(|h| h.url.as_str()).collect();
        assert_eq!(urls.len(), 4);
        // The second page starts after every result the first listed, usable or not.
        assert!(listed >= urls.len());
        assert!(yahoo_next("q", listed).ends_with(&format!("&b={}", listed + 1)));
        assert!(urls[0].starts_with("https://www.amazon.com/The-Lantern-Keeper/dp/"), "{urls:?}");
        assert_eq!(urls[1], "https://www.novelflow.app/novel/the-lantern-keeper_74826168");
        assert_eq!(hits[1].title, "The Lantern Keeper - Read Online Free by RUTH NKANG | NovelFlow");
        // The date Yahoo puts before a snippet becomes the hit's date, as Bing's did through ddgs.
        assert!(hits[1].snippet.starts_with("The Lantern Keeper by RUTH NKANG. Read this Fantasy novel"), "{}", hits[1].snippet);
        assert_eq!(hits[1].published.as_deref(), Some("2026-10-04"));
        assert_eq!(hits[0].published, None);
        assert_eq!(hits[3].title, "The Lantern Keeper: The First Light by Elsie Rowan | Goodreads");
    }

    #[test]
    fn a_challenge_is_a_refusal_and_no_results_is_an_answer() {
        let challenge = "<html><body>Unfortunately, bots use DuckDuckGo too. Select all squares containing a duck</body></html>";
        assert!(results(&ENGINES[0], challenge).is_err());
        let none = "<html><body><p>We did not find results for: zzqx</p></body></html>";
        assert_eq!(results(&ENGINES[0], none).unwrap().1, Vec::new());
        // The same words in a script (a translation table) aren't the page saying so.
        let changed = "<html><body><script>var t = {none: 'No results found for'};</script><div>new layout</div></body></html>";
        assert!(results(&ENGINES[0], changed).is_err());
        // A Yahoo tracking link that isn't a redirect to a page drops out.
        let tracked = r#"<div class="relsrch"><div class="compTitle"><a href="https://r.search.yahoo.com/cbclk/x"><h3>Ad</h3></a></div></div><div class="relsrch"><div class="compTitle"><a href="https://example.org/"><h3>Real</h3></a></div></div>"#;
        assert_eq!(results(&ENGINES[0], tracked).unwrap().1.iter().map(|h| h.url.as_str()).collect::<Vec<_>>(), ["https://example.org/"]);
    }

    #[test]
    fn a_relative_date_becomes_the_hits_date() {
        let now = chrono::NaiveDate::from_ymd_opt(2026, 12, 16).unwrap().and_hms_opt(0, 30, 0).unwrap();
        let hit = |s: &str| relative_date(clean_hit("https://example.org/", "T", s), now);
        let h = hit("6 days ago · Start with Project Gutenberg");
        assert_eq!((h.published.as_deref(), h.snippet.as_str()), (Some("2026-12-10"), "Start with Project Gutenberg"));
        assert_eq!(hit("2 weeks ago · x").published.as_deref(), Some("2026-12-02"));
        assert_eq!(hit("10 minutes ago · x").published.as_deref(), Some("2026-12-16"));
        assert_eq!(hit("1 hour ago · x").published.as_deref(), Some("2026-12-15"), "an hour before 00:30 is yesterday");
        assert_eq!(hit("3 months ago · x").published.as_deref(), Some("2026-09-16"));
        assert_eq!(hit("1 year ago · x").published.as_deref(), Some("2025-12-16"));
        let h = hit("Days ago · x");
        assert_eq!((h.published, h.snippet.as_str()), (None, "Days ago · x"));
    }

    #[test]
    fn yahoo_redirects_unwrap() {
        let href = "https://rd.search.yahoo.com/_ylt=A;_ylu=B/RV=2/RE=1/RO=10/RU=https%3a%2f%2fexample.org%2fa%3fb%3dc+d%20e/RK=2/RS=x-";
        assert_eq!(yahoo_target(href).as_deref(), Some("https://example.org/a?b=c+d e"));
        assert_eq!(yahoo_target("https://example.org/"), None);
        assert_eq!(yahoo_url("a b&c"), "https://search.yahoo.com/search?p=a%20b%26c");
    }
}
