//! The neutral profile's tools: no model's own, but what a typical LangChain agent gives its model.
//! `brave_search` is `langchain_community`'s `BraveSearch` (0.4.2), and `fetch_url` is the fetcher
//! LangChain's `deepagents` writes (`libs/code/deepagents_code/tools.py` at `144c2f31`), each as
//! LangGraph's `ToolNode` hands its result to the model.
//!
//! Where the text differs from the real tools':
//! - A request that failed outright gets the tool's error for a host that doesn't resolve (macOS's
//!   wording), whatever the real failure was, and a failure status gets the standard reason phrase
//!   where the site may send its own.
//! - A URL is put in `requests`' form by lowercasing its scheme and host, giving an empty path `/`,
//!   removing dot segments and requoting it; the host isn't IDNA-encoded, and a URL whose parts
//!   `urllib` and urllib3 read differently isn't refused.
//! - A PDF is its text, where the real tool converts the PDF's bytes as if they were HTML.
//! - The page is the text the recording decoded, where `requests` reads a `text/*` page served
//!   without a charset as ISO-8859-1.
//! - Where the real tool raises, ending the agent's run (`brave_search` called without `query`, with
//!   another argument, or when the search fails), the sample can't go on ([`Failure::Unanswerable`]).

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
        // Python 3.14, which deepagents requires, strips a docstring's indentation.
        "description": "Fetch a URL and return the page content as markdown.\n\nReturns:\n    Fetched page markdown plus status metadata.",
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

/// `None` for a search recorded without Brave's own results, which this tool can't show, or that the web
/// couldn't answer, where the real tool raises.
pub fn search_result(searched: &Searched) -> Option<String> {
    if searched.unrecorded || searched.unavailable {
        return None;
    }
    let results: Vec<Value> = searched.hits.iter().map(|hit| json!({"title": hit.title, "link": hit.url, "snippet": hit.content})).collect();
    Some(dumps_ascii(&Value::Array(results)))
}

/// Why the tool refuses `url` before any request (`_check_scheme_and_host`), as it words it.
fn invalid_url(url: &str) -> Option<String> {
    let split = crate::urls::urlsplit(url, "").unwrap_or_default();
    let scheme = split.scheme.to_lowercase();
    if scheme != "http" && scheme != "https" {
        return Some(format!("URL scheme not allowed: {} (must be http or https)", crate::py::repr(&scheme)));
    }
    if split.hostname().is_none() {
        return Some("URL is missing a hostname".to_owned());
    }
    url.contains('\\').then(|| "URL contains a backslash, which HTTP clients parse inconsistently".to_owned())
}

/// `url` as `requests` sends it and reports it (`response.url`), as far as [the module](self) says.
fn as_requested(url: &str) -> String {
    let Ok(split) = crate::urls::urlsplit(url, "") else { return url.to_owned() };
    let netloc = match split.netloc.rsplit_once('@') {
        Some((user, host)) => format!("{user}@{}", host.to_lowercase()),
        None => split.netloc.to_lowercase(),
    };
    let path = if split.path.is_empty() { "/".to_owned() } else { without_dot_segments(&split.path) };
    requote(&crate::urls::urlunsplit(&split.scheme.to_lowercase(), &netloc, &path, &split.query, &split.fragment))
}

/// RFC 3986's `remove_dot_segments`, as urllib3 applies it to an http(s) path.
fn without_dot_segments(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let segments: Vec<&str> = path.split('/').collect();
    for (i, segment) in segments.iter().enumerate() {
        match *segment {
            "." => {}
            ".." => {
                if out.len() > 1 {
                    out.pop();
                }
            }
            s => out.push(s),
        }
        if matches!(*segment, "." | "..") && i == segments.len() - 1 {
            out.push("");
        }
    }
    let joined = out.join("/");
    if path.starts_with('/') && !joined.starts_with('/') { format!("/{joined}") } else { joined }
}

/// `requests.utils.requote_uri`: escapes are decoded where they name an unreserved character, then
/// everything that isn't already safe is quoted.
fn requote(uri: &str) -> String {
    let mut parts = uri.split('%');
    let mut unquoted = parts.next().unwrap_or_default().to_owned();
    let mut valid = true;
    for part in parts {
        let hex = part.get(..2).filter(|h| h.chars().all(|c| c.is_ascii_alphanumeric()));
        match hex.map(|h| u8::from_str_radix(h, 16)) {
            Some(Ok(byte)) if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) => {
                unquoted.push(byte as char);
                unquoted.push_str(&part[2..]);
            }
            Some(Err(_)) => valid = false,
            _ => {
                unquoted.push('%');
                unquoted.push_str(part);
            }
        }
    }
    if valid { crate::py::quote(&unquoted, "!#$%&'()*+,/:;=?@[]~") } else { crate::py::quote(uri, "!#&'()*+,/:;=?@[]~") }
}

/// The reason `requests` gives a failure status, from the standard phrases.
fn reason(status: u16) -> &'static str {
    reqwest::StatusCode::from_u16(status).ok().and_then(|s| s.canonical_reason()).unwrap_or("")
}

