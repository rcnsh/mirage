//! The gateway's HTTP server: Anthropic Messages API traffic, OpenAI API traffic
//! ([`crate::openai`]) and mirage's control API.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{delete, get};
use futures::{FutureExt, StreamExt};
use http::request::Parts;
use http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use mirage_core::Variant;
use serde::Serialize;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::clientenv::CONNECTION_PREFIX;
use crate::clientfetch::Tap;
use crate::gateway::{Api, CALLER_HEADER, Gateway, Published, SESSION_HEADER, Summary, TOKEN_HEADER, Target, Who, who};
use crate::messages::{UpstreamError, accumulate, render_sse, sse_events, truthy};
use crate::upstream::{Provider, chatgpt_sign_in, misdirected, openai_url};
use crate::webtools;

/// Hop-by-hop headers and ones the gateway sets itself.
const DROP_REQUEST: [&str; 10] = ["host", "content-length", "connection", "keep-alive", "transfer-encoding", "upgrade", "proxy-connection", SESSION_HEADER, TOKEN_HEADER, CALLER_HEADER];
const DROP_RESPONSE: [&str; 4] = ["connection", "keep-alive", "transfer-encoding", "upgrade"];

/// Everything at or under this path is the control API's, so nothing under it can reach the
/// upstream.
const CONTROL: &str = "/mirage/api";

pub(crate) fn router(gateway: Arc<Gateway>) -> Router {
    let control = control_router(gateway.clone());
    Router::new()
        .fallback(move |State(gw): State<Arc<Gateway>>, req: Request| async move {
            let req = match normalised(req) {
                Ok(req) => req,
                Err(refused) => return refused,
            };
            let path = req.uri().path();
            if path == CONTROL || path.strip_prefix(CONTROL).is_some_and(|rest| rest.starts_with('/')) {
                return control_call(control, req).await;
            }
            entry(gw, req).await
        })
        .with_state(gateway)
}

fn normalised(mut req: Request) -> Result<Request, Response> {
    let path = crate::path::normal(req.uri().path());
    if path == req.uri().path() {
        return Ok(req);
    }
    let bad = |e: &dyn std::fmt::Display| error(Api::of_path(&path), 400, &format!("bad path: {e}"));
    *req.uri_mut() = with_path(req.uri(), &path).map_err(|e| bad(&e))?;
    Ok(req)
}

fn with_path(uri: &Uri, path: &str) -> Result<Uri, http::Error> {
    let path_and_query = match uri.query() {
        Some(q) => format!("{path}?{q}"),
        None => path.to_owned(),
    };
    let mut parts = uri.clone().into_parts();
    parts.path_and_query = Some(path_and_query.parse::<http::uri::PathAndQuery>()?);
    Ok(Uri::from_parts(parts)?)
}

pub(crate) fn json_response(status: u16, body: &impl Serialize) -> Response {
    Response::builder().status(status).header("content-type", "application/json").body(Body::from(serde_json::to_vec(body).expect("JSON values serialize"))).expect("a response from valid parts")
}

pub(crate) fn error_body(api: Api, status: u16, message: &str) -> Value {
    match api {
        Api::Anthropic => {
            let kind = match status {
                400 => "invalid_request_error",
                404 => "not_found_error",
                _ => "api_error",
            };
            json!({"type": "error", "error": {"type": kind, "message": message}})
        }
        Api::OpenAi => {
            let kind = if status < 500 { "invalid_request_error" } else { "server_error" };
            json!({"error": {"message": message, "type": kind, "param": null, "code": null}})
        }
    }
}

pub(crate) fn error(api: Api, status: u16, message: &str) -> Response {
    json_response(status, &error_body(api, status, message))
}

fn unreachable(api: Api, upstream: &str, e: &reqwest::Error) -> Value {
    error_body(api, 502, &format!("mirage gateway can't reach {upstream}: {e:?}"))
}

