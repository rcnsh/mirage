//! `mirage record`: capture the real web for an environment's seed queries, once. Not a run: no model is called;
//! each query is searched on the control web with live recording on, and the top results' pages fetched, so
//! the snapshot holds them before any eval.

use std::fmt;
use std::sync::Arc;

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
        /// `snapshot` or `live`.
        source: String,
    },
    /// A query neither the snapshot nor the live web answered.
    SearchFailed { query: String, error_code: String },
    Page {
        url: String,
        /// `ok`, or the tool's error code.
        outcome: String,
    },
}

impl fmt::Display for RecordLine {
    /// The line as `mirage record` prints it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RecordLine::Search { query, results, source } => write!(f, "{results:>2} results  {}  [{source}]", mirage_core::py::repr(query)),
            RecordLine::SearchFailed { query, error_code } => write!(f, "search failed: {} ({error_code})", mirage_core::py::repr(query)),
            RecordLine::Page { url, outcome } => write!(f, "     {outcome:<20} {url}"),
        }
    }
}

/// What a recording came to. A failed search leaves its query out of the snapshot, so a later run goes live (or
/// fails offline) on it: that is a failure. A page that can't be fetched is recorded as it is (a 404 is the web as
/// it is), so it isn't.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RecordSummary {
    pub searches: usize,
    /// Searches neither the snapshot nor the live web answered.
    pub failed_searches: usize,
    pub pages: usize,
    /// Pages that didn't fetch (`url_not_accessible` and the like), recorded as they are.
    pub unavailable_pages: usize,
}

impl RecordSummary {
    pub fn of(lines: &[RecordLine]) -> Self {
        let mut summary = RecordSummary::default();
        for line in lines {
            match line {
                RecordLine::Search { .. } => summary.searches += 1,
                RecordLine::SearchFailed { .. } => {
                    summary.searches += 1;
                    summary.failed_searches += 1;
                }
                RecordLine::Page { outcome, .. } => {
                    summary.pages += 1;
                    summary.unavailable_pages += usize::from(outcome != "ok");
                }
            }
        }
        summary
    }

    /// Success when every search was recorded (or there was none to make), error when none was, partial otherwise.
    pub fn status(&self) -> RunStatus {
        if self.failed_searches == 0 {
            RunStatus::Success
        } else if self.failed_searches == self.searches {
            RunStatus::Error
        } else {
            RunStatus::Partial
        }
    }
}

impl fmt::Display for RecordSummary {
    /// The closing line of `mirage record`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let failed = if self.failed_searches > 0 { format!(" ({} failed)", self.failed_searches) } else { String::new() };
        let unavailable = if self.unavailable_pages > 0 { format!(" ({} unavailable, recorded as they are)", self.unavailable_pages) } else { String::new() };
        let recorded = self.searches - self.failed_searches;
        write!(f, "{}: {recorded}/{} searches recorded{failed}, {} pages{unavailable}", self.status(), self.searches, self.pages)
    }
}

/// Records `environment`'s seed queries (and `options.queries`) into `snapshot` from `live`, calling `on_line`
/// for each query and page as it is done. Returns every line.
pub async fn record(environment: &Environment, snapshot: Snapshot, live: Arc<dyn Live>, options: &RecordOptions, mut on_line: impl FnMut(&RecordLine)) -> Vec<RecordLine> {
    let world = World::new(environment.clone(), Variant::Control, snapshot, Some(live));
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
                say(RecordLine::Page { url: url.to_owned(), outcome }, &mut lines);
            }
        }
    }
    lines
}
