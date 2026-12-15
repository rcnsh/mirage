//! The daemon's control API (`mirage serve`, under `/mirage/api/`), as blocking calls for worker
//! threads, plus the SSE reader for chat and job streams. Nothing here touches UI state: callers
//! run these off the UI thread and hand results back through [`crate::bridge::Bridge`].

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde_json::Value;

pub const DEFAULT_URL: &str = "http://127.0.0.1:8790";
const TOKEN_HEADER: &str = "X-Mirage-Token";
/// Bodies over this are refused; a run log with many long transcripts stays well under it.
const BODY_LIMIT: u64 = 256 * 1024 * 1024;

/// Where the daemon is and how to prove we may talk to it.
#[derive(Clone, Debug)]
pub struct Client {
    pub base: String,
    /// Shared by every clone, so a token read on "Retry" reaches the worker threads too.
    token: Arc<RwLock<Option<String>>>,
    agent: ureq::Agent,
    slow: ureq::Agent,
}

/// The token's source, so the connection bar can say why there is none.
pub fn token_path() -> PathBuf {
    let home = std::env::var_os("MIRAGE_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".mirage"))).unwrap_or_else(|| PathBuf::from(".mirage"));
    home.join("token")
}

/// `MIRAGE_TOKEN`, else the file `mirage serve` writes.
pub fn load_token() -> Option<String> {
    if let Ok(t) = std::env::var("MIRAGE_TOKEN") {
        if !t.trim().is_empty() {
            return Some(t.trim().to_owned());
        }
    }
    std::fs::read_to_string(token_path()).ok().map(|t| t.trim().to_owned()).filter(|t| !t.is_empty())
}

fn agent(timeout: Option<Duration>) -> ureq::Agent {
    ureq::Agent::config_builder().http_status_as_error(false).timeout_connect(Some(Duration::from_secs(3))).timeout_global(timeout).build().into()
}

impl Client {
    pub fn new(base: &str, token: Option<String>) -> Client {
        Client {
            base: base.trim_end_matches('/').to_owned(),
            token: Arc::new(RwLock::new(token)),
            agent: agent(Some(Duration::from_secs(30))),
            // Exports with a judge and page previews that fetch the live web take minutes.
            slow: agent(None),
        }
    }

    /// From `MIRAGE_URL` and the token file.
    pub fn from_env() -> Client {
        let base = std::env::var("MIRAGE_URL").ok().filter(|u| !u.trim().is_empty()).unwrap_or_else(|| DEFAULT_URL.to_owned());
        Client::new(&base, load_token())
    }

    pub fn token(&self) -> Option<String> {
        self.token.read().map(|t| t.clone()).unwrap_or(None)
    }

    /// Reads the token again (a daemon started after the app writes it); keeps the old one if
    /// there's none to read.
    pub fn reload_token(&self) {
        if let Some(t) = load_token() {
            if let Ok(mut slot) = self.token.write() {
                *slot = Some(t);
            }
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}/mirage/api/{}", self.base, path.trim_start_matches('/'))
    }

    pub fn get(&self, path: &str) -> Result<Value, String> {
        self.call("GET", path, None, false)
    }

    pub fn post(&self, path: &str, body: Value) -> Result<Value, String> {
        self.call("POST", path, Some(body), false)
    }

    /// A POST that may take minutes (a judged export).
    pub fn post_slow(&self, path: &str, body: Value) -> Result<Value, String> {
        self.call("POST", path, Some(body), true)
    }

    pub fn get_slow(&self, path: &str) -> Result<Value, String> {
        self.call("GET", path, None, true)
    }

    pub fn put(&self, path: &str, body: Value) -> Result<Value, String> {
        self.call("PUT", path, Some(body), false)
    }

    pub fn patch(&self, path: &str, body: Value) -> Result<Value, String> {
        self.call("PATCH", path, Some(body), false)
    }

    pub fn delete(&self, path: &str) -> Result<Value, String> {
        self.call("DELETE", path, None, false)
    }

    fn call(&self, method: &str, path: &str, body: Option<Value>, slow: bool) -> Result<Value, String> {
        let url = self.url(path);
        let agent = if slow { &self.slow } else { &self.agent };
        let token = self.token().unwrap_or_default();
        let result = match (method, body) {
            ("GET", _) => agent.get(&url).header(TOKEN_HEADER, &token).call(),
            ("DELETE", _) => agent.delete(&url).header(TOKEN_HEADER, &token).call(),
            ("POST", Some(b)) => agent.post(&url).header(TOKEN_HEADER, &token).send_json(&b),
            ("POST", None) => agent.post(&url).header(TOKEN_HEADER, &token).send_empty(),
            ("PUT", Some(b)) => agent.put(&url).header(TOKEN_HEADER, &token).send_json(&b),
            ("PATCH", Some(b)) => agent.patch(&url).header(TOKEN_HEADER, &token).send_json(&b),
            (m, _) => return Err(format!("unsupported method {m}")),
        };
        let mut response = result.map_err(|e| unreachable_message(&self.base, &e))?;
        let status = response.status().as_u16();
        let text = response.body_mut().with_config().limit(BODY_LIMIT).read_to_string().map_err(|e| format!("{method} {path}: reading the reply failed: {e}"))?;
        let value: Value = if text.trim().is_empty() { Value::Null } else { serde_json::from_str(&text).map_err(|e| format!("{method} {path}: the reply isn't JSON ({e}): {}", clip(&text, 200)))? };
        if (200..300).contains(&status) {
            Ok(value)
        } else {
            let msg = value.get("error").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| clip(&text, 300));
            Err(format!("{status}: {msg}"))
        }
    }

    /// Opens an SSE stream and calls `on_event(event, data)` for each event until the stream
    /// ends, errors, or `on_event` returns false. Returns why it stopped.
    pub fn stream(&self, path: &str, mut on_event: impl FnMut(&str, Value) -> bool) -> StreamEnd {
        let url = self.url(path);
        let token = self.token().unwrap_or_default();
        let response = match self.slow.get(&url).header(TOKEN_HEADER, &token).header("Accept", "text/event-stream").call() {
            Ok(r) => r,
            Err(e) => return StreamEnd::Failed(unreachable_message(&self.base, &e)),
        };
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let mut response = response;
            let text = response.body_mut().read_to_string().unwrap_or_default();
            let msg = serde_json::from_str::<Value>(&text).ok().and_then(|v| v.get("error").and_then(Value::as_str).map(str::to_owned)).unwrap_or(text);
            // A 4xx won't get better by retrying (a deleted chat, a wrong token).
            return if status < 500 { StreamEnd::Refused(format!("{status}: {msg}")) } else { StreamEnd::Failed(format!("{status}: {msg}")) };
        }
        let reader = BufReader::new(response.into_body().into_reader());
        let mut parser = SseParser::default();
        for line in reader.lines() {
            let line = match line {
                Ok(l) => l,
                Err(e) => return StreamEnd::Failed(format!("stream dropped: {e}")),
            };
            // A heartbeat comment carries no event, but lets the caller stop a stream nobody
            // watches any more without waiting for the next real event.
            if line.starts_with(':') && !on_event(":", Value::Null) {
                return StreamEnd::Stopped;
            }
            if let Some((event, data)) = parser.line(&line) {
                let value = serde_json::from_str(&data).unwrap_or(Value::String(data));
                if !on_event(&event, value) {
                    return StreamEnd::Stopped;
                }
            }
        }
        StreamEnd::Closed
    }
}