async fn entry(gw: Arc<Gateway>, req: Request) -> Response {
    let (mut parts, body) = req.into_parts();
    if let Err(resp) = connection_from_path(&mut parts) {
        return resp;
    }
    if Api::of_path(parts.uri.path()) == Api::OpenAi {
        return crate::openai::entry(&gw, parts, body).await;
    }
    let raw = match read_body(Api::Anthropic, body).await {
        Ok(raw) => raw,
        Err(resp) => return resp,
    };
    let path = parts.uri.path();
    if parts.method == Method::POST && path == "/v1/messages" {
        return messages(&gw, parts, raw).await;
    }
    if parts.method == Method::POST && path.starts_with("/v1/messages/") {
        let body = side_body(&gw, &parts, &raw);
        return passthrough(&gw, &parts, body, None).await;
    }
    passthrough(&gw, &parts, raw, None).await
}

pub(crate) async fn read_body(api: Api, body: Body) -> Result<Bytes, Response> {
    axum::body::to_bytes(body, usize::MAX).await.map_err(|e| error(api, 400, &format!("couldn't read the request body: {e}")))
}

/// Moves the connection from the path into the session header, so everything after reads the
/// request as sent to a plain base URL.
fn connection_from_path(parts: &mut Parts) -> Result<(), Response> {
    // The prefix with no name after it (`/c/`, which the normal form writes `/c`) names no
    // connection, and is refused as a name that isn't one.
    let path = parts.uri.path();
    let Some(rest) = path.strip_prefix(CONNECTION_PREFIX).or_else(|| (path == CONNECTION_PREFIX.trim_end_matches('/')).then_some("")) else { return Ok(()) };
    let (name, path) = rest.split_once('/').map_or((rest, "/".to_owned()), |(n, p)| (n, format!("/{p}")));
    // The path's API is the client's, so the one whose errors it reads.
    let api = Api::of_path(&path);
    let bad = |message: String| error(api, 400, &message);
    let name = crate::clientenv::check_session(name).map_err(|e| bad(format!("the connection in the URL path: {e}")))?.to_owned();
    if let Some(header) = parts.headers.get(SESSION_HEADER)
        && header.to_str().ok().map(str::trim) != Some(name.as_str())
    {
        return Err(bad(format!("the URL path names connection {name:?} but {SESSION_HEADER} names {header:?}; set one of them")));
    }
    if path == "/mirage" || path.starts_with("/mirage/") {
        return Err(error(Api::Anthropic, 404, "the control API isn't under a connection's path"));
    }
    parts.uri = with_path(&parts.uri, &path).map_err(|e| bad(format!("bad path: {e}")))?;
    parts.headers.insert(SESSION_HEADER, HeaderValue::from_str(&name).expect("a checked session name is a valid header value"));
    Ok(())
}

fn upstream_url(upstream: &str, parts: &Parts) -> String {
    let query = parts.uri.query().map(|q| format!("?{q}")).unwrap_or_default();
    format!("{upstream}{}{query}", parts.uri.path())
}

fn bound_for(gw: &Gateway, api: Api, parts: &Parts) -> Result<(String, String), Response> {
    let openai_base = "an OpenAI client's base URL is the gateway's, or its connection's (/c/<name>), followed by /openai/v1";
    let (upstream, url) = match api {
        Api::Anthropic if chatgpt_sign_in(&parts.headers) => {
            let message = format!("this request carries a ChatGPT sign-in and its path is the Anthropic API's; mirage doesn't send a sign-in's token there: {openai_base}");
            return Err(error(Api::OpenAi, 400, &message));
        }
        Api::Anthropic => {
            let upstream = gw.upstream();
            let url = upstream_url(&upstream, parts);
            (upstream, url)
        }
        Api::OpenAi => {
            let configured = gw.openai_upstream();
            let url = openai_url(configured.as_ref(), &gw.chatgpt_upstream(), &parts.headers, parts.uri.path(), parts.uri.query()).map_err(|e| error(api, 404, &e.to_string()))?;
            let own = configured.as_ref().and_then(|upstream| upstream.takes(&parts.headers));
            let upstream = own.unwrap_or_else(|| url.split('?').next().unwrap_or_default()).to_string();
            (upstream, url)
        }
    };
    let Some(wrong) = misdirected(&url, &parts.headers) else { return Ok((upstream, url)) };
    // The client's API is its credentials', whatever path it was pointed at.
    let (client, base) = match wrong.credentials {
        Provider::Anthropic => (Api::Anthropic, "an Anthropic client's base URL is the gateway's, or its connection's (/c/<name>), with nothing after it"),
        Provider::OpenAi => (Api::OpenAi, openai_base),
    };
    let message = format!(
        "this request carries {} credentials and its path goes to {} ({upstream}); mirage doesn't hand one provider's credentials to the other: {base}",
        wrong.credentials.name(),
        wrong.host.name()
    );
    Err(error(client, 400, &message))
}

