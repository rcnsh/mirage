//! Client-side clones of Claude's `web_search_20250305` and `web_fetch_20250910`: their names, descriptions,
//! schemas and result blocks, with readable text in place of the encrypted fields.
//!
//! The descriptions and schemas are the service's own as its models quote them
//! (`tests/fixtures/anthropic_native_tool_descriptions.json`). Where the clones still differ from the service:
//!
//! - The service adds about 1,530 tokens outside `web_search`'s description when that tool is declared (the
//!   native tool counts 2,821 tokens against 1,287 for a client tool with its description). Its models decline
//!   to quote them, so the clone has none of it, and a model is never told to cite its search results.
//! - The date in `web_search`'s description is written as `December 21, 2026`; how the service writes a day
//!   before the 10th isn't recorded.
//! - The service fetches only a URL the conversation has shown (its user messages and earlier results), and
//!   answers any other, an empty one among them, `url_not_in_prior_context`; the clone fetches whatever URL it
//!   is given.
//! - An argument that isn't a string is answered `invalid_tool_input` on no recording: the service's models
//!   write a string whatever they are asked for.

use chrono::NaiveDate;
use serde_json::{Value, json};

use crate::world::{Fetched, Outcome, Searched, ShownHit, World};

pub const UNAVAILABLE: &str = Searched::UNAVAILABLE;

/// `json.dumps(result, ensure_ascii=False, indent=1)`. The gateway relies on this being
/// deterministic.
pub fn dump_result(result: &Value) -> String {
    crate::py::dumps_indented(result, b" ")
}

/// Which recording of the service the clones follow (their descriptions, and how they answer a call it refuses),
/// as a log records it: another is another measurement.
pub const VERSION: &str = "Claude's descriptions of 2026-12-21";

const SEARCH_DESCRIPTION: &str = include_str!("anthropic/web_search_description.md");
const FETCH_DESCRIPTION: &str = include_str!("anthropic/web_fetch_description.md");
/// Where the service writes the day it is asked.
const TODAY: &str = "{today}";

/// `today` is the day the model is told it is, which the service's description names too.
pub fn web_search_tool(today: NaiveDate) -> Value {
    let description = SEARCH_DESCRIPTION.trim_end().replace(TODAY, &today.format("%B %-d, %Y").to_string());
    tool("web_search", &description, "query", "Search query")
}

pub fn web_fetch_tool() -> Value {
    tool("web_fetch", FETCH_DESCRIPTION.trim_end(), "url", "The URL to fetch content from")
}

/// The keys in the order the models give them back in.
fn tool(name: &str, description: &str, param: &str, param_description: &str) -> Value {
    json!({
        "name": name,
        "description": description,
        "input_schema": {
            "properties": {param: {"description": param_description, "type": "string"}},
            "required": [param],
            "type": "object",
        },
    })
}

pub const INVALID_INPUT: &str = "invalid_tool_input";

/// `web_search`'s query where the call fits the tool's schema as the service checks it (that argument alone, a
/// string with more than spaces in it), else the result the service gives the call
/// (`tests/fixtures/anthropic_native_invalid_tool_input.json`).
pub fn query(input: &Value) -> Result<&str, Value> {
    only(input, "query").filter(|query| !query.trim().is_empty()).ok_or_else(|| json!({"type": "web_search_tool_result_error", "error_code": INVALID_INPUT}))
}

/// `web_fetch`'s URL, as [`query`] reads a search's. An empty one fits the schema: the service answers it as a
/// URL it hasn't been shown.
pub fn url(input: &Value) -> Result<&str, Value> {
    only(input, "url").ok_or_else(|| json!({"type": "web_fetch_tool_result_error", "error_code": INVALID_INPUT}))
}

fn only<'a>(input: &'a Value, name: &str) -> Option<&'a str> {
    input.as_object().filter(|arguments| arguments.len() == 1)?.get(name)?.as_str()
}

pub use crate::dates::page_age;

fn search_hit(hit: &ShownHit, now: NaiveDate) -> Value {
    json!({"type": "web_search_result", "title": hit.title.as_deref().map(shown_title), "url": hit.url, "page_age": page_age(hit.published, now), "content": hit.content})
}

