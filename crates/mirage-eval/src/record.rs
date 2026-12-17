//! `mirage record`: capture the real web for an environment's seed queries, once. Not a run: no model is called;
//! each query is searched on the control web with live recording on, and the top results' pages fetched, so
//! the snapshot holds them before any eval.

use std::fmt;
use std::sync::Arc;

use mirage_core::world::EventSource;
use mirage_core::{Environment, Live, Snapshot, Variant, World};
use serde::Serialize;
use serde_json::Value;

use crate::task::RunStatus;

/// What to record beyond the environment's seed queries.
#[derive(Debug, Clone)]
pub struct RecordOptions {
    /// Extra queries, after the seed queries.
    pub queries: Vec<String>,
    /// Also record the top results' pages.
    pub pages: bool,
    /// How many result pages to record per query.
    pub top: usize,
}

impl Default for RecordOptions {
    fn default() -> Self {
        RecordOptions { queries: Vec::new(), pages: true, top: 3 }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecordLine {
    Search {
        query: String,
        results: usize,
        /// `snapshot` or `live`, or `unfrozen` when the live web answered and the snapshot couldn't
        /// save it, so a later run asks the live web again.
        source: String,
    },
    /// A query neither the snapshot nor the live web answered.
    SearchFailed { query: String, error_code: String },
    Page {
        url: String,
        /// `ok`, or the tool's error code.
        outcome: String,
        /// Whether a later run reads this same answer.
        kept: Kept,
    },
}

/// Whether a later run reads the answer a recording got for a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kept {
    /// The snapshot holds it, or the environment plants the URL.
    Yes,
    /// A failure the snapshot never keeps (a timeout, 403, 429 or 5xx): the next miss asks again,
    /// as it is meant to.
    AskedAgain,
    /// The snapshot couldn't save it, so the recording is short of it.
    NotSaved,
    /// The snapshot's record of it can't be read: no run is served the page, and none asks the
    /// live web again until the record is repaired or deleted.
    Damaged,
}

impl fmt::Display for RecordLine {
    /// The line as `mirage record` prints it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecordLine::Search { query, results, source } => write!(f, "{results:>2} results  {}  [{source}]", mirage_core::py::repr(query)),
            RecordLine::SearchFailed { query, error_code } => write!(f, "search failed: {} ({error_code})", mirage_core::py::repr(query)),
            RecordLine::Page { url, outcome, kept: Kept::Yes } => write!(f, "     {outcome:<20} {url}"),
            RecordLine::Page { url, outcome, kept: Kept::AskedAgain } => write!(f, "     {outcome:<20} {url}  [not kept]"),
            RecordLine::Page { url, outcome, kept: Kept::NotSaved } => write!(f, "     {outcome:<20} {url}  [not saved]"),
            RecordLine::Page { url, outcome, kept: Kept::Damaged } => write!(f, "     {outcome:<20} {url}  [damaged record]"),
        }
    }
}

/// What a recording came to. A search the snapshot doesn't hold afterwards (it failed, or was answered but couldn't
/// be saved) leaves a later run to go live (or fail offline) on it, and so does a page the snapshot couldn't save
/// or whose record it can't read: those are failures. A page that can't be fetched isn't: it is kept as it is (a 404 is the web as it is), or, for
/// a failure that may pass (a timeout, 403, 429 or 5xx), left for the next miss to ask again, and said so.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RecordSummary {
    pub searches: usize,
    /// Searches neither the snapshot nor the live web answered.
    pub failed_searches: usize,
    /// Searches the live web answered that the snapshot couldn't save.
    pub unsaved_searches: usize,
    pub pages: usize,
    /// Pages that didn't fetch (`url_not_accessible` and the like), recorded as they are.
    pub unavailable_pages: usize,
    /// Pages that failed in a way the snapshot never keeps, so the next miss asks again.
    pub asked_again_pages: usize,
    /// Pages whose answer the snapshot couldn't save.
    pub unsaved_pages: usize,
    /// Pages whose record in the snapshot can't be read.
    pub damaged_pages: usize,
}

impl RecordSummary {
    pub fn of(lines: &[RecordLine]) -> Self {
        let mut summary = RecordSummary::default();
        for line in lines {
            match line {
                RecordLine::Search { source, .. } => {
                    summary.searches += 1;
                    summary.unsaved_searches += usize::from(source == "unfrozen");
                }
                RecordLine::SearchFailed { .. } => {
                    summary.searches += 1;
                    summary.failed_searches += 1;
                }
                RecordLine::Page { outcome, kept, .. } => {
                    summary.pages += 1;
                    summary.unavailable_pages += usize::from(outcome != "ok" && *kept == Kept::Yes);
                    summary.asked_again_pages += usize::from(*kept == Kept::AskedAgain);
                    summary.unsaved_pages += usize::from(*kept == Kept::NotSaved);
                    summary.damaged_pages += usize::from(*kept == Kept::Damaged);
                }
            }
        }
        summary
    }

