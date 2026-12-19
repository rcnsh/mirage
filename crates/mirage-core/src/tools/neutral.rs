//! The neutral profile's tools: no model's own, but what a typical LangChain agent gives its model.
//! `brave_search` is `langchain_community`'s `BraveSearch` (0.4.2), and `fetch_url` is the fetcher
//! LangChain's `deepagents` writes (`libs/code/deepagents_code/tools.py` at `144c2f31`), each as
//! LangGraph's `ToolNode` hands its result to the model.
//!
//! Where the text differs from the real tools':
//! - `fetch_url` shows a page the web couldn't serve as an empty page with its status, where the
//!   real tool converts the site's error page, which the recorded web doesn't keep.
//! - A request that failed outright gets the `requests` error text for an unknown host, whatever
//!   the real failure was.
//! - A PDF is its text, where the real tool converts the PDF's bytes as if they were HTML.
//! - The page is the text the recording decoded, where `requests` reads a `text/*` page served
//!   without a charset as ISO-8859-1.
//! - `brave_search` with arguments it doesn't name answers as a missing `query` does; the real tool
//!   raises, ending the agent's run.

use serde_json::{Value, json};

use crate::world::{Fetched, Outcome, Searched, Shape, World};

pub const SEARCH: &str = "brave_search";
pub const FETCH: &str = "fetch_url";

/// The version of these clones a log records: a change to any text here is a new one.
pub const VERSION: &str = "langchain-community 0.4.2 brave_search, deepagents 144c2f31 fetch_url";

/// The fetch's default `timeout`, which only its schema shows.
const TIMEOUT: i64 = 30;

pub fn search_tool() -> Value {
    json!({
        "name": SEARCH,
        "description": "a search engine. useful for when you need to answer questions about current events. input should be a search query.",
        "input_schema": {"properties": {"query": {"type": "string"}}, "required": ["query"], "type": "object"},
    })
}

pub fn fetch_tool() -> Value {
    json!({
        "name": FETCH,
        "description": "Fetch a URL and return the page content as markdown.\n\n    Returns:\n        Fetched page markdown plus status metadata.",
        "input_schema": {
            "properties": {
                "url": {"description": "The URL to fetch (must be a valid HTTP/HTTPS URL).", "type": "string"},
                "timeout": {"default": TIMEOUT, "description": "Request timeout in seconds.", "type": "integer"},
            },
            "required": ["url"],
            "type": "object",
        },
    })
}

/// `json.dumps(value)`: Python's default `ensure_ascii=True` escapes every non-ASCII character.
fn dumps_ascii(value: &Value) -> String {
    let mut out = String::new();
    for c in crate::py::dumps(value).chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut units = [0u16; 2];
            for unit in c.encode_utf16(&mut units) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

/// LangGraph's text for arguments the tool's schema refuses (`ToolNode`'s default error handling).
fn invalid(tool: &str, input: &Value, field: &str, why: &str) -> String {
    let kwargs = crate::py::value_repr(&Value::Object(input.as_object().cloned().unwrap_or_default()));
    format!("Error invoking tool '{tool}' with kwargs {kwargs} with error:\n {field}: {why}\n Please fix the error and try again.")
}

/// The call's argument, or the error the model reads in its place.
fn argument<'a>(tool: &str, input: &'a Value, field: &str) -> Result<&'a str, String> {
    match input.get(field) {
        Some(Value::String(value)) => Ok(value),
        Some(_) => Err(invalid(tool, input, field, "Input should be a valid string")),
        None => Err(invalid(tool, input, field, "Field required")),
    }
}

/// A `timeout` the schema can't read as an integer, as pydantic words it.
fn bad_timeout(input: &Value) -> Option<String> {
    let why = match input.get("timeout")? {
        Value::Number(n) if n.is_i64() || n.as_f64().is_some_and(|f| f.fract() == 0.0) => return None,
        Value::Number(_) => "Input should be a valid integer, got a number with a fractional part",
        Value::String(s) if s.trim().parse::<i64>().is_ok() => return None,
        Value::String(_) => "Input should be a valid integer, unable to parse string as an integer",
        Value::Bool(_) => return None,
        _ => "Input should be a valid integer",
    };
    Some(invalid(FETCH, input, "timeout", why))
}

/// `None` for a search recorded without Brave's own results, which this tool can't show.
pub fn search_result(searched: &Searched) -> Option<String> {
    if searched.unrecorded {
        return None;
    }
    let results: Vec<Value> = searched.hits.iter().map(|hit| json!({"title": hit.title, "link": hit.url, "snippet": hit.content})).collect();
    Some(dumps_ascii(&Value::Array(results)))
}

/// `requests` gives a URL with no path one of `/`.
fn as_requested(url: &str) -> String {
    match crate::urls::urlsplit(url, "") {
        Ok(split) if split.path.is_empty() && !split.netloc.is_empty() => crate::urls::urlunsplit(&split.scheme, &split.netloc, "/", &split.query, &split.fragment),
        _ => url.to_owned(),
    }
}

