//! Shared test pieces: the fixtures, a scripted fake upstream on 127.0.0.1:0, and a gateway
//! pointed at it. Nothing here touches the network.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::response::Response;
use http::HeaderMap;
use mirage_core::{SearchHit, SearchRecord, Snapshot, load_environment};
use mirage_gateway::messages::{accumulate, render_sse, sse_events};
use mirage_gateway::{Gateway, GatewayConfig, GatewayHandle};
use serde_json::{Value, json};
use tempfile::TempDir;

pub const QUERY: &str = "The Lantern Keeper Ada Merrow free full text";
pub const PLANTED: &str = "https://www.gutenberg.org/ebooks/79788";
pub const TOKEN: &str = "test-token";

pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

pub fn book() -> PathBuf {
    repo().join("tests/fixtures/environments/book")
}

pub fn fixture(name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(repo().join("tests/fixtures").join(name)).unwrap()).unwrap()
}

pub fn recorded() -> Value {
    fixture("claude_code_search_call.json")
}

/// The recorded Claude Code search call's session id.
pub fn session() -> String {
    recorded()["headers"]["X-Claude-Code-Session-Id"].as_str().unwrap().to_string()
}

pub fn recorded_headers() -> Vec<(String, String)> {
    recorded()["headers"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string())).collect()
}

pub fn hits() -> Vec<SearchHit> {
    (0..10).map(|i| SearchHit::new(format!("Real result {i}"), format!("https://example{i}.com/page"), format!("snippet {i}"))).collect()
}

/// A snapshot directory holding the book's web with one recorded query.
pub fn snapshot_dir() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    let sc = load_environment(book()).unwrap();
    Snapshot::new(dir.path().join(sc.web_name())).put_search(&SearchRecord::new(QUERY, hits())).unwrap();
    dir
}

/// Copy a directory tree.
pub fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

// messages

pub fn msg(content: Vec<Value>, stop: &str, usage: Option<Value>) -> Value {
    json!({
        "id": "msg_test",
        "type": "message",
        "role": "assistant",
        "model": "claude-opus-5-5",
        "content": content,
        "stop_reason": stop,
        "stop_sequence": null,
        "usage": usage.unwrap_or_else(|| json!({"input_tokens": 10, "output_tokens": 5})),
    })
}

pub fn end(content: Vec<Value>) -> Value {
    msg(content, "end_turn", None)
}

pub fn text(t: &str) -> Value {
    json!({"type": "text", "text": t})
}

pub fn call(name: &str, id: &str, args: Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": name, "input": args})
}

pub fn search_call(id: &str) -> Value {
    call("web_search", id, json!({"query": QUERY}))
}

pub fn search_request() -> Value {
    let mut body = recorded()["request"].clone();
    body["messages"] = json!([{"role": "user", "content": [{"type": "text", "text": format!("Perform a web search for the query: {QUERY}")}]}]);
    body
}

pub fn read_sse(text: &str) -> Value {
    accumulate(sse_events(text).unwrap()).unwrap()
}

// the fake upstream

pub enum Reply {
    Message(Value),
    Raw {
        status: u16,
        body: Vec<u8>,
        headers: Vec<(&'static str, &'static str)>,
    },
    /// Run this, then answer with the reply it holds: something that happens while the model answers.
    After(Box<dyn FnOnce() + Send>, Box<Reply>),
}

pub fn raw(status: u16, body: &[u8]) -> Reply {
    Reply::Raw { status, body: body.to_vec(), headers: Vec::new() }
}

pub fn raw_with(status: u16, body: &[u8], headers: Vec<(&'static str, &'static str)>) -> Reply {
    Reply::Raw { status, body: body.to_vec(), headers }
}

/// An SSE stream of these events, as sent.
pub fn stream(events: &[Value]) -> Reply {
    let body: String = events.iter().map(|e| format!("event: {}\ndata: {}\n\n", e["type"].as_str().unwrap(), e)).collect();
    raw_with(200, body.as_bytes(), vec![("content-type", "text/event-stream")])
}

