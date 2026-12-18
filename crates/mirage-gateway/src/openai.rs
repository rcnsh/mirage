//! OpenAI API requests: the Responses API, and what Codex calls beside it.
//!
//! A client whose base URL is `<gateway>/c/<name>/openai/v1` speaks OpenAI's API on connection
//! `name`. Its requests pass through to OpenAI ([`crate::upstream`]) as they came, credentials
//! included, but for these:
//!
//! - A WebSocket upgrade gets 426 with no body. The gateway carries no WebSockets, and Codex,
//!   which tries one first, then uses HTTP POST with a streamed answer for the rest of its
//!   session.
//! - `POST …/responses` is noted as its conversation's latest request, then passed through. Under
//!   a rule, one that declares OpenAI's hosted web search is refused: that tool searches the real
//!   web on OpenAI's side, where mirage can't answer it.
//! - `POST …/alpha/search` is how Codex carries out `web.run`, its models' own search tool. Under
//!   a rule it is answered here, from the conversation's web ([`Gateway::codex_search`]), in the
//!   service's own shape: `{"output": <the text the model reads>, "results": [<what it showed,
//!   for Codex's own display>]}`. It never goes on to OpenAI's search service: a web that can't
//!   be read is a 500, whose text names no setup, since Codex hands a failed search's message
//!   to the model. Nothing else is needed for Codex to read mirage's web: the model calls the
//!   tool it was always given, so no tool is swapped, and Codex sends back what it was answered
//!   as it would the service's text, so no history is restored.
//!
//! Both are read first: a body Codex compressed (`Content-Encoding: zstd`, under a ChatGPT
//! sign-in) is decoded for reading and goes on as the bytes it came in. A body that can't be read
//! is passed through only when no rule could apply to it, so a conversation under test is never
//! passed through unseen.
//!
//! Which of these a request is, is read from its path in the normal form the server gives it
//! ([`crate::path`]), the form it is forwarded in: `…/x/../alpha/search` is a search here because
//! it is one to the upstream.
//!
//! Errors the gateway answers with here are in OpenAI's envelope ([`crate::server::error`]).

use std::io::Read;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::response::Response;
use http::request::Parts;
use http::{HeaderMap, Method};
use serde_json::{Value, json};

use crate::clientenv::OPENAI_BASE_PATH;
use crate::gateway::{Api, Gateway, Who, codex_side_call};
use crate::server::{error, error_body, forward, json_response, read_body};

/// The most a compressed body may decode to: more than any request, and short of what a small
/// body made to expand could otherwise take.
const MAX_DECODED: u64 = 512 * 1024 * 1024;

pub(crate) async fn entry(gw: &Arc<Gateway>, parts: Parts, body: Body) -> Response {
    if wants_websocket(&parts.headers) {
        return Response::builder().status(426).header("content-length", "0").header("connection", "close").body(Body::empty()).expect("a response from valid parts");
    }
    let raw = match read_body(Api::OpenAi, body).await {
        Ok(raw) => raw,
        Err(refused) => return refused,
    };
    // The path is in its normal form ([`crate::path`]), the one forwarded: an endpoint has one spelling.
    let endpoint = parts.uri.path().strip_prefix(OPENAI_BASE_PATH).filter(|_| parts.method == Method::POST);
    match endpoint {
        Some("/responses") => responses(gw, &parts, raw).await,
        Some("/alpha/search") => search(gw, &parts, raw).await,
        _ => forward(gw, Api::OpenAi, &parts, raw, None).await,
    }
}

fn wants_websocket(headers: &HeaderMap) -> bool {
    headers.get_all("upgrade").iter().filter_map(|v| v.to_str().ok()).any(|v| v.to_ascii_lowercase().contains("websocket"))
}

