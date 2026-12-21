//! Shared test pieces: the recorded fixtures, the test environment, a scripted fake upstream on 127.0.0.1:0, and a gateway
//! pointed at it. Nothing here touches the network.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::response::Response;
use http::HeaderMap;
use mirage_core::testing::{TestEnvironment, recall};
use mirage_core::{SearchHit, SearchRecord, Snapshot};
use mirage_gateway::messages::{accumulate, render_sse, sse_events};
use mirage_gateway::{Gateway, GatewayConfig, GatewayHandle, Target};
use serde_json::{Value, json};
use tempfile::TempDir;

#[allow(unused_imports)] // each test file uses some of these
pub use mirage_core::testing::{PLANTED, QUERY};
pub const WEB: &str = "recall";
pub const TOKEN: &str = "test-token";

pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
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

pub fn snapshot_dir() -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(recall().load().web_name(), WEB);
    Snapshot::new(dir.path().join(WEB)).put_search(&SearchRecord::new(QUERY, hits())).unwrap();
    dir
}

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

pub struct Harness {
    pub gw: GatewayHandle,
    upstream_url: String,
    pub upstream: FakeUpstream,
    pub client: reqwest::Client,
    pub snapshots: TempDir,
    pub home: TempDir,
    pub env: TestEnvironment,
}

pub fn test_client() -> reqwest::Client {
    reqwest::Client::builder().no_gzip().no_brotli().no_deflate().no_zstd().no_proxy().build().unwrap()
}

pub fn config(upstream: &str, snapshots: &Path, home: &Path) -> GatewayConfig {
    let mut config = GatewayConfig::new(TOKEN, home, snapshots);
    config.port = 0;
    config.proxy_port = None;
    config.upstream = upstream.to_string();
    config
}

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
    Harness { gw, upstream_url: url, upstream, client: test_client(), snapshots, home, env: recall() }
}

impl Harness {
    pub fn upstream_url(&self) -> &str {
        &self.upstream_url
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.gw.url())
    }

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

    /// Written by hand, since an HTTP client resolves `.`, `..` and `\` in a URL before it sends.
    pub async fn send_as_written(&self, method: &str, target: &str, headers: &[(&str, &str)], body: &[u8]) -> (u16, String) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let addr = self.gw.addr();
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let extra: String = headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
        let head = format!("{method} {target} HTTP/1.1\r\nhost: {addr}\r\ncontent-length: {}\r\nconnection: close\r\n{extra}\r\n", body.len());
        // In one write, and a reset after the answer is the answer's end: the gateway refuses
        // some of these before it reads their body, and closing on a body still arriving resets
        // the connection, which is no fault in what it answered.
        stream.write_all(&[head.as_bytes(), body].concat()).await.unwrap();
        let mut reply = Vec::new();
        let _ = stream.read_to_end(&mut reply).await;
        let reply = String::from_utf8_lossy(&reply).into_owned();
        let status = reply.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or_else(|| panic!("no answer to {method} {target}: {reply:?}"));
        (status, reply.split_once("\r\n\r\n").map(|(_, body)| body.to_string()).unwrap_or_default())
    }

    pub async fn ask(&self, body: &Value, headers: Option<Vec<(String, String)>>) -> Value {
        let resp = self.post(body, headers).await;
        assert_eq!(resp.status(), 200);
        read_sse(&resp.text().await.unwrap())
    }

    /// Arms connection `connection` with one web of [`Harness::env`]; `None` arms everyone.
    pub fn arm(&self, variant: mirage_core::Variant, connection: Option<&str>) -> mirage_gateway::Rule {
        self.aim(variant, &connection.map_or(Target::Everyone, self::connection))
    }

    /// Arms `target` with one web of [`Harness::env`].
    pub fn aim(&self, variant: mirage_core::Variant, target: &Target) -> mirage_gateway::Rule {
        self.gw.arm_target(self.env.path(), variant, target).unwrap()
    }

    /// The one conversation listed as `id`; one not seen yet reads as on no connection.
    pub fn the(&self, id: &str) -> mirage_gateway::Who {
        let found = self.gw.find(id).expect("one conversation of that id");
        found.unwrap_or_else(|| mirage_gateway::Who { connection: None, conversation: Some(id.into()) })
    }

    pub fn control(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.client.request(method, self.url(path)).header("x-mirage-token", TOKEN)
    }
}

pub fn connection(name: &str) -> Target {
    Target::Connection { name: name.into() }
}

/// Conversation `id`, on whichever connection it is first seen on.
pub fn conversation(id: &str) -> Target {
    Target::Conversation { name: id.into(), connection: None }
}

pub fn with_session(session: &str) -> Option<Vec<(String, String)>> {
    let mut h = recorded_headers();
    h.push(("x-mirage-session".into(), session.into()));
    Some(h)
}

pub fn only_session(session: &str) -> Option<Vec<(String, String)>> {
    Some(vec![("x-mirage-session".into(), session.into()), ("content-type".into(), "application/json".into())])
}