/// Why a stream stopped.
#[derive(Debug, PartialEq)]
pub enum StreamEnd {
    /// The caller stopped reading.
    Stopped,
    /// The server closed it (a job's stream ends after `end`).
    Closed,
    /// The server said no; retrying won't help.
    Refused(String),
    /// Network trouble; worth retrying.
    Failed(String),
}

/// An error that means the daemon is down or refused the token. The connection bar shows these
/// (with how to fix it), so nothing else repeats them.
pub fn is_connection_error(e: &str) -> bool {
    e.contains("can't reach the daemon") || e.starts_with("401")
}

fn unreachable_message(base: &str, e: &ureq::Error) -> String {
    match e {
        ureq::Error::Io(_) | ureq::Error::ConnectionFailed | ureq::Error::HostNotFound | ureq::Error::Timeout(_) => format!("can't reach the daemon at {base}: {e}"),
        _ => format!("{base}: {e}"),
    }
}

pub fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(n).collect();
    out.push('…');
    out
}

/// Server-sent events, one line at a time: `event:` and `data:` fields, dispatched on a blank
/// line. Comments (`: ping`) and unknown fields are skipped; several `data:` lines join with `\n`.
#[derive(Default)]
pub struct SseParser {
    event: Option<String>,
    data: Vec<String>,
}

impl SseParser {
    pub fn line(&mut self, line: &str) -> Option<(String, String)> {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            if self.data.is_empty() {
                self.event = None;
                return None;
            }
            let event = self.event.take().unwrap_or_else(|| "message".to_owned());
            let data = std::mem::take(&mut self.data).join("\n");
            return Some((event, data));
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => self.event = Some(value.to_owned()),
            "data" => self.data.push(value.to_owned()),
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_parser_dispatches_on_blank_lines_and_skips_pings() {
        let mut p = SseParser::default();
        let lines = ["event: chat", "data: {\"id\":\"a\"}", "", ": ping", "", "event: node", "data: one", "data: two", ""];
        let got: Vec<_> = lines.iter().filter_map(|l| p.line(l)).collect();
        assert_eq!(got, vec![("chat".to_owned(), "{\"id\":\"a\"}".to_owned()), ("node".to_owned(), "one\ntwo".to_owned())]);
    }

    #[test]
    fn a_heartbeat_lets_the_reader_stop_an_idle_stream() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf);
            sock.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n: ping\n\n").unwrap();
            std::thread::sleep(Duration::from_secs(5)); // idle: no real event comes
        });
        let client = Client::new(&format!("http://127.0.0.1:{port}"), None);
        let start = std::time::Instant::now();
        let end = client.stream("chats/x/stream", |event, _| event != ":");
        assert_eq!(end, StreamEnd::Stopped);
        assert!(start.elapsed() < Duration::from_secs(3), "stopped on the heartbeat, not when the server gave up");
        drop(server);
    }

    #[test]
    fn clip_marks_cut_text() {
        assert_eq!(clip("abcdef", 3), "abc…");
        assert_eq!(clip("abc", 3), "abc");
    }
}
