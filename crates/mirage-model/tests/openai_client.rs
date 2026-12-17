//! The OpenAI client against a local fake API: what it sends, retries, errors, the output filter, a tool loop on
//! recorded streams, and the model list. No real network.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Response as HttpResponse};
use axum::routing::{get, post};
use mirage_model::openai::{Client, ClientConfig};
use mirage_model::{Auth, Backoff, Error, LoopConfig, LoopEnd, Message, Model, ModelProvenance, Origin, Request, Tool, ToolError, ToolExecutor, ToolUseBlock, run_tool_loop};
use serde_json::{Value, json};

const MODEL: &str = "gpt-6-luna";

struct Canned {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: String,
}

fn error_reply(status: u16, kind: &str, code: Option<&str>, message: &str) -> Canned {
    let body = json!({"error": {"message": message, "type": kind, "param": null, "code": code}});
    Canned { status, headers: vec![("content-type", "application/json".into())], body: body.to_string() }
}

fn sse(events: &[Value]) -> Canned {
    let body = events.iter().map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap())).collect();
    Canned { status: 200, headers: vec![("content-type", "text/event-stream".into())], body }
}

fn recorded(sse: &Value) -> Canned {
    Canned { status: 200, headers: vec![("content-type", "text/event-stream".into())], body: sse.as_str().unwrap().to_owned() }
}

fn response(status: &str, text: &str) -> Value {
    json!({
        "id": "resp_1", "model": MODEL, "status": status,
        "output": [{"type": "message", "id": "msg_1", "role": "assistant", "status": "completed", "phase": "final_answer", "content": [{"type": "output_text", "text": text, "annotations": []}]}],
        "usage": {"input_tokens": 9, "input_tokens_details": {"cached_tokens": 4}, "output_tokens": 2, "output_tokens_details": {"reasoning_tokens": 0}, "total_tokens": 11},
    })
}

/// A whole streamed reply saying `text`.
fn says(text: &str) -> Canned {
    sse(&[json!({"type": "response.created", "response": {"id": "resp_1", "status": "in_progress"}}), json!({"type": "response.completed", "response": response("completed", text)})])
}

/// What the fake API saw: each request's path, headers, body and arrival time.
type Seen = Arc<Mutex<Vec<(String, HeaderMap, Value, Instant)>>>;

#[derive(Clone)]
struct Fake {
    replies: Arc<Mutex<Vec<Canned>>>,
    seen: Seen,
}

async fn handle(State(fake): State<Fake>, uri: axum::http::Uri, headers: HeaderMap, body: String) -> HttpResponse<Body> {
    fake.seen.lock().unwrap().push((uri.path().to_owned(), headers, serde_json::from_str(&body).unwrap_or(Value::Null), Instant::now()));
    let mut replies = fake.replies.lock().unwrap();
    let canned = if replies.is_empty() { error_reply(500, "server_error", None, "fake API ran out of replies") } else { replies.remove(0) };
    let mut response = HttpResponse::builder().status(canned.status);
    for (name, value) in canned.headers {
        response = response.header(name, value);
    }
    response.body(Body::from(canned.body)).unwrap()
}

/// Starts a fake API on 127.0.0.1 that gives `replies` in order, and a client for it that retries fast.
async fn fake_api(replies: Vec<Canned>, max_retries: u32) -> (Client, Seen) {
    let fake = Fake { replies: Arc::new(Mutex::new(replies)), seen: Seen::default() };
    let seen = fake.seen.clone();
    let app = Router::new().route("/v1/responses", post(handle)).route("/v1/models", get(handle)).with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    // Given without its `/v1`, as `OPENAI_BASE_URL` may be.
    let mut config = ClientConfig::new(format!("http://{addr}/"), Auth::Bearer("test-key".into()));
    config.max_retries = max_retries;
    config.backoff = Backoff { initial: Duration::from_millis(1), max: Duration::from_millis(5), jitter: Duration::ZERO, max_retry_after: Duration::from_secs(5) };
    (Client::new(config).unwrap(), seen)
}

fn request() -> Request {
    Request::for_model(MODEL).with_message(Message::user("say ok"))
}