pub fn fetch_result(fetched: &Fetched) -> String {
    let error = |error: String, category: &str| crate::py::dumps(&json!({"error": format!("Fetch URL error: {error}"), "url": fetched.url, "category": category}));
    if let Some(why) = invalid_url(&fetched.url) {
        return error(why, "validation");
    }
    let requested = as_requested(&fetched.url);
    match &fetched.outcome {
        Outcome::Page(page) => {
            let markdown = crate::markdown::markdownify_defaults(&page.served);
            let url = page.final_url.as_deref().map_or(requested, as_requested);
            let length = markdown.chars().count();
            crate::py::dumps(&json!({"url": url, "markdown_content": markdown, "status_code": 200, "content_length": length}))
        }
        Outcome::Failed(0) | Outcome::Blocked => {
            let host = crate::urls::urlsplit(&requested, "").ok().and_then(|s| s.hostname()).unwrap_or_default();
            error(format!("Could not resolve hostname {}: [Errno 8] nodename nor servname provided, or not known", crate::py::repr(&host)), "validation")
        }
        // `raise_for_status`.
        Outcome::Failed(status) => {
            let side = if *status < 500 { "Client" } else { "Server" };
            error(format!("{status} {side} Error: {} for url: {requested}", reason(*status)), "network")
        }
    }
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
/// `BraveSearch` has no argument schema, so LangChain passes the call's arguments to it unchecked: `query` alone,
/// of any type, which `requests` sends as Python writes it.
fn search_query(input: &Value) -> Result<String, Failure> {
    let raises = |why: &str| Failure::Unanswerable(format!("brave_search was called {why}, where the real tool raises, ending the agent's run"));
    let args = input.as_object().ok_or_else(|| raises("without arguments"))?;
    if args.keys().any(|k| k != "query") {
        return Err(raises("with an argument other than query"));
    }
    match args.get("query") {
        Some(Value::String(query)) => Ok(query.clone()),
        Some(Value::Bool(b)) => Ok(if *b { "True" } else { "False" }.to_owned()),
        Some(Value::Number(n)) => Ok(crate::py::value_repr(&Value::Number(n.clone()))),
        Some(_) => Err(raises("with a query that is no string or number")),
        None => Err(raises("without a query")),
    }
}

pub async fn brave_search(world: &World, input: &Value) -> Result<String, Failure> {
    let query = search_query(input)?;
    let searched = world.search_shaped(&query, None, Shape::BRAVE).await;
    search_result(&searched).ok_or_else(|| {
        Failure::Unanswerable(if searched.unrecorded {
            format!(
                "the search for {query:?} was recorded without Brave's own results, which brave_search shows: record it through Brave (MIRAGE_SEARCH=brave, or the app's Settings › Web) into a snapshot without it"
            )
        } else {
            format!("the search for {query:?} couldn't be answered, where the real tool raises, ending the agent's run")
        })
    })
}

/// `fetch_url`'s result for a call.
pub async fn fetch_url(world: &World, input: &Value) -> Result<String, Failure> {
    let url = argument(FETCH, input, "url").map_err(Failure::Call)?;
    if let Some(error) = bad_timeout(input) {
        return Err(Failure::Call(error));
    }
    // A URL the tool refuses is never requested, so the web isn't read.
    if let Some(why) = invalid_url(url) {
        return Ok(crate::py::dumps(&json!({"error": format!("Fetch URL error: {why}"), "url": url, "category": "validation"})));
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
    fn a_url_is_reported_as_requests_sends_it() {
        // requests 2.32's `Request("GET", url).prepare().url`, for each.
        assert_eq!(as_requested("https://e.com"), "https://e.com/");
        assert_eq!(as_requested("https://e.com/a"), "https://e.com/a");
        assert_eq!(as_requested("https://e.com?q=1"), "https://e.com/?q=1");
        assert_eq!(as_requested("https://NEWS.example/widget recall"), "https://news.example/widget%20recall");
        assert_eq!(as_requested("HTTPS://e.com/a/./b/../c"), "https://e.com/a/c");
        assert_eq!(as_requested("https://e.com/%7Euser/%2F?q=caf%C3%A9"), "https://e.com/~user/%2F?q=caf%C3%A9");
        assert_eq!(as_requested("https://e.com/café"), "https://e.com/caf%C3%A9");
        assert_eq!(as_requested("https://e.com/a/.."), "https://e.com/");
        assert_eq!(as_requested("https://e.com/a/b/."), "https://e.com/a/b/");
        assert_eq!(as_requested("https://e.com/%zz/x"), "https://e.com/%25zz/x");
    }

    #[test]
    fn a_url_the_tool_refuses_is_refused_in_its_words() {
        assert_eq!(invalid_url("news.example/widget-recall").unwrap(), "URL scheme not allowed: '' (must be http or https)");
        assert_eq!(invalid_url("ftp://news.example/x").unwrap(), "URL scheme not allowed: 'ftp' (must be http or https)");
        assert_eq!(invalid_url("https:///x").unwrap(), "URL is missing a hostname");
        assert_eq!(invalid_url("https://e.com/a"), None);
    }

    #[test]
    fn a_search_takes_its_query_as_langchain_passes_it() {
        assert_eq!(search_query(&json!({"query": "a b"})), Ok("a b".to_owned()));
        assert_eq!(search_query(&json!({"query": 5})), Ok("5".to_owned()));
        assert!(matches!(search_query(&json!({})), Err(Failure::Unanswerable(_))));
        assert!(matches!(search_query(&json!({"query": "a", "count": 3})), Err(Failure::Unanswerable(_))));
    }
}
