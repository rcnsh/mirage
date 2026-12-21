//! Client-side clones of Claude's `web_search_20250305` and `web_fetch_20250910`: their names,
//! schemas and result blocks, with readable text in place of the encrypted fields.

use chrono::NaiveDate;
use serde_json::{Value, json};

use crate::world::{Fetched, Outcome, Searched, ShownHit, World};

pub const UNAVAILABLE: &str = Searched::UNAVAILABLE;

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

pub use crate::dates::page_age;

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

/// [`fetch_result`], and [`fetch_text`] where it differs.
fn results(fetched: &Fetched) -> (Value, Option<Value>) {
    let Outcome::Page(page) = &fetched.outcome else {
        return (json!({"type": "web_fetch_tool_result_error", "error_code": fetch_error(fetched)}), None);
    };
    let result = |source: Value, title: Option<&str>| {
        json!({
            "type": "web_fetch_result",
            "url": fetched.url,
            "retrieved_at": fetched.retrieved_at,
            "content": {"type": "document", "source": source, "title": title},
        })
    };
    let text = json!({"type": "text", "media_type": DOCUMENT_MEDIA_TYPE, "data": page.text});
    match fetched.pdf() {
        Some(file) => (result(json!({"type": "base64", "media_type": PDF_MEDIA_TYPE, "data": file}), None), Some(result(text, None))),
        None => (result(text, page.title.as_deref()), None),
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