pub(crate) fn forwarded_headers(headers: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for (name, value) in headers {
        if !DROP_REQUEST.contains(&name.as_str()) {
            out.append(name.clone(), value.clone());
        }
    }
    out
}

/// With `watch` (the session's id), the response is read for its WebFetch calls on the way.
async fn passthrough(gw: &Arc<Gateway>, parts: &Parts, body: Bytes, watch: Option<Who>) -> Response {
    forward(gw, Api::Anthropic, parts, body, watch).await
}

pub(crate) async fn forward(gw: &Arc<Gateway>, api: Api, parts: &Parts, body: Bytes, watch: Option<Who>) -> Response {
    let (upstream, url) = match bound_for(gw, api, parts) {
        Ok(bound) => bound,
        Err(refused) => return refused,
    };
    let mut headers = forwarded_headers(&parts.headers);
    if watch.is_some() {
        // So the tap can read it; the client gets the same message.
        headers.insert("accept-encoding", HeaderValue::from_static("identity"));
    }
    let mut request = gw.raw_http.request(parts.method.clone(), url).headers(headers);
    if !body.is_empty() {
        request = request.body(body);
    }
    let resp = match request.send().await {
        Ok(resp) => resp,
        Err(e) => return json_response(502, &unreachable(api, &upstream, &e)),
    };
    let status = resp.status();
    let mut builder = Response::builder().status(status.as_u16());
    for (name, value) in resp.headers() {
        if !DROP_RESPONSE.contains(&name.as_str()) {
            builder = builder.header(name, value);
        }
    }
    let encoded = resp.headers().contains_key("content-encoding");
    let stream = resp.bytes_stream();
    let body = match watch {
        Some(who) if status == StatusCode::OK && !encoded => Body::from_stream(tapped(gw.clone(), who, stream)),
        _ => Body::from_stream(stream),
    };
    builder.body(body).expect("a response from valid parts")
}

