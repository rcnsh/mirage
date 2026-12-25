//! A local fake API that gives canned replies and keeps what it was asked, and a canned `web.run`.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Response, Uri};
use mirage_model::{Backoff, ToolError, ToolExecutor, ToolOutput, ToolUseBlock};
use serde_json::Value;

pub struct Canned {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: String,
}

impl Canned {
    pub fn json(status: u16, body: &Value) -> Canned {
        Canned { status, headers: vec![("content-type", "application/json".into())], body: body.to_string() }
    }

    pub fn sse(body: String) -> Canned {
        Canned { status: 200, headers: vec![("content-type", "text/event-stream".into())], body }
    }
}

pub struct Asked {
    pub path: String,
    pub headers: HeaderMap,
    pub body: Value,
    pub at: Instant,
}

pub type Seen = Arc<Mutex<Vec<Asked>>>;

#[derive(Clone)]
pub struct Fake {
    replies: Arc<Mutex<Vec<Canned>>>,
    seen: Seen,
}

pub async fn handle(State(fake): State<Fake>, uri: Uri, headers: HeaderMap, body: String) -> Response<Body> {
    fake.seen.lock().unwrap().push(Asked { path: uri.path().to_owned(), headers, body: serde_json::from_str(&body).unwrap_or(Value::Null), at: Instant::now() });
    let mut replies = fake.replies.lock().unwrap();
    let canned = if replies.is_empty() { Canned { status: 500, headers: vec![], body: "fake API ran out of replies".into() } } else { replies.remove(0) };
    let mut response = Response::builder().status(canned.status);
    for (name, value) in canned.headers {
        response = response.header(name, value);
    }
    response.body(Body::from(canned.body)).unwrap()
}

/// Starts a fake API on 127.0.0.1 whose `routes` are answered by [`handle`], with `replies` in order.
pub async fn fake(routes: Router<Fake>, replies: Vec<Canned>) -> (String, Seen) {
    let fake = Fake { replies: Arc::new(Mutex::new(replies)), seen: Seen::default() };
    let seen = fake.seen.clone();
    (serve(routes.with_state(fake)).await, seen)
}

/// Serves `app` on a port of 127.0.0.1 and gives its URL.
pub async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

pub fn fast_backoff() -> Backoff {
    Backoff { initial: Duration::from_millis(1), max: Duration::from_millis(5), jitter: Duration::ZERO, max_retry_after: Duration::from_secs(5) }
}

pub struct CannedWeb;

#[async_trait::async_trait]
impl ToolExecutor for CannedWeb {
    async fn execute(&self, call: &ToolUseBlock) -> Result<ToolOutput, ToolError> {
        match call.name.as_str() {
            "web.run" => Ok("Mirage test page (https://example.com/mirage-test)\nThe mirage test word is heliotrope.\n".into()),
            other => Err(ToolError::new(format!("Tool {other} not found"))),
        }
    }
}