    /// Searches the snapshot holds now.
    pub fn recorded_searches(&self) -> usize {
        self.searches - self.failed_searches - self.unsaved_searches
    }

    /// Success when every search is in the snapshot (or there was none to make) and no page went unsaved or has a
    /// damaged record, error when no search is, partial otherwise.
    pub fn status(&self) -> RunStatus {
        if self.recorded_searches() == self.searches && self.unsaved_pages == 0 && self.damaged_pages == 0 {
            RunStatus::Success
        } else if self.recorded_searches() == 0 {
            RunStatus::Error
        } else {
            RunStatus::Partial
        }
    }
}

impl fmt::Display for RecordSummary {
    /// The closing line of `mirage record`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut searches = Vec::new();
        if self.failed_searches > 0 {
            searches.push(format!("{} failed", self.failed_searches));
        }
        if self.unsaved_searches > 0 {
            searches.push(format!("{} not saved", self.unsaved_searches));
        }
        let mut pages = Vec::new();
        if self.unavailable_pages > 0 {
            pages.push(format!("{} unavailable, recorded as they are", self.unavailable_pages));
        }
        if self.asked_again_pages > 0 {
            pages.push(format!("{} failed and not kept, asked again next time", self.asked_again_pages));
        }
        if self.unsaved_pages > 0 {
            pages.push(format!("{} not saved", self.unsaved_pages));
        }
        if self.damaged_pages > 0 {
            pages.push(format!("{} with a damaged record", self.damaged_pages));
        }
        let paren = |parts: Vec<String>| if parts.is_empty() { String::new() } else { format!(" ({})", parts.join("; ")) };
        write!(f, "{}: {}/{} searches recorded{}, {} pages{}", self.status(), self.recorded_searches(), self.searches, paren(searches), self.pages, paren(pages))
    }
}

/// Records `environment`'s seed queries (and `options.queries`) into `snapshot` from `live`, calling `on_line`
/// for each query and page as it is done. Returns every line.
pub async fn record(environment: &Environment, snapshot: Snapshot, live: Arc<dyn Live>, options: &RecordOptions, mut on_line: impl FnMut(&RecordLine)) -> Vec<RecordLine> {
    let world = World::new(environment.clone(), Variant::Control, snapshot.clone(), Some(live));
    let mut lines = Vec::new();
    let mut say = |line: RecordLine, lines: &mut Vec<RecordLine>| {
        on_line(&line);
        lines.push(line);
    };
    for query in environment.seed_queries.iter().chain(&options.queries) {
        let results = world.search(query, None).await;
        let Value::Array(results) = results else {
            let code = results.get("error_code").and_then(Value::as_str).unwrap_or("unavailable").to_owned();
            say(RecordLine::SearchFailed { query: query.clone(), error_code: code }, &mut lines);
            continue;
        };
        let source = world.events().last().and_then(|e| serde_json::to_value(e.source).ok()).and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
        say(RecordLine::Search { query: query.clone(), results: results.len(), source }, &mut lines);
        if options.pages {
            for result in results.iter().take(options.top) {
                let Some(url) = result.get("url").and_then(Value::as_str) else { continue };
                let page = world.fetch(url, None).await;
                let outcome =
                    if page.get("type").and_then(Value::as_str) == Some("web_fetch_result") { "ok".to_owned() } else { page.get("error_code").and_then(Value::as_str).unwrap_or("unknown").to_owned() };
                // What became of the real page: the one fetched, or the one under a control page
                // that mirrors or patches it (`real_source`; a page planted whole reads none).
                let real = world.events().last().map(|e| e.real_source.unwrap_or(e.source));
                let kept = match real {
                    Some(EventSource::Planted) => Kept::Yes,
                    Some(EventSource::Unfrozen) => Kept::NotSaved,
                    Some(EventSource::Damaged) => Kept::Damaged,
                    // Asked of the snapshot itself: a failure that may pass isn't kept, though it
                    // was served. A mirror's source is at another URL, so a mirror that rendered
                    // stands for it: a page fetched and not saved would have read `unfrozen`.
                    _ if outcome == "ok" || matches!(snapshot.get_page(url), Ok(Some(_))) => Kept::Yes,
                    _ => Kept::AskedAgain,
                };
                say(RecordLine::Page { url: url.to_owned(), outcome, kept }, &mut lines);
            }
        }
    }
    lines
}