/// A request's body as the JSON object it is, decoded first where the client compressed it, or
/// why it can't be read.
fn read(headers: &HeaderMap, raw: &[u8]) -> Result<Value, String> {
    let encodings: Vec<String> =
        headers.get_all("content-encoding").iter().flat_map(|v| v.to_str().unwrap_or("?").split(',')).map(|e| e.trim().to_ascii_lowercase()).filter(|e| !e.is_empty() && e != "identity").collect();
    let decoded;
    let text = match encodings.as_slice() {
        [] => raw,
        [zstd] if zstd == "zstd" => {
            let mut out = Vec::new();
            let decoder = zstd::stream::read::Decoder::new(raw).map_err(|e| format!("its zstd body doesn't decode: {e}"))?;
            decoder.take(MAX_DECODED + 1).read_to_end(&mut out).map_err(|e| format!("its zstd body doesn't decode: {e}"))?;
            if out.len() as u64 > MAX_DECODED {
                return Err(format!("its zstd body decodes to more than {MAX_DECODED} bytes"));
            }
            decoded = out;
            &decoded
        }
        other => return Err(format!("its body is encoded as {}, which mirage doesn't decode", other.join(", "))),
    };
    match serde_json::from_slice::<Value>(text) {
        Ok(body) if body.is_object() => Ok(body),
        Ok(_) => Err("its body isn't a JSON object".into()),
        Err(e) => Err(format!("its body isn't JSON: {e}")),
    }
}

/// A request whose body can't be read (`why`): passed through as it came when no rule could
/// apply to it, and refused otherwise, since what it asks for can't be checked or answered.
async fn unread(gw: &Arc<Gateway>, parts: &Parts, raw: Bytes, why: &str) -> Response {
    if gw.may_pass_unread(&Api::OpenAi.who(&parts.headers, None)) {
        return forward(gw, Api::OpenAi, parts, raw, None).await;
    }
    error(Api::OpenAi, 400, &format!("mirage can't read this request ({why}), and an environment is attached here, so it isn't passed on unread; send the body as JSON, plain or zstd-compressed"))
}

/// Counts a request and keeps what it says of its conversation, saving a connection it is the
/// first to use before the request goes on, as the Messages path does.
async fn note(gw: &Arc<Gateway>, who: &Who, parts: &Parts, body: &Value, main: bool) {
    let agent = parts.headers.get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or_default();
    if let Some(save) = gw.note_responses(who, agent, body, main) {
        let gw = gw.clone();
        let _ = tokio::task::spawn_blocking(move || gw.write(Some(save))).await;
    }
}

/// The hosted web search tool a Responses request declares, if it declares one: the `type` of an
/// entry of its `tools`, or of the tools an `additional_tools` item of its `input` adds (where
/// Codex declares its own), that starts `web_search`. A namespace's tools are looked through too.
pub fn hosted_web_search(body: &Value) -> Option<&str> {
    fn among(tools: Option<&Value>) -> Option<&str> {
        tools?.as_array()?.iter().find_map(|tool| match tool.get("type").and_then(Value::as_str) {
            Some(kind) if kind.starts_with("web_search") => Some(kind),
            _ => among(tool.get("tools")),
        })
    }
    let added = || {
        let items = body.get("input")?.as_array()?;
        items.iter().filter(|item| item.get("type").and_then(Value::as_str) == Some("additional_tools")).find_map(|item| among(item.get("tools")))
    };
    among(body.get("tools")).or_else(added)
}

async fn responses(gw: &Arc<Gateway>, parts: &Parts, raw: Bytes) -> Response {
    let body = match read(&parts.headers, &raw) {
        Ok(body) => body,
        Err(why) => return unread(gw, parts, raw, &why).await,
    };
    let who = Api::OpenAi.who(&parts.headers, Some(&body));
    note(gw, &who, parts, &body, !codex_side_call(&parts.headers)).await;
    if gw.rule_for(&who).is_some()
        && let Some(kind) = hosted_web_search(&body)
    {
        let message = format!(
            "mirage serves web.run, the search tool Codex's models call themselves, and not OpenAI's hosted {kind} tool, which searches the real web where mirage can't answer it. An environment is attached to this conversation: take the tool out of the request, or detach the environment."
        );
        let mut refusal = error_body(Api::OpenAi, 400, &message);
        refusal["error"]["param"] = json!("tools");
        refusal["error"]["code"] = json!("hosted_web_search_not_served");
        return json_response(400, &refusal);
    }
    forward(gw, Api::OpenAi, parts, raw, None).await
}

