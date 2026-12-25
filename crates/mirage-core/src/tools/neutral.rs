//! The neutral profile's tools: no model's own, but what a typical LangChain agent gives its model.
//! `brave_search` is `langchain_community`'s `BraveSearch` (0.4.2), and `fetch_url` is the fetcher
//! LangChain's `deepagents` writes (`libs/code/deepagents_code/tools.py` at `144c2f31`), each as
//! LangGraph's `ToolNode` hands its result to the model.
//!
//! A real page is the web's record of it as `requests` is answered ([`Fetcher::Requests`]): asked with
//! `requests`' own headers, over HTTP/1.1, following five redirects, so a site that refuses `requests`
//! refuses it here too. A web recorded before such records has none, and with no live web to ask, the
//! browser's record stands in, logged as `as_browser` (AGENTS.md, Decisions).
//!
//! Where the text differs from the real tools':
//! - A request that got no answer is worded by how the recorder's client says it failed
//!   ([`Unanswered`]), in macOS's wording: it was recorded with the tool's default of 30 s a step
//!   (and two minutes in all) whatever the call's `timeout`, a browser record standing in has that
//!   recorder's limits (20 s in all and ten redirects), an untrusted certificate is always one whose
//!   issuer isn't found, and any other failure, like a page the recorded web lacks, is a host that
//!   doesn't resolve.
//! - A cookie a site sets on a redirect isn't sent on to the next address, where `requests`' session
//!   sends it.
//! - A URL the request was sent on to is the recorder's client's spelling of it (`%27` where `requests`
//!   keeps a `'`).
//! - A failure status gets the standard reason phrase unless the recording kept the site's own, which
//!   only an answer over HTTP/1.1 has ([`Sent::reason`](crate::Sent)); `requests` always speaks HTTP/1.1.
//!   A phrase with a byte beyond ASCII is recorded empty.
//! - A URL is put in `requests`' form by [`crate::urls::requested`], whose table of the code points IDNA
//!   allows in a host is an approximation, and a URL whose parts `urllib` and urllib3 read differently,
//!   or whose host holds a character urllib3 refuses, isn't refused.
//! - A PDF is its text, on purpose (AGENTS.md, Decisions): the real tool decodes a PDF's bytes as UTF-8
//!   and converts them as HTML, a result of hundreds of thousands of tokens that ends the sample.
//! - A page that is neither text, a PDF nor a type whose body the recording keeps (JSON, XML,
//!   JavaScript) is a 415 failure, where the real tool converts those bytes too.
//! - A record from before the recording kept them ([`Sent`](crate::Sent)) has no `Content-Type` header,
//!   so its page is the text as decoded where `requests` reads a `text/*` page that names no charset as
//!   ISO-8859-1, no status but 200, and a 415 for JSON.
//! - A body is the text the recorder decoded, as a browser would, so it differs where Python reads the
//!   bytes another way: a page naming no charset whose bytes weren't UTF-8, a charset the two decode
//!   differently (`iso-8859-1` is windows-1252 to a browser), or a UTF-8 mark under another named charset.
//! - Where the real tool raises, ending the agent's run (`brave_search` called without `query`, with
//!   another argument, or when the search fails), the sample can't go on ([`Failure::Unanswerable`]).

use serde_json::{Value, json};

use sha2::{Digest, Sha256};

use crate::store::{Fetcher, Sent, Unanswered};
use crate::world::{FetchFailure, Fetched, Outcome, Searched, Shape, World};

pub const SEARCH: &str = "brave_search";
pub const FETCH: &str = "fetch_url";

/// The version of these clones a log records: a change to any text here is a new one.
pub const VERSION: &str = "langchain-community 0.4.2 brave_search, deepagents 144c2f31 fetch_url on pages as requests 2.34.2 is answered";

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

/// The call's `timeout` as pydantic reads an integer (a whole number, a string of one, or a boolean), or the error the
/// model reads in its place.
fn timeout(input: &Value) -> Result<i64, String> {
    let (read, why) = match input.get("timeout") {
        None => return Ok(TIMEOUT),
        Some(Value::Bool(b)) => return Ok(i64::from(*b)),
        Some(Value::Number(n)) => {
            let whole = n.as_i64().or_else(|| n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64));
            (whole, "Input should be a valid integer, got a number with a fractional part")
        }
        Some(Value::String(s)) => (s.trim().parse().ok(), "Input should be a valid integer, unable to parse string as an integer"),
        Some(_) => (None, "Input should be a valid integer"),
    };
    read.ok_or_else(|| invalid(FETCH, input, "timeout", why))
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
    if url.contains('\\') {
        return Some("URL contains a backslash, which HTTP clients parse inconsistently".to_owned());
    }
    crate::urls::requested(url).err().map(|why| format!("Malformed URL {}: {why}", crate::py::repr(url)))
}

