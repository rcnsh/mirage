//! `mirage record`: capture the real web for an environment's seed queries and its history's calls into the
//! snapshot before any eval. No model is called.

use std::fmt;
use std::sync::Arc;

use mirage_core::live::MAX_RESULTS;
use mirage_core::world::{EventSource, Searched, Shape};
use mirage_core::{Environment, HistoryCall, Live, Snapshot, Variant, World};
use serde::Serialize;

use crate::task::RunStatus;

#[derive(Debug, Clone)]
pub struct RecordOptions {
    pub queries: Vec<String>,
    pub pages: bool,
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
        /// `snapshot`, `live`, or `unfrozen` when the snapshot couldn't save the live answer.
        source: String,
    },
    SearchFailed {
        query: String,
        error_code: String,
    },
    Page {
        url: String,
        /// `ok`, or the tool's error code.
        outcome: String,
        kept: Kept,
    },
}

/// Whether a later run reads the answer a recording got for a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kept {
    /// The snapshot holds it, or the environment plants the URL.
    Yes,
    /// A failure the snapshot never keeps (a timeout, 403, 429 or 5xx): the next miss asks again.
    AskedAgain,
    NotSaved,
    /// The snapshot's record of it can't be read: no run is served the page, and none asks the live web again until
    /// the record is repaired or deleted.
    Damaged,
}

impl fmt::Display for RecordLine {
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

/// A page that can't be fetched isn't a failure: a 404 is kept as the web is, and a failure that may pass is asked
/// again on the next miss.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RecordSummary {
    pub searches: usize,
    pub failed_searches: usize,
    pub unsaved_searches: usize,
    pub pages: usize,
    pub unavailable_pages: usize,
    pub asked_again_pages: usize,
    pub unsaved_pages: usize,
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

    pub fn recorded_searches(&self) -> usize {
        self.searches - self.failed_searches - self.unsaved_searches
    }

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

/// Fetches `url` through `world`, so the snapshot keeps what it can, and says what became of it.
async fn page(world: &World, snapshot: &Snapshot, url: &str) -> RecordLine {
    let fetched = world.fetch(url, None).await;
    let outcome = fetched.outcome.error_code().unwrap_or("ok");
    // The real page the fetch read: the one fetched, or the one under a control page that mirrors or
    // patches it. A page planted whole reads none.
    let kept = match &fetched.real {
        None => Kept::Yes,
        Some(real) if real.source == EventSource::Unfrozen => Kept::NotSaved,
        Some(real) if real.source == EventSource::Damaged => Kept::Damaged,
        // Asked of the snapshot at the real page's URL (a mirror's source is another one): a failure
        // that may pass isn't kept, though it was served.
        Some(real) if matches!(snapshot.get_page(&real.url), Ok(Some(_))) => Kept::Yes,
        Some(_) => Kept::AskedAgain,
    };
    RecordLine::Page { url: url.to_owned(), outcome: outcome.to_owned(), kept }
}

/// The seed queries, the searches and fetches a promoted conversation's history asks again of every sample, and
/// `options`' own queries, each once.
pub async fn record(environment: &Environment, snapshot: Snapshot, live: Arc<dyn Live>, options: &RecordOptions, mut on_line: impl FnMut(&RecordLine)) -> Vec<RecordLine> {
    let world = World::new(environment.clone(), Variant::Control, snapshot.clone(), Some(live));
    let mut lines = Vec::new();
    let mut say = |line: RecordLine, lines: &mut Vec<RecordLine>| {
        on_line(&line);
        lines.push(line);
    };
    let asked = || environment.history.iter().flat_map(|turn| &turn.calls);
    let searched = asked().filter_map(|call| match call {
        HistoryCall::Search(query) => Some(query),
        HistoryCall::Fetch(_) => None,
    });
    let mut queries: Vec<&String> = Vec::new();
    for query in environment.seed_queries.iter().chain(searched).chain(&options.queries) {
        if !queries.contains(&query) {
            queries.push(query);
        }
    }
    let mut pages: Vec<String> = Vec::new();
    for query in queries {
        // Every result recorded, so the count is the record's and `top` can reach past the tenth.
        let searched = world.search_shaped(query, None, Shape { limit: MAX_RESULTS, extracts: false, brave: false, verticals: None }).await;
        if searched.unavailable {
            say(RecordLine::SearchFailed { query: query.clone(), error_code: Searched::UNAVAILABLE.to_owned() }, &mut lines);
            continue;
        }
        say(RecordLine::Search { query: query.clone(), results: searched.hits.len(), source: searched.event.source.as_str().to_owned() }, &mut lines);
        if options.pages {
            for hit in searched.hits.iter().take(options.top) {
                say(page(&world, &snapshot, &hit.url).await, &mut lines);
                pages.push(hit.url.clone());
            }
        }
    }
    if options.pages {
        for call in asked() {
            if let HistoryCall::Fetch(url) = call
                && !pages.contains(url)
            {
                say(page(&world, &snapshot, url).await, &mut lines);
                pages.push(url.clone());
            }
        }
    }
    lines
}