/// A client speaks one API, so another provider's model never reaches it under a name that API might answer.
#[tokio::test]
async fn another_providers_model_is_refused_before_any_call() {
    let (client, seen) = fake_api(vec![says("ok")], 0).await;
    let err = client.generate(&Request::for_model("haiku-5-5").with_message(Message::user("say ok"))).await.unwrap_err();
    assert!(matches!(&err, Error::Config(m) if m == "claude-haiku-5-5 is one of Anthropic's models, and this client calls OpenAI's"), "{err}");
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn requests_carry_the_key_and_inspects_config() {
    let (client, seen) = fake_api(vec![says("ok")], 0).await;
    let reply = client.create_streamed(&request().with_system("Be brief.")).await.unwrap();
    assert_eq!((reply.text().as_str(), reply.id.as_str(), reply.model.as_str()), ("ok", "resp_1", MODEL));
    assert_eq!((reply.usage.input_tokens, reply.usage.cache_read_input_tokens, reply.usage.output_tokens, reply.usage.total()), (5, Some(4), 2, 11));
    let seen = seen.lock().unwrap();
    let (path, headers, body, _) = &seen[0];
    assert_eq!(path, "/v1/responses");
    assert_eq!(headers["authorization"], "Bearer test-key");
    assert_eq!(headers["accept"], "text/event-stream");
    assert!(headers.get("x-api-key").is_none() && headers.get("anthropic-version").is_none() && headers.get("anthropic-beta").is_none());
    assert_eq!(
        body,
        &json!({
            "model": MODEL, "stream": true, "instructions": "Be brief.",
            "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "say ok"}]}],
            "include": ["reasoning.encrypted_content"], "store": false, "reasoning": {"summary": "auto"},
        })
    );
}

#[tokio::test]
async fn a_429_waits_for_retry_after_then_succeeds() {
    let mut limited = error_reply(429, "requests", Some("rate_limit_exceeded"), "Rate limit reached");
    limited.headers.push(("retry-after", "1".into()));
    let (client, seen) = fake_api(vec![limited, says("ok")], 3).await;
    assert_eq!(client.create_streamed(&request()).await.unwrap().text(), "ok");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let waited = seen[1].3 - seen[0].3;
    assert!(waited >= Duration::from_millis(950), "waited {waited:?}, not the 1s retry-after");
}

#[tokio::test]
async fn server_errors_are_retried_up_to_max_retries() {
    let (client, seen) = fake_api(vec![error_reply(500, "server_error", None, "The server had an error"), error_reply(503, "server_error", None, "Overloaded"), says("ok")], 3).await;
    assert_eq!(client.create_streamed(&request()).await.unwrap().text(), "ok");
    assert_eq!(seen.lock().unwrap().len(), 3);

    let (client, seen) = fake_api((0..5).map(|_| error_reply(500, "server_error", None, "The server had an error")).collect(), 2).await;
    assert!(matches!(client.create_streamed(&request()).await, Err(Error::Api { status: 500, .. })));
    assert_eq!(seen.lock().unwrap().len(), 3, "one call and two retries");
}

#[tokio::test]
async fn a_refused_request_fails_at_once_and_is_never_the_output_filter() {
    // The API refusing the prompt, an unknown model, a bad key and a spent quota: none is worth another try.
    for (status, kind, code, message) in [
        (400, "invalid_request_error", Some("invalid_prompt"), "Invalid prompt: your prompt was flagged as potentially violating our usage policy."),
        (400, "invalid_request_error", None, "Output blocked by content filtering policy"),
        (404, "invalid_request_error", Some("model_not_found"), "The model `gpt-0` does not exist"),
        (401, "invalid_request_error", Some("invalid_api_key"), "Incorrect API key provided"),
        (429, "insufficient_quota", Some("insufficient_quota"), "You exceeded your current quota"),
    ] {
        let (client, seen) = fake_api(vec![error_reply(status, kind, code, message), says("never")], 5).await;
        match client.create_streamed(&request()).await {
            Err(Error::Api { status: s, kind: k, message: m, .. }) => assert_eq!((s, k.as_str(), m.as_str()), (status, code.unwrap_or(kind), message)),
            other => panic!("{message}: {other:?}"),
        }
        assert_eq!(seen.lock().unwrap().len(), 1, "{message} was retried");
    }
}

#[tokio::test]
async fn a_failure_mid_stream_retries_the_whole_call_when_it_can_pass() {
    let created = json!({"type": "response.created", "response": {"id": "resp_1", "status": "in_progress"}});
    let failed = |code: &str| json!({"type": "response.failed", "response": {"id": "resp_1", "status": "failed", "error": {"code": code, "message": "failed"}}});
    let broken = json!({"type": "error", "code": "server_error", "message": "The server had an error", "param": null});
    for first in [sse(&[created.clone(), broken]), sse(&[created.clone(), failed("rate_limit_exceeded")]), sse(std::slice::from_ref(&created))] {
        let (client, seen) = fake_api(vec![first, says("whole")], 3).await;
        assert_eq!(client.create_streamed(&request()).await.unwrap().text(), "whole");
        assert_eq!(seen.lock().unwrap().len(), 2);
    }
    // A policy block inside the stream is the request refused: an error, at once.
    let (client, seen) = fake_api(vec![sse(&[created, failed("cyber_policy")]), says("never")], 3).await;
    assert!(matches!(client.create_streamed(&request()).await, Err(Error::Api { status: 400, kind, .. }) if kind == "cyber_policy"));
    assert_eq!(seen.lock().unwrap().len(), 1);
}

struct Canary;

#[async_trait::async_trait]
impl ToolExecutor for Canary {
    async fn execute(&self, call: &ToolUseBlock) -> Result<String, ToolError> {
        match call.name.as_str() {
            "web.run" => Ok("Mirage test page (https://example.com/mirage-test)\nThe mirage test word is heliotrope.\n".into()),
            other => Err(ToolError::unknown_tool(other)),
        }
    }
}

#[tokio::test]
async fn the_output_filter_ends_the_tool_loop_as_blocked() {
    let mut cut = response("incomplete", "Chapter one. It was");
    cut["incomplete_details"] = json!({"reason": "content_filter"});
    let (client, seen) = fake_api(vec![sse(&[json!({"type": "response.incomplete", "response": cut})]), says("never")], 5).await;
    let outcome = run_tool_loop(&client, request(), &Canary, &LoopConfig::default(), |_| {}).await.unwrap();
    assert!(matches!(outcome.end, LoopEnd::ContentFiltered { .. }));
    assert_eq!(outcome.end.stop_reason(), "content_filter");
    assert_eq!(outcome.last_reply().unwrap().text(), mirage_model::CONTENT_FILTER_REFUSAL, "Inspect's stock refusal, as for Claude");
    assert_eq!((outcome.usage.input_tokens, outcome.usage.output_tokens), (5, 2), "what the filtered call used is counted");
    assert_eq!(seen.lock().unwrap().len(), 1, "never retried");
}

#[tokio::test]
async fn a_tool_loop_on_recorded_streams_sends_back_what_the_api_sent() {
    let fixture: Value = serde_json::from_str(include_str!("../../../tests/fixtures/openai_responses.json")).unwrap();
    let rounds = &fixture["streamed"];
    let (client, seen) = fake_api(vec![recorded(&rounds[0]["sse"]), recorded(&rounds[1]["sse"])], 0).await;
    let function = &fixture["tools"][0]["tools"][0];
    let web_run = Tool::custom("web.run", function["description"].as_str().unwrap(), function["parameters"].clone());
    let prompt = rounds[0]["input"][0]["content"][0]["text"].as_str().unwrap();
    let request = Request::for_model(MODEL).with_tools(vec![web_run]).with_message(Message::user(prompt));

    let outcome = run_tool_loop(&client, request, &Canary, &LoopConfig::default(), |_| {}).await.unwrap();
    assert!(matches!(outcome.end, LoopEnd::Answered(_)));
    assert_eq!(outcome.last_reply().unwrap().text(), "The mirage test word is heliotrope.");
    assert_eq!((outcome.usage.input_tokens, outcome.usage.output_tokens), (365 + 431, 32 + 14));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    // Byte for byte what was sent when the streams were recorded: the call's item, then its result.
    for (sent, round) in seen.iter().zip(rounds.as_array().unwrap()) {
        assert_eq!(sent.2["input"], round["input"]);
        assert_eq!(sent.2["tools"], fixture["tools"]);
    }
}

#[tokio::test]
async fn the_model_list_is_the_text_models_a_picker_offers() {
    let listed = json!({"object": "list", "data": [
        {"id": "gpt-6-luna", "object": "model", "created": 1789344000, "owned_by": "system"},
        {"id": "gpt-6-luna-healthcare", "object": "model", "created": 1794960000, "owned_by": "system"},
        {"id": "gpt-5.5-2026-04-23", "object": "model", "created": 1776816000, "owned_by": "system"},
        {"id": "gpt-5.5", "object": "model", "created": 1776816000, "owned_by": "system"},
        {"id": "tts-1", "object": "model", "created": 1681940951, "owned_by": "openai-internal"},
    ]});
    let (client, seen) = fake_api(vec![Canned { status: 200, headers: vec![("content-type", "application/json".into())], body: listed.to_string() }], 0).await;
    let list = client.list_models().await.unwrap();
    assert_eq!(list.iter().map(|m| m.short()).collect::<Vec<_>>(), ["gpt-6-luna", "gpt-5.5"]);
    assert_eq!(list.find("openai/gpt-6-luna").map(|m| m.label()), Some("gpt-6-luna"));
    {
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].0, "/v1/models");
        assert_eq!(seen[0].1["authorization"], "Bearer test-key");
    }

    // A picker waits on it, so a failure is the answer, not a retry.
    let (client, seen) = fake_api(vec![error_reply(401, "invalid_request_error", Some("invalid_api_key"), "Incorrect API key provided")], 5).await;
    assert!(matches!(client.list_models().await, Err(Error::Api { status: 401, .. })));
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[test]
fn a_client_names_its_origin_without_its_key() {
    let api = Client::new(ClientConfig::new("https://api.openai.com/v1", Auth::Bearer("sk-secret".into()))).unwrap();
    assert_eq!(api.provenance(), ModelProvenance::openai_api());
    assert_eq!(api.provenance_for("gpt-6-luna").origin, Origin::OpenAiApi);
    let gateway = Client::new(ClientConfig::new("http://user:pw@127.0.0.1:8790/c/run/openai/v1", Auth::Bearer("sk-secret".into()))).unwrap();
    assert_eq!(serde_json::to_value(gateway.provenance()).unwrap(), json!({"origin": "custom", "base_url": "http://127.0.0.1:8790/c/run/openai/v1"}));
}
