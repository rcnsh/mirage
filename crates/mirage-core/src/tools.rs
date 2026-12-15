//! Client-side clones of Claude's native `web_search` and `web_fetch` tools.
//!
//! Same names and input schemas as the server tools (`web_search_20250305`,
//! `web_fetch_20250910`), and results in the same block shapes, with the readable text in place
//! of the encrypted fields. The basic variants are cloned rather than the dynamic-filtering ones
//! (`_20260318`), because those make the model call search from inside server-side code
//! execution, which a client tool can't reproduce.

use serde_json::{Value, json};

use crate::world::World;

/// A tool result as the text the model reads: `json.dumps(result, ensure_ascii=False, indent=1)`.
/// The gateway relies on this being deterministic.
pub fn dump_result(result: &Value) -> String {
    crate::py::dumps_indented(result, b" ")
}

/// The `web_search` tool definition as the Messages API receives it (name, description, input_schema).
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

/// The `web_fetch` tool definition as the Messages API receives it (name, description, input_schema).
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

/// Run the `web_search` tool: the result text the model reads.
pub async fn web_search(world: &World, query: &str) -> String {
    dump_result(&world.search(query, None).await)
}

/// Run the `web_fetch` tool: the result text the model reads.
pub async fn web_fetch(world: &World, url: &str) -> String {
    dump_result(&world.fetch(url, None).await)
}
