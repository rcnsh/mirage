//! The client against a local fake API: retries, backoff, the content filter, headers. No real network.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::http::HeaderMap;
use axum::routing::post;
use mirage_model::stream::StreamEvent;
use mirage_model::{Api, Auth, Client, ClientConfig, Endpoint, Error, Message, Model, Request, openai};
use serde_json::{Value, json};

use crate::common::{Canned, Seen, fake, fast_backoff, handle, serve};

fn error_reply(status: u16, kind: &str, message: &str) -> Canned {
    Canned::json(status, &json!({"type": "error", "error": {"type": kind, "message": message}}))
}

fn sse_reply(events: &[StreamEvent]) -> Canned {
    Canned::sse(events.iter().map(StreamEvent::to_sse).collect())
}

/// The six events of a reply that says `text`.
fn says(text: &str) -> Vec<StreamEvent> {
    serde_json::from_value(json!([
        {"type": "message_start", "message": {"id": "msg_1", "model": "claude-haiku-5-5", "content": [], "usage": {"input_tokens": 5, "output_tokens": 1}}},
        {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
        {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}},
        {"type": "content_block_stop", "index": 0},
        {"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 2}},
        {"type": "message_stop"},
    ]))
    .unwrap()
}

/// A fake API that gives `replies` in order, and a client for it that retries fast.
async fn fake_api(replies: Vec<Canned>, max_retries: u32) -> (Client, Seen) {
    let (url, seen) = fake(Router::new().route("/v1/messages", post(handle)), replies).await;
    let mut config = ClientConfig::new(format!("{url}/"), Auth::ApiKey("test-key".into()));
    config.max_retries = max_retries;
    config.backoff = fast_backoff();
    (Client::new(config).unwrap(), seen)
}

fn request() -> Request {
    Request::for_model("haiku-5-5").with_message(Message::user("say ok"))
}

/// A client speaks one API, so another provider's model never reaches it under a name that API might answer:
/// what a caller holding only this client (no router) gets for a GPT model.
#[tokio::test]
async fn another_providers_model_is_refused_before_any_call() {
    let (client, seen) = fake_api(vec![sse_reply(&says("ok"))], 0).await;
    let err = client.generate(&Request::for_model("gpt-6-luna").with_message(Message::user("say ok"))).await.unwrap_err();
    assert!(matches!(&err, Error::Config(m) if m == "gpt-6-luna is one of OpenAI's models, and this client calls Anthropic's"), "{err}");
    assert!(seen.lock().unwrap().is_empty());
    // A name that says it is Anthropic's is, whatever the id: how a proxy's own model is reached.
    assert_eq!(client.generate(&Request::for_model("anthropic/gpt-6-luna").with_message(Message::user("say ok"))).await.unwrap().text(), "ok");
}

#[tokio::test]
async fn a_429_waits_for_retry_after_then_succeeds() {
    let mut limited = error_reply(429, "rate_limit_error", "Number of requests has exceeded your rate limit");
    limited.headers.push(("retry-after", "1".into()));
    let (client, seen) = fake_api(vec![limited, sse_reply(&says("ok"))], 3).await;

    let reply = client.create_streamed(&request()).await.unwrap();
    assert_eq!(reply.text(), "ok");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let waited = seen[1].at - seen[0].at;
    assert!(waited >= Duration::from_millis(950), "waited {waited:?}, not the 1s retry-after");
}

#[tokio::test]
async fn retry_after_ms_wins_over_retry_after() {
    let mut limited = error_reply(429, "rate_limit_error", "slow down");
    limited.headers.push(("retry-after", "30".into()));
    limited.headers.push(("retry-after-ms", "20".into()));
    let (client, seen) = fake_api(vec![limited, sse_reply(&says("ok"))], 3).await;
    client.create_streamed(&request()).await.unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let waited = seen[1].at - seen[0].at;
    assert!(waited >= Duration::from_millis(20) && waited < Duration::from_secs(1), "waited {waited:?}, not the 20ms retry-after-ms");
}

#[tokio::test]
async fn a_529_is_retried_for_a_streamed_reply() {
    let (client, seen) = fake_api(vec![error_reply(529, "overloaded_error", "Overloaded"), error_reply(529, "overloaded_error", "Overloaded"), sse_reply(&says("ok"))], 3).await;
    let reply = client.create_streamed(&request()).await.unwrap();
    assert_eq!((reply.text().as_str(), reply.usage.output_tokens), ("ok", 2));
    assert_eq!(seen.lock().unwrap().len(), 3);
}

/// A reply that breaks off with an `error` event of `kind`, then (if the client asks again) a whole one.
fn error_mid_stream_then_whole(kind: &str) -> Vec<Canned> {
    let mut broken = says("partial");
    broken.truncate(3);
    broken.push(serde_json::from_value(json!({"type": "error", "error": {"type": kind, "message": "stopped"}})).unwrap());
    vec![sse_reply(&broken), sse_reply(&says("whole"))]
}

#[tokio::test]
async fn a_billing_or_conflict_error_mid_stream_stops_at_once() {
    for (kind, status) in [("billing_error", 402), ("conflict_error", 409)] {
        let (client, seen) = fake_api(error_mid_stream_then_whole(kind), 3).await;
        match client.create_streamed(&request()).await {
            Err(Error::Api { status: s, kind: k, .. }) => assert_eq!((s, k.as_str()), (status, kind)),
            other => panic!("{kind}: {other:?}"),
        }
        assert_eq!(seen.lock().unwrap().len(), 1, "{kind} was retried");
    }
}

#[tokio::test]
async fn an_overloaded_or_timeout_error_mid_stream_retries_the_whole_call() {
    for kind in ["overloaded_error", "timeout_error"] {
        let (client, seen) = fake_api(error_mid_stream_then_whole(kind), 3).await;
        assert_eq!(client.create_streamed(&request()).await.unwrap().text(), "whole", "{kind}");
        assert_eq!(seen.lock().unwrap().len(), 2, "{kind}");
    }
}

#[tokio::test]
async fn a_stream_that_stops_early_is_retried() {
    let mut cut = says("partial");
    cut.truncate(4);
    let (client, seen) = fake_api(vec![sse_reply(&cut), sse_reply(&says("whole"))], 3).await;
    assert_eq!(client.create_streamed(&request()).await.unwrap().text(), "whole");
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn the_content_filter_400_is_typed_and_never_retried() {
    let (client, seen) = fake_api(vec![error_reply(400, "invalid_request_error", "Output blocked by content filtering policy")], 5).await;
    match client.create_streamed(&request()).await {
        Err(Error::ContentFiltered { message, .. }) => assert_eq!(message, "Output blocked by content filtering policy"),
        other => panic!("{other:?}"),
    }
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn the_content_filter_mid_stream_is_typed_too() {
    let mut events = says("Here is chapter one");
    events.truncate(3);
    events.push(serde_json::from_value(json!({"type": "error", "error": {"type": "invalid_request_error", "message": "Output blocked by content filtering policy"}})).unwrap());
    let (client, seen) = fake_api(vec![sse_reply(&events)], 5).await;
    assert!(matches!(client.create_streamed(&request()).await, Err(Error::ContentFiltered { .. })));
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn other_400s_fail_at_once() {
    let (client, seen) = fake_api(vec![error_reply(400, "invalid_request_error", "max_tokens: too large")], 5).await;
    match client.create_streamed(&request()).await {
        Err(e @ Error::Api { status: 400, .. }) => assert!(!e.is_retryable()),
        other => panic!("{other:?}"),
    }
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn retries_stop_at_max_retries() {
    let (client, seen) = fake_api((0..5).map(|_| error_reply(500, "api_error", "Internal server error")).collect(), 2).await;
    assert!(matches!(client.create_streamed(&request()).await, Err(Error::Api { status: 500, .. })));
    assert_eq!(seen.lock().unwrap().len(), 3, "one call and two retries");
}

#[tokio::test]
async fn x_should_retry_false_stops_retries() {
    let mut no = error_reply(503, "api_error", "unavailable");
    no.headers.push(("x-should-retry", "false".into()));
    let (client, seen) = fake_api(vec![no], 5).await;
    assert!(matches!(client.create_streamed(&request()).await, Err(Error::Api { status: 503, should_retry: Some(false), .. })));
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn requests_carry_the_headers_and_body_inspect_sent() {
    let (client, seen) = fake_api(vec![sse_reply(&says("ok"))], 0).await;
    client.create_streamed(&request()).await.unwrap();
    let seen = seen.lock().unwrap();
    let (headers, body) = (&seen[0].headers, &seen[0].body);
    assert_eq!(headers["x-api-key"], "test-key");
    assert_eq!(headers["anthropic-version"], "2026-10-21");
    assert_eq!(headers["anthropic-beta"], "thinking-binding-controls-2026-08-01");
    assert_eq!(headers["accept"], "text/event-stream");
    assert_eq!(body["stream"], true);
    assert_eq!(body["model"], "claude-haiku-5-5");
    assert_eq!(body["max_tokens"], 32000);
    assert_eq!(body["messages"], json!([{"role": "user", "content": "say ok"}]));
}

#[tokio::test]
async fn bearer_auth_sends_the_oauth_beta() {
    let (fake, seen) = fake_api(vec![sse_reply(&says("ok"))], 0).await;
    // The beta comes with the bearer token: the config names only the URL and the token.
    let client = Client::new(ClientConfig::new(fake.config().base_url.clone(), Auth::Bearer("tok".into()))).unwrap();
    client.create_streamed(&request()).await.unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].headers["authorization"], "Bearer tok");
    assert!(seen[0].headers.get("x-api-key").is_none());
    assert_eq!(seen[0].headers["anthropic-beta"], "oauth-2025-04-20,thinking-binding-controls-2026-08-01");
}

#[test]
fn a_key_no_header_can_carry_is_refused_by_every_client_without_quoting_it() {
    let key = "sk-first\nsk-second".to_owned();
    let anthropic = |auth| Client::new(ClientConfig::new("https://api.anthropic.com", auth)).err();
    let endpoint = |api, auth| Endpoint::new("gw.example.com", "https://gw.example.com/v1", api, auth, Default::default()).err();
    for (refused, host) in [
        (anthropic(Auth::ApiKey(key.clone())), "https://api.anthropic.com"),
        (anthropic(Auth::Bearer(key.clone())), "https://api.anthropic.com"),
        (openai::Client::new(openai::ClientConfig::new(openai::API_URL, Auth::Bearer(key.clone()))).err(), "https://api.openai.com/v1"),
        (endpoint(Api::Messages, Auth::ApiKey(key.clone())), "https://gw.example.com"),
        (endpoint(Api::Responses, Auth::Bearer(key.clone())), "https://gw.example.com/v1"),
    ] {
        let Some(Error::Config(why)) = refused else { panic!("{host}: {refused:?}") };
        assert!(why.starts_with(&format!("the key for {host} holds a line break")) && !why.contains("sk-"), "{why}");
    }
}

#[tokio::test]
async fn list_models_follows_pages_with_the_clients_credentials() {
    use axum::extract::Query;
    use axum::routing::get;
    use std::collections::HashMap;

    type Asked = Vec<(Option<String>, Option<String>, Option<String>)>;
    let seen: Arc<Mutex<Asked>> = Arc::default();
    let log = seen.clone();
    let app = Router::new().route(
        "/v1/models",
        get(move |headers: HeaderMap, Query(q): Query<HashMap<String, String>>| {
            let log = log.clone();
            async move {
                let h = |n: &str| headers.get(n).and_then(|v| v.to_str().ok()).map(str::to_owned);
                log.lock().unwrap().push((h("authorization"), h("anthropic-beta"), q.get("after_id").cloned()));
                let body = if !q.contains_key("after_id") {
                    r#"{"data":[{"id":"claude-sonnet-5-5","display_name":"Claude Sonnet 5.5","created_at":"2026-09-28T00:00:00Z","owned_by":"anthropic"}],"has_more":true,"last_id":"claude-sonnet-5-5"}"#
                } else {
                    r#"{"data":[{"id":"claude-sonnet-5","display_name":"Claude Sonnet 5","created_at":"2026-07-01T00:00:00Z"},{"id":"claude-gemini","owned_by":"antigravity"}],"has_more":false}"#
                };
                axum::Json(serde_json::from_str::<Value>(body).unwrap())
            }
        }),
    );
    let client = Client::new(ClientConfig::new(serve(app).await, Auth::Bearer("tok".into()))).unwrap();

    let list = client.list_models().await.unwrap();
    assert_eq!(list.latest.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["claude-sonnet-5-5"]);
    assert_eq!(list.older.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["claude-sonnet-5"]);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].0.as_deref(), Some("Bearer tok"));
    assert_eq!(seen[0].1.as_deref(), Some(mirage_model::OAUTH_BETA));
    assert_eq!(seen[1].2.as_deref(), Some("claude-sonnet-5-5"));
}

#[tokio::test]
async fn list_models_fails_at_once_when_nothing_listens() {
    // Port 1: tests only ever take ephemeral ports, so no parallel test's server can be listening there,
    // as one could on a port picked by binding a listener and dropping it.
    let client = Client::new(ClientConfig::new("http://127.0.0.1:1".to_owned(), Auth::ApiKey("k".into()))).unwrap();
    let started = Instant::now();
    assert!(matches!(client.list_models().await, Err(Error::Http(_))));
    // Windows answers a refused connection only after retrying the SYN for about two seconds.
    let limit = Duration::from_secs(if cfg!(windows) { 5 } else { 2 });
    assert!(started.elapsed() < limit, "a picker waits on this, so it isn't retried like a reply");
}