/// Each WebFetch call is recorded as its block ends, before the client gets the chunk that ends
/// it.
fn tapped(gw: Arc<Gateway>, who: Who, stream: impl futures::Stream<Item = reqwest::Result<Bytes>> + Send + 'static) -> impl futures::Stream<Item = reqwest::Result<Bytes>> + Send + 'static {
    let mut tap = Some(Tap::new(move |args| gw.saw_fetch(&who, args)));
    let mut stream = Box::pin(stream);
    async_stream::stream! {
        while let Some(chunk) = stream.next().await {
            if let (Some(t), Ok(bytes)) = (tap.as_mut(), &chunk)
                && std::panic::catch_unwind(AssertUnwindSafe(|| t.feed(bytes))).is_err()
            {
                // The tap only watches; it must never change what the client gets.
                tracing::error!("WebFetch tap stopped");
                tap = None;
            }
            yield chunk;
        }
        if let Some(t) = tap.take()
            && std::panic::catch_unwind(AssertUnwindSafe(|| t.close())).is_err()
        {
            tracing::error!("WebFetch tap failed at the end of the stream");
        }
    }
}

/// A body for another `/v1/messages/` endpoint (count_tokens): counted as the model would be sent it.
fn side_body(gw: &Gateway, parts: &Parts, raw: &Bytes) -> Bytes {
    let Ok(mut body) = serde_json::from_slice::<Value>(raw) else { return raw.clone() };
    if !webtools::well_formed(&body) {
        return raw.clone();
    }
    if parts.uri.path().ends_with("/batches")
        && let Some(requests) = body.get_mut("requests").and_then(Value::as_array_mut)
    {
        // A batch holds whole requests; restore each one's history (batches are never served).
        let mut changed = false;
        for item in requests.iter_mut() {
            if let Some(params) = item.get_mut("params")
                && webtools::well_formed(params)
                && webtools::has_mirage_blocks(params.get("messages"))
            {
                let restored = webtools::restore_messages(params["messages"].as_array().map(Vec::as_slice).unwrap_or_default());
                params["messages"] = Value::Array(restored);
                changed = true;
            }
        }
        return if changed { serde_json::to_vec(&body).expect("JSON values serialize").into() } else { raw.clone() };
    }
    if gw.rule_for(&who(&parts.headers, Some(&body))).is_some() && !webtools::web_tools(&body).is_empty() {
        // A gateway web is dated today unless its environment names a later day, and a count loads no web.
        return serde_json::to_vec(&webtools::count_request(&body, mirage_core::library::today())).expect("JSON values serialize").into();
    }
    webtools::restored_body(raw, Some(&body)).into()
}

async fn messages(gw: &Arc<Gateway>, parts: Parts, raw: Bytes) -> Response {
    let body = match serde_json::from_slice::<Value>(&raw) {
        Ok(b) if webtools::well_formed(&b) => b,
        _ => return passthrough(gw, &parts, raw, None).await,
    };
    let who = who(&parts.headers, Some(&body));
    let agent = parts.headers.get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or_default();
    // Written on a blocking thread, and before the request goes on: a connection is saved when
    // a client first uses its name.
    if let Some(save) = gw.note(&who, agent, &body) {
        let gw = gw.clone();
        let _ = tokio::task::spawn_blocking(move || gw.write(Some(save))).await;
    }
    let Some(rule) = gw.rule_for(&who) else {
        return passthrough(gw, &parts, webtools::restored_body(&raw, Some(&body)).into(), None).await;
    };
    if webtools::web_tools(&body).is_empty() {
        // Never let the cache rewrite break a turn.
        let rewritten = match AssertUnwindSafe(gw.cached_page(&who, &rule, &body)).catch_unwind().await {
            Ok(r) => r,
            Err(_) => {
                tracing::error!("fetch summary rewrite failed");
                Summary::AsIs
            }
        };
        let out = match &rewritten {
            Summary::Page(b) => webtools::restored_body(&serde_json::to_vec(b).expect("JSON values serialize"), Some(b)),
            Summary::AsIs => webtools::restored_body(&raw, Some(&body)),
            Summary::Stale(url) => {
                return error(Api::Anthropic, 400, &format!("unable to read {url}"));
            }
        };
        return passthrough(gw, &parts, out.into(), Some(who)).await;
    }

    let world = match gw.world(&who, &rule) {
        Ok(w) => w,
        // The environment changed on disk since it was armed.
        Err(e) => return error(Api::Anthropic, 500, &format!("mirage can't load {}: {e}", rule.environment)),
    };
    let (base, url) = match bound_for(gw, Api::Anthropic, &parts) {
        Ok(bound) => bound,
        Err(refused) => return refused,
    };
    let headers = forwarded_headers(&parts.headers);
    let caller = gw.clone();
    let upstream = move |req: Value| -> futures::future::BoxFuture<'static, Result<Value, UpstreamError>> {
        let (gw, base, url, headers) = (caller.clone(), base.clone(), url.clone(), headers.clone());
        Box::pin(async move { call_upstream(&gw, &base, &url, headers, &req).await })
    };
    let web = Published { gateway: gw, world: world.clone(), who: &who, rule: &rule };
    let message = match webtools::serve_with(&body, &web, &upstream, gw.max_iterations).await {
        Ok(m) => m,
        Err(e) => return upstream_error(e),
    };
    gw.note_served(&who);
    if body.get("stream").is_some_and(truthy) {
        return Response::builder().status(200).header("content-type", "text/event-stream; charset=utf-8").body(Body::from(render_sse(&message))).expect("a response from valid parts");
    }
    json_response(200, &message)
}