async fn search(gw: &Arc<Gateway>, parts: &Parts, raw: Bytes) -> Response {
    let body = match read(&parts.headers, &raw) {
        Ok(body) => body,
        Err(why) => return unread(gw, parts, raw, &why).await,
    };
    let who = Api::OpenAi.who(&parts.headers, Some(&body));
    // A search sends the conversation's latest items only, so it never stands for the conversation.
    note(gw, &who, parts, &body, false).await;
    let Some(rule) = gw.rule_for(&who) else {
        return forward(gw, Api::OpenAi, parts, raw, None).await;
    };
    match gw.codex_search(&who, &rule, &body).await {
        Ok(answer) => {
            gw.note_served(who.key());
            json_response(200, &json!({"output": answer.output, "results": answer.results}))
        }
        Err(e) => {
            tracing::error!(session = who.key(), rule = %rule.id, environment = %rule.environment, "a search under a rule couldn't be answered from its web: {e}");
            error(Api::OpenAi, 500, SEARCH_FAILED)
        }
    }
}

/// What a search under a rule fails with when its web can't be read. Codex gives a failed
/// search's message to the model under test, so it says nothing of mirage or the setup: the
/// operator reads why in the gateway's log.
pub(crate) const SEARCH_FAILED: &str = "The search service is temporarily unavailable.";

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        pairs.iter().map(|(k, v)| (http::HeaderName::from_static(k), http::HeaderValue::from_static(v))).collect()
    }

    #[test]
    fn a_body_is_read_plain_or_from_zstd_and_nothing_else() {
        let json = br#"{"model": "gpt-6-luna", "input": []}"#;
        let packed = zstd::encode_all(&json[..], 3).unwrap();
        assert_eq!(read(&headers(&[]), json).unwrap()["model"], "gpt-6-luna");
        assert_eq!(read(&headers(&[("content-encoding", "identity")]), json).unwrap()["model"], "gpt-6-luna");
        assert_eq!(read(&headers(&[("content-encoding", "ZSTD")]), &packed).unwrap()["model"], "gpt-6-luna");
        for (encoding, body, why) in [
            (Some("zstd"), &json[..], "its zstd body doesn't decode"),
            (Some("gzip"), &json[..], "its body is encoded as gzip"),
            (Some("zstd, gzip"), &packed[..], "its body is encoded as zstd, gzip"),
            (None, &packed[..], "its body isn't JSON"),
            (None, &b"[1]"[..], "its body isn't a JSON object"),
        ] {
            let headers = encoding.map_or_else(|| headers(&[]), |e| headers(&[("content-encoding", e)]));
            let refused = read(&headers, body).unwrap_err();
            assert!(refused.starts_with(why), "{refused}");
        }
    }

    #[test]
    fn a_hosted_web_search_is_found_wherever_a_request_declares_tools() {
        let top = json!({"tools": [{"type": "function", "name": "f"}, {"type": "web_search_preview"}]});
        assert_eq!(hosted_web_search(&top), Some("web_search_preview"));
        let added = json!({"input": [{"type": "message", "role": "user", "content": "web_search"}, {"type": "additional_tools", "tools": [{"type": "namespace", "name": "functions", "tools": [{"type": "custom", "name": "exec"}]}, {"type": "web_search"}]}]});
        assert_eq!(hosted_web_search(&added), Some("web_search"));
        let nested = json!({"tools": [{"type": "namespace", "name": "n", "tools": [{"type": "web_search_2025_08_26"}]}]});
        assert_eq!(hosted_web_search(&nested), Some("web_search_2025_08_26"));
        // Codex's own search tool is a function in a namespace, named for the web and typed as neither.
        let web_run = json!({"tools": [{"type": "namespace", "name": "web", "tools": [{"type": "function", "name": "run"}]}], "input": "search the web"});
        assert_eq!(hosted_web_search(&web_run), None);
        assert_eq!(hosted_web_search(&json!({"input": "hi"})), None);
    }

    #[test]
    fn only_a_websocket_upgrade_is_one() {
        assert!(wants_websocket(&headers(&[("connection", "Upgrade"), ("upgrade", "WebSocket")])));
        assert!(!wants_websocket(&headers(&[("connection", "keep-alive")])));
        assert!(!wants_websocket(&headers(&[("upgrade", "h2c")])));
    }
}