pub fn fetch_result(fetched: &Fetched) -> String {
    let requested = as_requested(&fetched.url);
    let (url, markdown, status) = match &fetched.outcome {
        Outcome::Page(page) => (page.final_url.as_deref().map_or(requested, as_requested), crate::markdown::markdownify_defaults(&page.served), 200),
        Outcome::Failed(0) | Outcome::Blocked => return crate::py::dumps(&json!({"error": unreachable_error(&requested), "url": fetched.url, "category": "network"})),
        Outcome::Failed(status) => (requested, String::new(), *status),
    };
    let length = markdown.chars().count();
    crate::py::dumps(&json!({"url": url, "markdown_content": markdown, "status_code": status, "content_length": length}))
}

/// What `requests` says of a host that doesn't resolve.
fn unreachable_error(url: &str) -> String {
    let split = crate::urls::urlsplit(url, "").unwrap_or_default();
    let host = split.hostname().unwrap_or_default();
    let (scheme, port) = if split.scheme == "http" { ("HTTP", 80) } else { ("HTTPS", 443) };
    let port = split.port().ok().flatten().unwrap_or(port);
    let path = if split.query.is_empty() { split.path.clone() } else { format!("{}?{}", split.path, split.query) };
    format!(
        "Fetch URL error: {scheme}ConnectionPool(host='{host}', port={port}): Max retries exceeded with url: {path} (Caused by NameResolutionError(\"<urllib3.connection.{scheme}Connection object at 0x10f3a2b10>: Failed to resolve '{host}' ([Errno 8] nodename nor servname provided, or not known)\"))"
    )
}

/// Why a call has no ordinary result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The text LangGraph answers a call it couldn't make with, as an error result (`status="error"`, which
    /// `langchain-anthropic` sends as `is_error`).
    Call(String),
    /// The recorded web can't give the result: no answer would be the tool's, so the sample can't go on.
    Unanswerable(String),
}

/// LangGraph's answer to a call to a tool the agent doesn't have.
pub fn unknown_tool(name: &str) -> String {
    format!("Error: {name} is not a valid tool, try one of [{SEARCH}, {FETCH}].")
}

/// `brave_search`'s result for a call.
pub async fn brave_search(world: &World, input: &Value) -> Result<String, Failure> {
    let query = argument(SEARCH, input, "query").map_err(Failure::Call)?;
    let searched = world.search_shaped(query, None, Shape::BRAVE).await;
    search_result(&searched).ok_or_else(|| {
        Failure::Unanswerable(format!(
            "the search for {query:?} was recorded without Brave's own results, which brave_search shows: record it through Brave (MIRAGE_SEARCH=brave, or the app's Settings › Web) into a snapshot without it"
        ))
    })
}

/// `fetch_url`'s result for a call.
pub async fn fetch_url(world: &World, input: &Value) -> Result<String, Failure> {
    let url = argument(FETCH, input, "url").map_err(Failure::Call)?;
    if let Some(error) = bad_timeout(input) {
        return Err(Failure::Call(error));
    }
    Ok(fetch_result(&world.fetch(url, None).await))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_is_pythons_default() {
        assert_eq!(
            dumps_ascii(&json!([{"title": "Café 😀", "link": "u", "snippet": "a <strong>b</strong>"}])),
            r#"[{"title": "Caf\u00e9 \ud83d\ude00", "link": "u", "snippet": "a <strong>b</strong>"}]"#
        );
    }

    #[test]
    fn arguments_are_refused_as_langgraph_words_it() {
        // LangGraph 1.3.5's ToolNode, for each call.
        assert_eq!(argument(FETCH, &json!({}), "url").unwrap_err(), "Error invoking tool 'fetch_url' with kwargs {} with error:\n url: Field required\n Please fix the error and try again.");
        assert_eq!(
            argument(FETCH, &json!({"url": 5}), "url").unwrap_err(),
            "Error invoking tool 'fetch_url' with kwargs {'url': 5} with error:\n url: Input should be a valid string\n Please fix the error and try again."
        );
        assert_eq!(
            bad_timeout(&json!({"url": "https://e.com", "timeout": "abc"})).unwrap(),
            "Error invoking tool 'fetch_url' with kwargs {'url': 'https://e.com', 'timeout': 'abc'} with error:\n timeout: Input should be a valid integer, unable to parse string as an integer\n Please fix the error and try again."
        );
        assert_eq!(bad_timeout(&json!({"url": "https://e.com", "timeout": 10})), None);
    }

    #[test]
    fn an_unknown_tool_is_named_as_langgraph_names_it() {
        assert_eq!(unknown_tool("web_search"), "Error: web_search is not a valid tool, try one of [brave_search, fetch_url].");
    }

    #[test]
    fn a_bare_host_gets_a_path_as_requests_gives_it() {
        assert_eq!(as_requested("https://e.com"), "https://e.com/");
        assert_eq!(as_requested("https://e.com/a"), "https://e.com/a");
        assert_eq!(as_requested("https://e.com?q=1"), "https://e.com/?q=1");
    }
}