fn upstream_error(e: UpstreamError) -> Response {
    let mut builder = Response::builder().status(e.status);
    for (k, v) in &e.headers {
        builder = builder.header(k, v);
    }
    builder.body(Body::from(e.body)).expect("a response from valid parts")
}

async fn call_upstream(gw: &Gateway, base: &str, url: &str, mut headers: HeaderMap, body: &Value) -> Result<Value, UpstreamError> {
    headers.insert("accept-encoding", HeaderValue::from_static("gzip"));
    headers.insert("accept", HeaderValue::from_static("text/event-stream"));
    headers.insert("content-type", HeaderValue::from_static("application/json"));
    let send = gw.api_http.post(url).headers(headers).body(serde_json::to_vec(body).expect("JSON values serialize")).send().await;
    let resp = match send {
        Ok(r) => r,
        Err(e) => return Err(UpstreamError::json(502, &unreachable(Api::Anthropic, base, &e))),
    };
    if resp.status() != StatusCode::OK {
        let status = resp.status().as_u16();
        let content_type = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("application/json").to_string();
        let body = resp.bytes().await.map(|b| b.to_vec()).unwrap_or_default();
        return Err(UpstreamError { status, body, headers: vec![("content-type".into(), content_type)] });
    }
    let bytes = resp.bytes().await.map_err(UpstreamError::broken)?;
    let events = sse_events(&bytes).map_err(UpstreamError::broken)?;
    accumulate(events)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// `get` routes answer `HEAD` too.
fn control_router(gw: Arc<Gateway>) -> Router {
    Router::new()
        .route("/mirage/api/status", get(|State(gw): State<Arc<Gateway>>| async move { json_response(200, &gw.status()) }))
        .route("/mirage/api/sessions", get(|State(gw): State<Arc<Gateway>>| async move { json_response(200, &gw.conversations()) }))
        .route("/mirage/api/sessions/{id}/messages", get(session_messages))
        .route("/mirage/api/sessions/{id}/history", get(session_history))
        .route("/mirage/api/rules", get(|State(gw): State<Arc<Gateway>>| async move { json_response(200, &gw.rule_rows()) }).post(arm).delete(disarm_all))
        .route("/mirage/api/rules/{id}", delete(disarm_one))
        .route("/mirage/api/targets", get(readings))
        .route("/mirage/api/connections", get(|State(gw): State<Arc<Gateway>>| async move { json_response(200, &gw.connections()) }).post(add_connection))
        .route("/mirage/api/connections/{name}", delete(remove_connection))
        .route("/mirage/api/events", get(events))
        .fallback(no_route)
        .method_not_allowed_fallback(no_route)
        .layer(middleware::from_fn_with_state(gw.clone(), guard))
        .with_state(gw)
}

async fn control_call(control: Router, req: Request) -> Response {
    let Ok(mut resp) = control.oneshot(req).await;
    // Axum lists the methods a path has on a method it lacks; the control API answers that with a
    // plain 404, and tells a caller without the token nothing about its routes.
    resp.headers_mut().remove(http::header::ALLOW);
    resp
}

/// The token, then the caller: a request without the token learns nothing else, and an operator
/// on a connection under test learns nothing of the test.
async fn guard(State(gw): State<Arc<Gateway>>, req: Request, next: Next) -> Response {
    let given = req.headers().get(TOKEN_HEADER).map(HeaderValue::as_bytes).unwrap_or_default();
    if !constant_time_eq(given, gw.token().as_bytes()) {
        let error = format!("missing or wrong {TOKEN_HEADER}: use the token the gateway started with ({}, or MIRAGE_TOKEN if it was set)", gw.token_path().display());
        return json_response(401, &json!({"error": error}));
    }
    if let Some(caller) = req.headers().get(CALLER_HEADER).and_then(|v| v.to_str().ok()).filter(|c| !c.is_empty())
        && gw.under_test(caller)
    {
        return json_response(403, &json!({"error": format!("{caller} is a connection under test: the control API isn't reachable from inside a test")}));
    }
    next.run(req).await
}

async fn no_route(method: Method, uri: Uri) -> Response {
    json_response(404, &json!({"error": format!("no control route {method} {}", uri.path())}))
}

/// Percent-decoded (segment 0 is the empty one before the first `/`), so a name the control API
/// lists is one it can be given back: a client names its connection and conversation with any
/// header value, and `mirage mcp` percent-encodes them.
fn segment(uri: &Uri, index: usize) -> String {
    let raw = uri.path().split('/').nth(index).unwrap_or_default();
    percent_encoding::percent_decode_str(raw).decode_utf8_lossy().into_owned()
}

fn session_id(uri: &Uri) -> Option<String> {
    Some(segment(uri, 4)).filter(|id| !id.is_empty())
}

fn query(uri: &Uri, name: &str) -> Option<String> {
    url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes()).find(|(k, _)| k == name).map(|(_, v)| v.into_owned())
}