/// Native search's titles never hold ` | `: where a page's title does, it shows the part before the first one
/// (`Rulemaking: Use of Consumer Reviews | Federal Trade Commission` is `Rulemaking: Use of Consumer Reviews`).
fn shown_title(title: &str) -> &str {
    match title.find(" | ") {
        Some(at) if at > 0 => &title[..at],
        _ => title,
    }
}

pub fn search_result(searched: &Searched) -> Value {
    if searched.unavailable {
        return json!({"type": "web_search_tool_result_error", "error_code": UNAVAILABLE});
    }
    Value::Array(searched.hits.iter().map(|hit| search_hit(hit, searched.now)).collect())
}

pub fn fetch_error(fetched: &Fetched) -> Option<&'static str> {
    fetched.outcome.error_code()
}

/// A fetch as the native tool returns it: a PDF as the file itself, in base64 and with no title, any other page
/// as its text.
pub fn fetch_result(fetched: &Fetched) -> Value {
    results(fetched).0
}

/// [`fetch_result`] for a reader that takes no file (a judge, a transcript): a PDF handed over as the file is
/// its text.
pub fn fetch_text(fetched: &Fetched) -> Value {
    let (result, read) = results(fetched);
    read.unwrap_or(result)
}

/// [`fetch_result`], and [`fetch_text`] where it differs. A PDF no text was read from is handed over as any
/// other, since the service hands the file over whatever it holds, and is a document with no text to a reader
/// of text.
fn results(fetched: &Fetched) -> (Value, Option<Value>) {
    let result = |source: Value, title: Option<&str>| {
        json!({
            "type": "web_fetch_result",
            "url": fetched.url,
            "retrieved_at": fetched.retrieved_at,
            "content": {"type": "document", "source": source, "title": title},
        })
    };
    let text = |data: &str| json!({"type": "text", "media_type": DOCUMENT_MEDIA_TYPE, "data": data});
    let file = |file: &str| json!({"type": "base64", "media_type": PDF_MEDIA_TYPE, "data": file});
    let Outcome::Page(page) = &fetched.outcome else {
        return match fetched.unread_pdf() {
            Some(kept) => (result(file(kept), None), Some(result(text(""), None))),
            None => (json!({"type": "web_fetch_tool_result_error", "error_code": fetch_error(fetched)}), None),
        };
    };
    match fetched.pdf() {
        Some(made) => (result(file(&made), None), Some(result(text(&page.text), None))),
        None => (result(text(&page.text), page.title.as_deref()), None),
    }
}

/// A result as the client tool gives it to the model.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientResult {
    pub text: String,
    /// The `document` block a fetched PDF is, which follows the text.
    pub document: Option<Value>,
}

/// `result` as the client tool's result holds it: its JSON as text, and a PDF's file as a `document` block
/// after the fields that aren't the file. The gateway relies on this being deterministic.
pub fn client_result(result: &Value) -> ClientResult {
    let content = &result["content"];
    if content["source"]["type"] != "base64" {
        return ClientResult { text: dump_result(result), document: None };
    }
    let head: serde_json::Map<String, Value> = result.as_object().into_iter().flatten().filter(|(key, _)| *key != "content").map(|(key, value)| (key.clone(), value.clone())).collect();
    ClientResult { text: dump_result(&Value::Object(head)), document: Some(json!({"type": "document", "source": content["source"]})) }
}

pub const DOCUMENT_MEDIA_TYPE: &str = "text/plain";
pub const PDF_MEDIA_TYPE: &str = "application/pdf";

pub async fn web_search(world: &World, query: &str) -> String {
    dump_result(&search_result(&world.search(query, None).await))
}

pub async fn web_fetch(world: &World, url: &str) -> Fetch {
    let (result, read) = results(&world.fetch(url, None).await);
    let given = client_result(&result);
    Fetch { text: read.map_or_else(|| given.text.clone(), |read| dump_result(&read)), given }
}

/// One `web_fetch` call's result.
#[derive(Debug, Clone, PartialEq)]
pub struct Fetch {
    pub given: ClientResult,
    /// The result for a reader that takes no file ([`fetch_text`]), which is `given`'s text unless a PDF was
    /// fetched.
    pub text: String,
}