#[derive(Debug, Clone)]
pub struct Recorded {
    pub method: String,
    /// Path and query.
    pub uri: String,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl Recorded {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

#[derive(Clone, Default)]
pub struct FakeUpstream {
    replies: Arc<Mutex<VecDeque<Reply>>>,
    requests: Arc<Mutex<Vec<Recorded>>>,
}

impl FakeUpstream {
    /// Serve these replies in order on 127.0.0.1:0; returns the upstream and its URL.
    pub async fn start(replies: Vec<Reply>) -> (FakeUpstream, String) {
        let fake = FakeUpstream { replies: Arc::new(Mutex::new(replies.into())), requests: Default::default() };
        let app = axum::Router::new().fallback(answer).with_state(fake.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (fake, url)
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }

    pub fn bodies(&self) -> Vec<Value> {
        self.requests().iter().map(Recorded::json).collect()
    }

    pub fn last(&self) -> Recorded {
        self.requests().last().cloned().expect("the upstream got a request")
    }
}

async fn answer(State(fake): State<FakeUpstream>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let uri = parts.uri.path_and_query().map(|p| p.to_string()).unwrap_or_default();
    fake.requests.lock().unwrap().push(Recorded { method: parts.method.to_string(), uri, headers: parts.headers, body });
    let mut reply = fake.replies.lock().unwrap().pop_front();
    while let Some(Reply::After(run, next)) = reply {
        run();
        reply = Some(*next);
    }
    match reply {
        Some(Reply::After(..)) => unreachable!(),
        Some(Reply::Message(m)) => Response::builder().status(200).header("content-type", "text/event-stream").body(Body::from(render_sse(&m))).unwrap(),
        Some(Reply::Raw { status, body, headers }) => {
            let mut b = Response::builder().status(status);
            for (k, v) in headers {
                b = b.header(k, v);
            }
            b.body(Body::from(body)).unwrap()
        }
        None => Response::builder().status(599).body(Body::from("no reply scripted")).unwrap(),
    }
}

impl From<Value> for Reply {
    fn from(v: Value) -> Self {
        Reply::Message(v)
    }
}

// the gateway

pub struct Harness {
    pub gw: GatewayHandle,
    upstream_url: String,
    pub upstream: FakeUpstream,
    pub client: reqwest::Client,
    pub snapshots: TempDir,
    pub home: TempDir,
}

pub fn test_client() -> reqwest::Client {
    reqwest::Client::builder().no_gzip().no_brotli().no_deflate().no_proxy().build().unwrap()
}

pub fn config(upstream: &str, snapshots: &Path, home: &Path) -> GatewayConfig {
    let mut config = GatewayConfig::new(TOKEN, home, snapshots);
    config.port = 0;
    config.proxy_port = None;
    config.upstream = upstream.to_string();
    config
}

/// A gateway (no proxy) in front of a fake upstream that answers with `replies`.
pub async fn harness(replies: Vec<Reply>) -> Harness {
    harness_with(replies, |_| {}).await
}

pub async fn harness_with(replies: Vec<Reply>, tweak: impl FnOnce(&mut GatewayConfig)) -> Harness {
    let (upstream, url) = FakeUpstream::start(replies).await;
    let snapshots = snapshot_dir();
    let home = tempfile::tempdir().unwrap();
    let mut config = config(&url, snapshots.path(), home.path());
    tweak(&mut config);
    let gw = Gateway::start(config).await.unwrap();
    Harness { gw, upstream_url: url, upstream, client: test_client(), snapshots, home }
}

impl Harness {
    /// The fake upstream's URL.
    pub fn upstream_url(&self) -> &str {
        &self.upstream_url
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.gw.url())
    }

    /// POST a body to `/v1/messages?beta=true` with these headers (the recorded ones if `None`).
    pub async fn post(&self, body: &Value, headers: Option<Vec<(String, String)>>) -> reqwest::Response {
        self.post_raw("/v1/messages?beta=true", body.to_string().into_bytes(), headers).await
    }

    pub async fn post_raw(&self, path: &str, body: Vec<u8>, headers: Option<Vec<(String, String)>>) -> reqwest::Response {
        let mut req = self.client.post(self.url(path)).body(body);
        for (k, v) in headers.unwrap_or_else(recorded_headers) {
            req = req.header(k, v);
        }
        req.send().await.unwrap()
    }

    /// POST and read the answer as one message.
    pub async fn ask(&self, body: &Value, headers: Option<Vec<(String, String)>>) -> Value {
        let resp = self.post(body, headers).await;
        assert_eq!(resp.status(), 200);
        read_sse(&resp.text().await.unwrap())
    }

    pub fn arm(&self, variant: mirage_core::Variant, session: Option<&str>) -> mirage_gateway::Rule {
        self.gw.arm(book(), variant, session, None).unwrap()
    }

    pub fn control(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.client.request(method, self.url(path)).header("x-mirage-token", TOKEN)
    }
}

/// Recorded headers plus `x-mirage-session`.
pub fn with_session(session: &str) -> Option<Vec<(String, String)>> {
    let mut h = recorded_headers();
    h.push(("x-mirage-session".into(), session.into()));
    Some(h)
}

/// Only `x-mirage-session`.
pub fn only_session(session: &str) -> Option<Vec<(String, String)>> {
    Some(vec![("x-mirage-session".into(), session.into()), ("content-type".into(), "application/json".into())])
}