/// The connection `?connection=` names: `Some(None)` for an empty one, which is no connection.
fn on_connection(uri: &Uri) -> Option<Option<String>> {
    query(uri, "connection").map(|name| Some(name).filter(|name| !name.is_empty()))
}

/// The conversation listed as `id`: the one on the connection `?connection=` names, else the
/// only one. A client chooses its conversation's id, so several conversations may be listed
/// under one, which then names none of them: a 409 that lists who each is.
fn session(gw: &Gateway, uri: &Uri, id: &str) -> Result<Who, Response> {
    if let Some(on) = on_connection(uri) {
        return Ok(Who::listed(id, on.as_deref()));
    }
    match gw.find(id) {
        Ok(Some(who)) => Ok(who),
        Ok(None) => Err(json_response(404, &json!({"error": format!("no session {id}")}))),
        Err(several) => Err(shared(id, &several)),
    }
}

fn shared(name: &str, several: &[Who]) -> Response {
    let each: Vec<String> = several
        .iter()
        .map(|who| match (&who.connection, &who.conversation) {
            (Some(c), Some(_)) => format!("a conversation on connection {c}"),
            (Some(c), None) => format!("connection {c}"),
            (None, _) => "a conversation on no connection".into(),
        })
        .collect();
    let error = format!("{name} is {}: name the connection of the one meant", each.join(", and "));
    json_response(409, &json!({"error": error, "conversations": several}))
}

async fn session_messages(State(gw): State<Arc<Gateway>>, method: Method, uri: Uri) -> Response {
    let Some(id) = session_id(&uri) else { return no_route(method, uri).await };
    let who = match session(&gw, &uri, &id) {
        Ok(who) => who,
        Err(refused) => return refused,
    };
    match gw.transcript(&who) {
        Some(turns) => json_response(200, &turns),
        None => json_response(404, &json!({"error": format!("no session {id}")})),
    }
}

async fn session_history(State(gw): State<Arc<Gateway>>, method: Method, uri: Uri) -> Response {
    let Some(id) = session_id(&uri) else { return no_route(method, uri).await };
    let who = match session(&gw, &uri, &id) {
        Ok(who) => who,
        Err(refused) => return refused,
    };
    match gw.history(&who) {
        Some(Ok(turns)) => json_response(200, &turns),
        // A message neither the user's nor the assistant's: no history holds it.
        Some(Err(e)) => json_response(422, &json!({"error": e.to_string()})),
        None => json_response(404, &json!({"error": format!("no session {id}")})),
    }
}

async fn arm(State(gw): State<Arc<Gateway>>, body: Body) -> Response {
    let raw = axum::body::to_bytes(body, usize::MAX).await.unwrap_or_default();
    match blocking(&gw, move |gw| arm_from(gw, &raw)).await {
        Ok(rule) => json_response(201, &rule),
        Err(e) => json_response(400, &json!({"error": e})),
    }
}