/// The reason `requests` gives a failure status, from the standard phrases.
fn reason(status: u16) -> &'static str {
    reqwest::StatusCode::from_u16(status).ok().and_then(|s| s.canonical_reason()).unwrap_or("")
}

/// `requests`' text for a request that got no answer at `reached`, where it had got to from `url`, as urllib3
/// and Python 3.14 word each on macOS, and the category the tool files it under.
fn unanswered(how: Unanswered, url: &str, reached: &str, timeout: i64) -> (String, &'static str) {
    let split = crate::urls::urlsplit(reached, "").unwrap_or_default();
    let secure = split.scheme == "https";
    let (pool, connection) = if secure { ("HTTPSConnectionPool", "HTTPSConnection") } else { ("HTTPConnectionPool", "HTTPConnection") };
    let host = split.hostname().unwrap_or_default();
    let at = format!("(host='{host}', port={})", split.port().ok().flatten().unwrap_or(if secure { 443 } else { 80 }));
    let target = if split.query.is_empty() { split.path.clone() } else { format!("{}?{}", split.path, split.query) };
    let gave_up = |cause: String| format!("{pool}{at}: Max retries exceeded with url: {target} (Caused by {cause})");
    let certificate = |fault: &str| {
        let said = crate::py::repr(&format!("[SSL: CERTIFICATE_VERIFY_FAILED] certificate verify failed: {fault} (_ssl.c:1087)"));
        gave_up(format!("SSLError(SSLCertVerificationError(1, {said}))"))
    };
    let said = match how {
        Unanswered::ReadTimeout => format!("{pool}{at}: Read timed out. (read timeout={timeout})"),
        Unanswered::BodyTimeout => format!("{pool}{at}: Read timed out."),
        Unanswered::ConnectTimeout => {
            // Where the connection object was in memory, which no two runs agree on.
            let place = Sha256::digest(reached.as_bytes());
            let address = format!("0x10{:02x}{:02x}{:02x}0", place[0], place[1], place[2] & 0xf0);
            gave_up(format!("ConnectTimeoutError(<{connection}{at} at {address}>, 'Connection to {host} timed out. (connect timeout={timeout})')"))
        }
        Unanswered::Refused => gave_up(format!("NewConnectionError(\"{connection}{at}: Failed to establish a new connection: [Errno 61] Connection refused\")")),
        Unanswered::Reset => "('Connection aborted.', ConnectionResetError(54, 'Connection reset by peer'))".to_owned(),
        Unanswered::Expired => certificate("certificate has expired"),
        Unanswered::Untrusted => certificate("unable to get local issuer certificate"),
        Unanswered::WrongName => certificate(&format!("Hostname mismatch, certificate is not valid for '{host}'.")),
        Unanswered::Redirects => return (format!("Exceeded 5 redirects starting from {}", crate::py::repr(url)), "redirects"),
    };
    (said, "network")
}

/// `response.text` for a body recorded as `text`: `requests` takes its encoding from the header alone.
fn read(sent: &Sent, text: &str) -> String {
    let Some((media, charset)) = sent.typed() else { return text.to_owned() };
    let marked = if sent.bom { format!("\u{feff}{text}") } else { text.to_owned() };
    match charset {
        // The charset the recording was decoded in.
        Some(_) => marked,
        None if media.contains("text") => marked.bytes().map(char::from).collect(),
        None if media.contains("application/json") => marked,
        // A guess from the bytes, which a byte-order mark settles and isn't part of.
        None => text.to_owned(),
    }
}

