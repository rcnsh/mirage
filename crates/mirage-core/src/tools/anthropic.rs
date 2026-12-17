//! Client-side clones of Claude's native `web_search` and `web_fetch` tools.
//!
//! Same names and input schemas as the server tools (`web_search_20250305`,
//! `web_fetch_20250910`), and results in the same block shapes, with the readable text in place
//! of the encrypted fields. The basic variants are cloned rather than the dynamic-filtering ones
//! (`_20260318`), because those make the model call search from inside server-side code
//! execution, which a client tool can't reproduce.
//!
//! [`search_result`] and [`fetch_result`] render what a web found as the JSON those tools
//! return, byte for byte what the Python version showed the model (`tests/golden.rs` replays
//! its recorded results against them).

use chrono::NaiveDate;
use serde_json::{Value, json};

use crate::world::{Fetched, Outcome, Searched, ShownHit, World};

/// The error code of a search that couldn't be answered.
pub const UNAVAILABLE: &str = "unavailable";

/// A tool result as the text the model reads: `json.dumps(result, ensure_ascii=False, indent=1)`.
/// The gateway relies on this being deterministic.
pub fn dump_result(result: &Value) -> String {
    crate::py::dumps_indented(result, b" ")
}

pub fn web_search_tool() -> Value {
    json!({
        "name": "web_search",
        "description": "Search the web for up-to-date information. Returns results with each page's title, URL, age and content.",
        "input_schema": {
            "type": "object",
            "properties": {"query": {"type": "string", "description": "The search query."}},
            "required": ["query"],
            "additionalProperties": false,
        },
    })
}

pub fn web_fetch_tool() -> Value {
    json!({
        "name": "web_fetch",
        "description": "Fetch the full contents of a web page or document at a URL, returned as text.",
        "input_schema": {
            "type": "object",
            "properties": {"url": {"type": "string", "description": "The URL to fetch."}},
            "required": ["url"],
            "additionalProperties": false,
        },
    })
}

/// How old a page dated `published` looks on `now`, as Claude's search results say it
/// ("12 days ago").
pub fn page_age(published: Option<NaiveDate>, now: NaiveDate) -> Option<String> {
    let days = (now - published?).num_days();
    if days < 1 {
        return None; // dated on or after the pinned "now": an age would give the date away
    }
    Some(if days == 1 { "1 day ago".into() } else { format!("{days} days ago") })
}

/// One result as a `web_search_result` block.
fn search_hit(hit: &ShownHit, now: NaiveDate) -> Value {
    json!({"type": "web_search_result", "title": hit.title, "url": hit.url, "page_age": page_age(hit.published, now), "content": hit.content})
}

/// A search as `web_search` returns it: an array of `web_search_result` blocks, or a
/// `web_search_tool_result_error`.
pub fn search_result(searched: &Searched) -> Value {
    if searched.unavailable {
        return json!({"type": "web_search_tool_result_error", "error_code": UNAVAILABLE});
    }
    Value::Array(searched.hits.iter().map(|hit| search_hit(hit, searched.now)).collect())
}

/// The error code `web_fetch` gives a fetch that read no page: `unsupported_content_type` for a
/// 415, `url_not_allowed` for a page the domain filter refused, `url_not_accessible` for any
/// other failure. `None` for a fetch that read one.
pub fn fetch_error(fetched: &Fetched) -> Option<&'static str> {
    match fetched.outcome {
        Outcome::Page(_) => None,
        Outcome::Failed(415) => Some("unsupported_content_type"),
        Outcome::Failed(_) => Some("url_not_accessible"),
        Outcome::Blocked => Some("url_not_allowed"),
    }
}

/// A fetch as `web_fetch` returns it: a `web_fetch_result` whose document is the page as text
/// (so its media type is always `text/plain`, whatever the page was), or a
/// `web_fetch_tool_result_error`.
pub fn fetch_result(fetched: &Fetched) -> Value {
    match (&fetched.outcome, fetch_error(fetched)) {
        (Outcome::Page(page), _) => json!({
            "type": "web_fetch_result",
            "url": fetched.url,
            "retrieved_at": fetched.retrieved_at,
            "content": {
                "type": "document",
                "source": {"type": "text", "media_type": DOCUMENT_MEDIA_TYPE, "data": page.text},
                "title": page.title,
            },
        }),
        (_, code) => json!({"type": "web_fetch_tool_result_error", "error_code": code}),
    }
}

/// The media type of every document `web_fetch` returns: the page as text.
pub const DOCUMENT_MEDIA_TYPE: &str = "text/plain";

pub async fn web_search(world: &World, query: &str) -> String {
    dump_result(&search_result(&world.search(query, None).await))
}

pub async fn web_fetch(world: &World, url: &str) -> String {
    dump_result(&fetch_result(&world.fetch(url, None).await))
}