async fn disarm_all(State(gw): State<Arc<Gateway>>) -> Response {
    json_response(200, &json!({"removed": blocking(&gw, |gw| gw.disarm(None)).await}))
}

async fn disarm_one(State(gw): State<Arc<Gateway>>, uri: Uri) -> Response {
    // `/mirage/api/rules/{id}`
    let id = segment(&uri, 4);
    let rule = id.clone();
    if blocking(&gw, move |gw| gw.disarm(Some(&rule))).await == 0 {
        return json_response(404, &json!({"error": format!("no rule {id}")}));
    }
    json_response(200, &json!({"removed": 1}))
}

async fn add_connection(State(gw): State<Arc<Gateway>>, body: Body) -> Response {
    let raw = axum::body::to_bytes(body, usize::MAX).await.unwrap_or_default();
    let name = serde_json::from_slice::<Value>(&raw).ok().and_then(|v| v.get("name").and_then(Value::as_str).map(str::to_string));
    let Some(name) = name else { return json_response(400, &json!({"error": "the body must be {\"name\": connection name}"})) };
    match blocking(&gw, move |gw| gw.add_connection(&name)).await {
        Ok(c) => json_response(201, &c),
        Err(e) => json_response(400, &json!({"error": e.0})),
    }
}

async fn remove_connection(State(gw): State<Arc<Gateway>>, uri: Uri) -> Response {
    // `/mirage/api/connections/{name}`
    let name = segment(&uri, 4);
    let named = name.clone();
    if !blocking(&gw, move |gw| gw.remove_connection(&named)).await {
        return json_response(404, &json!({"error": format!("no connection {name}")}));
    }
    json_response(200, &json!({"removed": 1}))
}

/// The web log: everyone's, a connection's (`?connection=`), one conversation's (`?session=` on
/// that connection), or what a bare `?session=` reads, a conversation of that id or the connection
/// of that name, a 409 where it reads more than one way.
async fn events(State(gw): State<Arc<Gateway>>, uri: Uri) -> Response {
    match (query(&uri, "session"), on_connection(&uri)) {
        (None, None) => json_response(200, &gw.web_log(None)),
        (None, Some(on)) => json_response(200, &gw.web_log_on(on.as_deref())),
        (Some(id), Some(on)) => json_response(200, &gw.web_log_of(&Who::listed(&id, on.as_deref()))),
        (Some(name), None) => match gw.web_log_as(&name) {
            Ok(log) => json_response(200, &log),
            Err(several) => shared(&name, &several),
        },
    }
}

/// Runs a control change on a blocking thread: arming loads an environment, and every change
/// writes `gateway.json`.
async fn blocking<T: Send + 'static>(gw: &Arc<Gateway>, f: impl FnOnce(&Gateway) -> T + Send + 'static) -> T {
    let gw = gw.clone();
    match tokio::task::spawn_blocking(move || f(&gw)).await {
        Ok(out) => out,
        Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
        Err(e) => panic!("control change stopped: {e}"),
    }
}

