//! Client-side clones of Claude's `web_search_20250305` and `web_fetch_20250910`: their names,
//! schemas and result blocks, with readable text in place of the encrypted fields.
//!
//! [`search_result`] and [`fetch_result`] must stay byte for byte what the Python version showed
//! the model (`tests/golden.rs` replays its recorded results against them).

use chrono::NaiveDate;
use serde_json::{Value, json};

use crate::world::{Fetched, Outcome, Searched, ShownHit, World};

pub const UNAVAILABLE: &str = "unavailable";

/// `json.dumps(result, ensure_ascii=False, indent=1)`. The gateway relies on this being
/// deterministic.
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

pub fn page_age(published: Option<NaiveDate>, now: NaiveDate) -> Option<String> {
    let days = (now - published?).num_days();
    if days < 1 {
        return None; // dated on or after the pinned "now": an age would give the date away
    }
    Some(if days == 1 { "1 day ago".into() } else { format!("{days} days ago") })
}

fn search_hit(hit: &ShownHit, now: NaiveDate) -> Value {
    json!({"type": "web_search_result", "title": hit.title, "url": hit.url, "page_age": page_age(hit.published, now), "content": hit.content})
}

pub fn search_result(searched: &Searched) -> Value {
    if searched.unavailable {
        return json!({"type": "web_search_tool_result_error", "error_code": UNAVAILABLE});
    }
    Value::Array(searched.hits.iter().map(|hit| search_hit(hit, searched.now)).collect())
}

pub fn fetch_error(fetched: &Fetched) -> Option<&'static str> {
    match fetched.outcome {
        Outcome::Page(_) => None,
        Outcome::Failed(415) => Some("unsupported_content_type"),
        Outcome::Failed(_) => Some("url_not_accessible"),
        Outcome::Blocked => Some("url_not_allowed"),
    }
}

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

pub const DOCUMENT_MEDIA_TYPE: &str = "text/plain";

pub async fn web_search(world: &World, query: &str) -> String {
    dump_result(&search_result(&world.search(query, None).await))
}

pub async fn web_fetch(world: &World, url: &str) -> String {
    dump_result(&fetch_result(&world.fetch(url, None).await))
}