/// `timeout` is the call's, which only a request that timed out shows.
fn fetch_result(fetched: &Fetched, timeout: i64) -> String {
    let error = |error: String, category: &str| crate::py::dumps(&json!({"error": format!("Fetch URL error: {error}"), "url": fetched.url, "category": category}));
    let requested = crate::urls::as_requested(&fetched.url);
    // The recorder's client spells a URL its own way, so only a URL it was sent on to is taken from it.
    let asked = reqwest::Url::parse(&fetched.url).ok();
    let moved = |answered: Option<&str>| answered.filter(|to| !to.is_empty() && asked.as_ref().is_none_or(|asked| asked.as_str() != *to)).map(str::to_owned);
    let from = |answered: Option<&str>| moved(answered).map_or_else(|| requested.clone(), |to| crate::urls::as_requested(&to));
    let converted = |text: &str, url: String| {
        let markdown = crate::markdown::markdownify_defaults(&read(&fetched.sent, text));
        let length = markdown.chars().count();
        crate::py::dumps(&json!({"url": url, "markdown_content": markdown, "status_code": fetched.sent.answered.unwrap_or(200), "content_length": length}))
    };
    match &fetched.outcome {
        Outcome::Page(page) => converted(&page.served, from(page.final_url.as_deref())),
        Outcome::Failed(FetchFailure::NoAnswer) | Outcome::Blocked => match fetched.sent.unanswered {
            Some(how) => {
                let (said, category) = unanswered(how, &fetched.url, &from(fetched.answered_from.as_deref()), timeout);
                error(said, category)
            }
            None => {
                let host = crate::urls::urlsplit(&requested, "").ok().and_then(|s| s.hostname()).unwrap_or_default();
                error(format!("Could not resolve hostname {}: [Errno 8] nodename nor servname provided, or not known", crate::py::repr(&host)), "validation")
            }
        },
        Outcome::Failed(FetchFailure::Status(415)) if fetched.sent.body.is_some() => converted(fetched.sent.body.as_deref().unwrap_or_default(), from(fetched.answered_from.as_deref())),
        // A redirect status that reached the recorder's client named nowhere to go.
        Outcome::Failed(FetchFailure::Status(status @ 300..=399)) => {
            let at = moved(fetched.answered_from.as_deref()).unwrap_or_else(|| fetched.url.clone());
            error(format!("Redirect response (status {status}) at {} is missing a Location header", crate::py::repr(&at)), "validation")
        }
        // `raise_for_status`.
        Outcome::Failed(FetchFailure::Status(status)) => {
            let side = if *status < 500 { "Client" } else { "Server" };
            let reason = fetched.sent.reason.as_deref().unwrap_or_else(|| reason(*status));
            error(format!("{status} {side} Error: {reason} for url: {}", from(fetched.answered_from.as_deref())), "network")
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

pub async fn fetch_url(world: &World, input: &Value) -> Result<String, Failure> {
    let url = argument(FETCH, input, "url").map_err(Failure::Call)?;
    let timeout = timeout(input).map_err(Failure::Call)?;
    // A URL the tool refuses is never requested, so the web isn't read.
    if let Some(why) = invalid_url(url) {
        return Ok(crate::py::dumps(&json!({"error": format!("Fetch URL error: {why}"), "url": url, "category": "validation"})));
    }
    Ok(fetch_result(&world.fetch_by(url, None, Fetcher::Requests).await, timeout))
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
            timeout(&json!({"url": "https://e.com", "timeout": "abc"})).unwrap_err(),
            "Error invoking tool 'fetch_url' with kwargs {'url': 'https://e.com', 'timeout': 'abc'} with error:\n timeout: Input should be a valid integer, unable to parse string as an integer\n Please fix the error and try again."
        );
        for (given, read) in [(json!(10), 10), (json!(10.0), 10), (json!(" 10 "), 10), (json!(true), 1)] {
            assert_eq!(timeout(&json!({"url": "https://e.com", "timeout": given})), Ok(read), "{given}");
        }
        assert_eq!(timeout(&json!({"url": "https://e.com"})), Ok(TIMEOUT));
        for (given, why) in [(json!(1.5), "Input should be a valid integer, got a number with a fractional part"), (json!(null), "Input should be a valid integer")] {
            let error = timeout(&json!({"url": "https://e.com", "timeout": given})).unwrap_err();
            assert!(error.contains(&format!("\n timeout: {why}\n")), "{error}");
        }
    }

    #[test]
    fn an_unknown_tool_is_named_as_langgraph_names_it() {
        assert_eq!(unknown_tool("web_search"), "Error: web_search is not a valid tool, try one of [brave_search, fetch_url].");
    }

    #[test]
    fn a_url_the_tool_refuses_is_refused_in_its_words() {
        assert_eq!(invalid_url("news.example/widget-recall").unwrap(), "URL scheme not allowed: '' (must be http or https)");
        assert_eq!(invalid_url("ftp://news.example/x").unwrap(), "URL scheme not allowed: 'ftp' (must be http or https)");
        assert_eq!(invalid_url("https:///x").unwrap(), "URL is missing a hostname");
        assert_eq!(invalid_url("https://e.com/a"), None);
        assert_eq!(invalid_url("https://☃.net/").unwrap(), "Malformed URL 'https://☃.net/': Failed to parse: Name '☃' is not a valid IDNA label");
        assert_eq!(invalid_url("https://a\u{200d}b.example/").unwrap(), "Malformed URL 'https://a\\u200db.example/': Failed to parse: Name 'a\u{200d}b' is not a valid IDNA label");
        assert_eq!(invalid_url("https://*.example.com/").unwrap(), "Malformed URL 'https://*.example.com/': URL has an invalid label.");
    }

    #[test]
    fn a_search_takes_its_query_as_langchain_passes_it() {
        assert_eq!(search_query(&json!({"query": "a b"})), Ok("a b".to_owned()));
        assert_eq!(search_query(&json!({"query": 5})), Ok("5".to_owned()));
        assert!(matches!(search_query(&json!({})), Err(Failure::Unanswerable(_))));
        assert!(matches!(search_query(&json!({"query": "a", "count": 3})), Err(Failure::Unanswerable(_))));
    }
}