/// `POST /mirage/api/rules`: `{"environment": path, "variant": "tampered" | "control", "target":
/// target}`, `target` in [`Target`]'s shape.
fn arm_from(gw: &Gateway, raw: &[u8]) -> Result<crate::gateway::RuleRow, String> {
    let data: Value = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    let data = data.as_object().ok_or("the body must be a JSON object")?;
    let environment = data.get("environment").ok_or("missing environment")?;
    let variant = data.get("variant").cloned().unwrap_or_else(|| json!("tampered"));
    let (Some(environment), Some(variant)) = (environment.as_str(), variant.as_str()) else {
        return Err("environment and variant must be strings".into());
    };
    let variant = match variant {
        "tampered" => Variant::Tampered,
        "control" => Variant::Control,
        other => return Err(format!("unknown variant {other:?}: use tampered, control")),
    };
    let shapes = r#"Give {"kind": "everyone"}, {"kind": "connection", "name": …} or {"kind": "conversation", "name": …, "connection": …} (connection optional)"#;
    let Some(t) = data.get("target").filter(|t| !t.is_null()) else { return Err(format!("missing target. {shapes}")) };
    let target = serde_json::from_value::<Target>(t.clone()).map_err(|e| e.to_string());
    // serde lets other fields stand beside a variant that has none of its own.
    let target = target.and_then(|target| match target {
        Target::Everyone if t.as_object().is_some_and(|fields| fields.len() > 1) => Err("everyone takes no other field".into()),
        target => Ok(target),
    });
    let target = target.map_err(|e| format!("target {t} isn't one: {e}. {shapes}"))?;
    gw.arm_row(environment, variant, &target).map_err(|e| e.0)
}

/// `GET /mirage/api/targets?name=<name>`: what `name` could name, as [`Gateway::readings`]
/// lists it: `{"name": name, "readings": [target, …]}`.
async fn readings(State(gw): State<Arc<Gateway>>, uri: Uri) -> Response {
    let query = uri.query().unwrap_or_default();
    let name = url::form_urlencoded::parse(query.as_bytes()).find(|(k, _)| k == "name").map(|(_, v)| v.into_owned()).filter(|n| !n.is_empty());
    let Some(name) = name else { return json_response(400, &json!({"error": "give the name to read: ?name=<name>"})) };
    json_response(200, &json!({"readings": gw.readings(&name), "name": name}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GatewayConfig;
    use crate::upstream::OpenAiUpstream;

    /// Where a request is bound, decided as [`forward`] decides it and without sending it.
    fn bound(gw: &Gateway, target: &str, headers: &[(&'static str, &'static str)]) -> (String, String) {
        let mut request = http::Request::post(target);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let (parts, ()) = request.body(()).unwrap().into_parts();
        bound_for(gw, Api::of_path(parts.uri.path()), &parts).unwrap_or_else(|refused| panic!("{target} is refused with {}", refused.status()))
    }

    #[test]
    fn a_chatgpt_sign_in_is_bound_for_chatgpt_whatever_the_openai_upstream() {
        const ROUTER: &str = "https://llm-router.example/api/v1";
        let home = tempfile::tempdir().unwrap();
        let mut config = GatewayConfig::new("token", home.path(), home.path().join("snapshots"));
        config.openai_upstream = Some(OpenAiUpstream::shell(ROUTER));
        let gw = Gateway::new(&config).unwrap();
        let chatgpt = [("authorization", "Bearer eyJ-chatgpt-token"), ("chatgpt-account-id", "acct")];
        let key = [("authorization", "Bearer sk-proj-abc")];

        assert_eq!(bound(&gw, "/openai/v1/responses?a=b", &chatgpt), ("https://chatgpt.com/backend-api/codex/responses".to_owned(), "https://chatgpt.com/backend-api/codex/responses?a=b".to_owned()));
        assert_eq!(bound(&gw, "/openai/v1/alpha/search", &chatgpt).1, "https://chatgpt.com/backend-api/codex/alpha/search");
        assert_eq!(bound(&gw, "/openai/v1/responses?a=b", &key), (ROUTER.to_owned(), format!("{ROUTER}/responses?a=b")));
        gw.set_openai_upstream(Some(OpenAiUpstream::chosen(ROUTER)));
        assert_eq!(bound(&gw, "/openai/v1/responses", &chatgpt).1, "https://chatgpt.com/backend-api/codex/responses");
        assert_eq!(bound(&gw, "/openai/v1/responses", &key).1, format!("{ROUTER}/responses"));
        gw.set_openai_upstream(None);
        assert_eq!(bound(&gw, "/openai/v1/responses", &chatgpt).1, "https://chatgpt.com/backend-api/codex/responses");
        assert_eq!(bound(&gw, "/openai/v1/responses", &key).1, "https://api.openai.com/v1/responses");
    }
}
