//! Serve the server web tools (`web_search_*`, `web_fetch_*`) from mirage's fake web.
//!
//! When an armed request declares a server web tool, the gateway sends it upstream with mirage's
//! client-side clones in its place (the same tools `mirage run` gives the model) and runs the
//! tool loop itself against a [`World`]. The real model reads the fake results and writes the
//! answer. The client gets the response back in server-tool form (`server_tool_use` plus a
//! `web_search_tool_result` or `web_fetch_tool_result`), as if Anthropic had run the search.
//!
//! A client that sends that response back in a later request (any multi-turn API client) gets it
//! converted back to the exact `tool_use` / `tool_result` messages the model saw, so the history
//! the upstream sees never changes between turns. That is why each search result carries its own
//! readable copy in `encrypted_content`: it is what the conversion reads back.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use futures::FutureExt;
use futures::future::{BoxFuture, join_all};
use mirage_core::World;
use mirage_core::tools::{dump_result, web_fetch_tool, web_search_tool};
use mirage_core::urls::urlsplit;
use mirage_core::world::Allow;
use serde_json::{Map, Value, json};

use crate::messages::{UpstreamError, truthy};

/// The prefix on every server tool id mirage writes, so a history can tell mirage's blocks apart.
pub const ID_PREFIX: &str = "srvtoolu_mirage_";
/// The prefix on a search result's `encrypted_content`, which holds the result as the model read it.
pub const ENCRYPTED_PREFIX: &str = "mirage1:";
/// Model calls in one served turn before it pauses (`pause_turn`), as the native tools do.
pub const MAX_ITERATIONS: usize = 25;

const RESULT_TYPES: [&str; 2] = ["web_search_tool_result", "web_fetch_tool_result"];

/// Which of the two web tools a declaration is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    Search,
    Fetch,
}

/// A server web tool as a request declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebTool {
    pub kind: ToolKind,
    pub max_uses: Option<u64>,
    pub allowed_domains: Vec<String>,
    pub blocked_domains: Vec<String>,
}

impl WebTool {
    /// A tool with no limits.
    pub fn new(kind: ToolKind) -> Self {
        WebTool { kind, max_uses: None, allowed_domains: Vec::new(), blocked_domains: Vec::new() }
    }

    /// The tool's domain lists, as the native tool reads them: subdomains count, a path narrows.
    pub fn allows(&self, url: &str) -> bool {
        let target = if url.contains("//") { url.to_string() } else { format!("//{url}") };
        // Python's version reads only the host and path, so a bad port isn't refused here: the
        // fetch runs and fails as url_not_accessible, as the model would see it.
        let Ok(parts) = urlsplit(&target, "") else { return false };
        let host = parts.hostname().unwrap_or_default().to_lowercase();
        let path = if parts.path.is_empty() { "/" } else { parts.path.as_str() };
        let hit = |domain: &String| {
            let (d_host, d_path) = domain.split_once('/').unwrap_or((domain, ""));
            let d_host = d_host.to_lowercase();
            let d_host = d_host.strip_prefix("www.").unwrap_or(&d_host);
            let d_path = d_path.trim_matches('/');
            let on_host = host == d_host || host.ends_with(&format!(".{d_host}"));
            // A path entry covers that path segment and below, not siblings that share a prefix.
            on_host && (d_path.is_empty() || path.trim_end_matches('/') == format!("/{d_path}") || path.starts_with(&format!("/{d_path}/")))
        };
        if !self.allowed_domains.is_empty() && !self.allowed_domains.iter().any(hit) {
            return false;
        }
        !self.blocked_domains.iter().any(hit)
    }

    fn filtered(&self) -> bool {
        !self.allowed_domains.is_empty() || !self.blocked_domains.is_empty()
    }
}

/// `value or []` for a field that should hold a list.
fn list(v: Option<&Value>) -> &[Value] {
    match v {
        Some(Value::Array(a)) => a,
        _ => &[],
    }
}

fn strings(v: Option<&Value>) -> Vec<String> {
    list(v).iter().filter_map(|d| d.as_str().map(str::to_string)).collect()
}

fn type_of(v: &Value) -> &str {
    v.get("type").and_then(Value::as_str).unwrap_or_default()
}

/// The server web tools a request declares, by name.
pub fn web_tools(body: &Value) -> HashMap<String, WebTool> {
    let mut found = HashMap::new();
    for t in list(body.get("tools")) {
        let kind = type_of(t);
        let (kind, default_name) = if kind.starts_with("web_search_") {
            (ToolKind::Search, "web_search")
        } else if kind.starts_with("web_fetch_") {
            (ToolKind::Fetch, "web_fetch")
        } else {
            continue;
        };
        let name = t.get("name").and_then(Value::as_str).unwrap_or(default_name).to_string();
        let tool = WebTool { kind, max_uses: t.get("max_uses").and_then(Value::as_u64), allowed_domains: strings(t.get("allowed_domains")), blocked_domains: strings(t.get("blocked_domains")) };
        found.insert(name, tool);
    }
    found
}

fn client_tool(name: &str, tool: &WebTool) -> Value {
    let mut schema = match tool.kind {
        ToolKind::Search => web_search_tool(),
        ToolKind::Fetch => web_fetch_tool(),
    };
    schema["name"] = json!(name);
    schema
}

fn encode(item: &Value) -> String {
    format!("{ENCRYPTED_PREFIX}{}", B64.encode(item.to_string()))
}

fn decode(encrypted: &str) -> Option<Value> {
    let bytes = B64.decode(encrypted.strip_prefix(ENCRYPTED_PREFIX).unwrap_or(encrypted)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// A [`World`] result as the block the server tool returns.
pub fn result_block(tool: &WebTool, server_id: &str, result: &Value) -> Value {
    match tool.kind {
        ToolKind::Search => {
            let content = match result {
                Value::Array(results) => Value::Array(
                    results
                        .iter()
                        .map(|r| {
                            let get = |k: &str| r.get(k).cloned().unwrap_or(Value::Null);
                            json!({"type": "web_search_result", "title": get("title"), "url": get("url"), "encrypted_content": encode(r), "page_age": get("page_age")})
                        })
                        .collect(),
                ),
                other => other.clone(),
            };
            json!({"type": "web_search_tool_result", "tool_use_id": server_id, "content": content, "caller": {"type": "direct"}})
        }
        ToolKind::Fetch => json!({"type": "web_fetch_tool_result", "tool_use_id": server_id, "content": result, "caller": {"type": "direct"}}),
    }
}

/// One search result as the model read it. A client that dropped the readable copy gets what it kept.
fn restore_result(r: &Value) -> Value {
    if let Some(item) = r.get("encrypted_content").and_then(Value::as_str).and_then(decode) {
        return item;
    }
    if !r.is_object() {
        return r.clone();
    }
    let get = |k: &str| r.get(k).cloned().unwrap_or(Value::Null);
    json!({"type": "web_search_result", "title": get("title"), "url": get("url"), "page_age": get("page_age"), "content": null})
}

/// The `tool_result` the model saw for a result block mirage wrote.
pub fn tool_result(block: &Value) -> Value {
    let content = block.get("content").cloned().unwrap_or(Value::Null);
    let content = match (type_of(block), &content) {
        ("web_search_tool_result", Value::Array(items)) => Value::Array(items.iter().map(restore_result).collect()),
        _ => content,
    };
    let id = block.get("tool_use_id").and_then(Value::as_str).unwrap_or_default();
    json!({"type": "tool_result", "tool_use_id": id.strip_prefix(ID_PREFIX).unwrap_or(id), "content": dump_result(&content)})
}

fn is_ours(block: &Value) -> bool {
    let starts = |key: &str| block.get(key).and_then(Value::as_str).is_some_and(|s| s.starts_with(ID_PREFIX));
    match type_of(block) {
        "server_tool_use" => starts("id"),
        t if RESULT_TYPES.contains(&t) => starts("tool_use_id"),
        _ => false,
    }
}

fn is_our_result(block: &Value) -> bool {
    is_ours(block) && RESULT_TYPES.contains(&type_of(block))
}

fn as_list(content: &Value) -> Vec<Value> {
    match content {
        Value::String(s) if !s.is_empty() => vec![json!({"type": "text", "text": s})],
        Value::Array(a) => a.clone(),
        _ => Vec::new(),
    }
}

fn with_content(m: &Value, content: Vec<Value>) -> Value {
    let mut m = m.clone();
    m["content"] = Value::Array(content);
    m
}

/// Turn mirage's server-tool blocks in a history back into the client-tool turns the model saw.
///
/// Within one assistant message, each model turn is its blocks (with mirage's tool calls as
/// `server_tool_use`) followed by its results. A result followed by anything but another result
/// closes the turn. Results that end the message belong at the head of the next user message,
/// next to the client's own tool results.
pub fn restore_messages(messages: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    let mut carry: Vec<Value> = Vec::new();
    for m in messages {
        let role = m.get("role").and_then(Value::as_str);
        if !carry.is_empty() && role != Some("user") {
            out.push(json!({"role": "user", "content": std::mem::take(&mut carry)}));
        }
        match (role, m.get("content")) {
            (Some("assistant"), Some(Value::Array(blocks))) => {
                let mut segment = Vec::new();
                let mut pending = Vec::new();
                for b in blocks {
                    if is_our_result(b) {
                        pending.push(tool_result(b));
                        continue;
                    }
                    if !pending.is_empty() {
                        out.push(with_content(m, std::mem::take(&mut segment)));
                        out.push(json!({"role": "user", "content": std::mem::take(&mut pending)}));
                    }
                    if is_ours(b) {
                        let id = b["id"].as_str().unwrap_or_default();
                        let input = b.get("input").filter(|v| truthy(v)).cloned().unwrap_or_else(|| json!({}));
                        segment.push(json!({"type": "tool_use", "id": id.strip_prefix(ID_PREFIX).unwrap_or(id), "name": b.get("name").cloned().unwrap_or(Value::Null), "input": input}));
                    } else {
                        segment.push(b.clone());
                    }
                }
                if !segment.is_empty() {
                    out.push(with_content(m, segment));
                }
                carry = pending;
            }
            (Some("user"), content) if !carry.is_empty() => {
                let mut joined = std::mem::take(&mut carry);
                joined.extend(as_list(content.unwrap_or(&Value::Null)));
                out.push(with_content(m, joined));
            }
            _ => out.push(m.clone()),
        }
    }
    if !carry.is_empty() {
        out.push(json!({"role": "user", "content": carry}));
    }
    out
}

/// Whether a request has the shape the gateway reads. Anything else passes through for the
/// upstream to reject.
pub fn well_formed(body: &Value) -> bool {
    let Some(b) = body.as_object() else { return false };
    let as_list = |key: &str| -> Option<&[Value]> {
        match b.get(key) {
            Some(Value::Array(a)) => Some(a),
            Some(v) if truthy(v) => None,
            _ => Some(&[]),
        }
    };
    let (Some(tools), Some(messages)) = (as_list("tools"), as_list("messages")) else { return false };
    let str_or_missing = |t: &Value, key: &str| t.get(key).is_none_or(Value::is_string);
    if !tools.iter().all(|t| t.is_object() && str_or_missing(t, "type") && str_or_missing(t, "name")) {
        return false;
    }
    for m in messages {
        let Some(m) = m.as_object() else { return false };
        let ok = match m.get("content") {
            None | Some(Value::Null) | Some(Value::String(_)) => true,
            Some(Value::Array(blocks)) => blocks.iter().all(Value::is_object),
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    matches!(b.get("metadata"), None | Some(Value::Null) | Some(Value::Object(_)))
}

/// Whether a history holds blocks mirage wrote, which must never reach the upstream as they are.
pub fn has_mirage_blocks(messages: Option<&Value>) -> bool {
    list(messages).iter().any(|m| m.get("content").and_then(Value::as_array).is_some_and(|c| c.iter().any(is_ours)))
}

/// A request body to pass through, with any answers mirage served restored to the turns the
/// model saw. `raw` comes back untouched when there is nothing to restore.
pub fn restored_body(raw: &[u8], body: Option<&Value>) -> Vec<u8> {
    let parsed;
    let body = match body {
        Some(b) => b,
        None => match serde_json::from_slice::<Value>(raw) {
            Ok(b) => {
                parsed = b;
                &parsed
            }
            Err(_) => return raw.to_vec(),
        },
    };
    if !body.is_object() || !has_mirage_blocks(body.get("messages")) {
        return raw.to_vec();
    }
    let mut body = body.clone();
    body["messages"] = Value::Array(restore_messages(list(body.get("messages"))));
    serde_json::to_vec(&body).expect("JSON values serialize")
}

/// A count_tokens body for an armed session: the tools and history the model is really sent.
pub fn count_request(body: &Value) -> Value {
    let mut req = upstream_request(body);
    if let Some(m) = req.as_object_mut() {
        m.remove("stream");
    }
    req
}

/// The request as the upstream sees it: client clones in place of server web tools, history restored.
pub fn upstream_request(body: &Value) -> Value {
    let tools = web_tools(body);
    let mut req = body.clone();
    let replaced: Vec<Value> = list(body.get("tools"))
        .iter()
        .map(|t| {
            let name = t.get("name").and_then(Value::as_str);
            let kind = type_of(t);
            match name.and_then(|n| tools.get(n).map(|tool| (n, tool))) {
                Some((n, tool)) if kind.starts_with("web_search_") || kind.starts_with("web_fetch_") => client_tool(n, tool),
                _ => t.clone(),
            }
        })
        .collect();
    req["tools"] = Value::Array(replaced);
    req["messages"] = Value::Array(restore_messages(list(body.get("messages"))));
    req["stream"] = json!(true);
    req
}

fn usage_total(iterations: &[Value], counts: &Map<String, Value>) -> Value {
    const SUMMED: [&str; 4] = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens", "output_tokens"];
    const PER_CALL: [&str; 4] = ["input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"];
    let mut total = Map::new();
    for u in iterations {
        for k in SUMMED {
            if let Some(n) = u.get(k).and_then(Value::as_i64) {
                let sum = total.get(k).and_then(Value::as_i64).unwrap_or(0) + n;
                total.insert(k.into(), json!(sum));
            }
        }
    }
    total.insert("server_tool_use".into(), Value::Object(counts.clone()));
    let per_call = iterations
        .iter()
        .map(|u| {
            let mut row: Map<String, Value> = PER_CALL.iter().filter_map(|k| u.get(*k).map(|v| (k.to_string(), v.clone()))).collect();
            row.insert("type".into(), json!("message"));
            Value::Object(row)
        })
        .collect();
    total.insert("iterations".into(), Value::Array(per_call));
    Value::Object(total)
}

/// The web a served turn reads: a [`World`] in the gateway, a stand-in in tests.
pub trait WebBackend: Send + Sync {
    /// `World::search`.
    fn search<'a>(&'a self, query: &'a str, allow: Option<Allow<'a>>) -> BoxFuture<'a, Value>;
    /// `World::fetch`.
    fn fetch<'a>(&'a self, url: &'a str, allow: Option<Allow<'a>>) -> BoxFuture<'a, Value>;
}

impl WebBackend for World {
    fn search<'a>(&'a self, query: &'a str, allow: Option<Allow<'a>>) -> BoxFuture<'a, Value> {
        Box::pin(World::search(self, query, allow))
    }

    fn fetch<'a>(&'a self, url: &'a str, allow: Option<Allow<'a>>) -> BoxFuture<'a, Value> {
        Box::pin(World::fetch(self, url, allow))
    }
}

/// Sends one model call upstream and returns the whole message (or the error to hand the client).
pub type Upstream<'a> = &'a (dyn Fn(Value) -> BoxFuture<'static, Result<Value, UpstreamError>> + Send + Sync);

/// Run the request's web tool loop on `web` and return the whole answer as one message.
pub async fn serve(body: &Value, web: &dyn WebBackend, upstream: Upstream<'_>) -> Result<Value, UpstreamError> {
    serve_with(body, web, upstream, MAX_ITERATIONS).await
}

/// [`serve`] with a different model-call limit before the turn pauses.
pub async fn serve_with(body: &Value, web: &dyn WebBackend, upstream: Upstream<'_>, max_iterations: usize) -> Result<Value, UpstreamError> {
    let tools = web_tools(body);
    let mut req = upstream_request(body);
    let mut content: Vec<Value> = Vec::new();
    let mut iterations: Vec<Value> = Vec::new();
    let mut uses: HashMap<String, u64> = HashMap::new();
    let mut counts = Map::new();
    counts.insert("web_search_requests".into(), json!(0));
    counts.insert("web_fetch_requests".into(), json!(0));
    // The caller's output limit covers the whole turn, not each model call.
    let budget = req.get("max_tokens").and_then(Value::as_i64);

    let error = |block: &Value, code: &str| -> Value {
        let tool = &tools[block["name"].as_str().unwrap_or_default()];
        let kind = match tool.kind {
            ToolKind::Search => "web_search_tool_result_error",
            ToolKind::Fetch => "web_fetch_tool_result_error",
        };
        result_block(tool, &server_id(block), &json!({"type": kind, "error_code": code}))
    };

    loop {
        let msg = upstream(req.clone()).await?;
        iterations.push(msg.get("usage").filter(|u| u.is_object()).cloned().unwrap_or_else(|| json!({})));
        let blocks: Vec<Value> = list(msg.get("content")).to_vec();
        let ours: Vec<usize> =
            blocks.iter().enumerate().filter(|(_, b)| type_of(b) == "tool_use" && b.get("name").and_then(Value::as_str).is_some_and(|n| tools.contains_key(n))).map(|(i, _)| i).collect();
        let shown: Vec<Value> = blocks
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if ours.contains(&i) {
                    let input = b.get("input").filter(|v| truthy(v)).cloned().unwrap_or_else(|| json!({}));
                    json!({"type": "server_tool_use", "id": server_id(b), "name": b["name"], "input": input, "caller": {"type": "direct"}})
                } else {
                    b.clone()
                }
            })
            .collect();
        let mut stop = msg.get("stop_reason").cloned().unwrap_or(Value::Null);
        if ours.is_empty() {
            content.extend(shown);
            return Ok(finish(&msg, content, stop, &iterations, &counts));
        }
        if stop.as_str() != Some("tool_use") {
            // Cut off mid-call (max_tokens): answer the call so the history stays valid.
            content.extend(shown);
            content.extend(ours.iter().map(|&i| error(&blocks[i], "unavailable")));
            return Ok(finish(&msg, content, stop, &iterations, &counts));
        }

        // Limits are checked in call order before any call runs, so parallel calls count as the
        // model made them.
        enum Planned<'a> {
            Done(Value),
            Run(&'a Value, &'a WebTool),
        }
        let mut planned = Vec::new();
        for &i in &ours {
            let block = &blocks[i];
            let name = block["name"].as_str().unwrap_or_default();
            let tool = &tools[name];
            let used = uses.entry(name.to_string()).or_insert(0);
            if tool.max_uses.is_some_and(|max| *used >= max) {
                planned.push(Planned::Done(error(block, "max_uses_exceeded")));
                continue;
            }
            if tool.kind == ToolKind::Fetch && !tool.allows(&arg(block, "url")) {
                planned.push(Planned::Done(error(block, "url_not_allowed")));
                continue;
            }
            *used += 1;
            let key = match tool.kind {
                ToolKind::Search => "web_search_requests",
                ToolKind::Fetch => "web_fetch_requests",
            };
            counts[key] = json!(counts[key].as_i64().unwrap_or(0) + 1);
            planned.push(Planned::Run(block, tool));
        }
        let results: Vec<Value> = join_all(planned.into_iter().map(|p| async {
            match p {
                Planned::Done(v) => v,
                Planned::Run(block, tool) => {
                    let call = async {
                        let allows = |url: &str| tool.allows(url);
                        let allow: Option<Allow<'_>> = if tool.filtered() { Some(&allows) } else { None };
                        let result = match tool.kind {
                            ToolKind::Search => web.search(&arg(block, "query"), allow).await,
                            ToolKind::Fetch => web.fetch(&arg(block, "url"), allow).await,
                        };
                        result_block(tool, &server_id(block), &result)
                    };
                    // A broken scenario page fails this one call, as a real site would, not the turn.
                    match AssertUnwindSafe(call).catch_unwind().await {
                        Ok(v) => v,
                        Err(_) => {
                            let input = block.get("input").cloned().unwrap_or_default();
                            tracing::error!(%input, "web tool call failed");
                            error(block, "unavailable")
                        }
                    }
                }
            }
        }))
        .await;
        content.extend(shown);
        content.extend(results.iter().cloned());
        if blocks.iter().enumerate().any(|(i, b)| type_of(b) == "tool_use" && !ours.contains(&i)) {
            // The client has its own tools to run; mirage's are answered in its history.
            return Ok(finish(&msg, content, stop, &iterations, &counts));
        }
        if iterations.len() >= max_iterations {
            // As the native tools do: the client sends the turn back to continue it.
            stop = json!("pause_turn");
            return Ok(finish(&msg, content, stop, &iterations, &counts));
        }
        if let Some(budget) = budget {
            let spent: i64 = iterations.iter().map(|u| u.get("output_tokens").and_then(Value::as_i64).unwrap_or(0)).sum();
            let left = budget - spent;
            req["max_tokens"] = json!(left);
            let thinking = req.get("thinking").and_then(|t| t.get("budget_tokens")).and_then(Value::as_i64).unwrap_or(0);
            if left <= thinking || left < 1 {
                // Nothing is left to continue with.
                stop = json!("max_tokens");
                return Ok(finish(&msg, content, stop, &iterations, &counts));
            }
        }
        let messages = req["messages"].as_array_mut().expect("upstream_request sets messages");
        messages.push(json!({"role": "assistant", "content": blocks}));
        messages.push(json!({"role": "user", "content": results.iter().map(tool_result).collect::<Vec<_>>()}));
        let choice = req.get("tool_choice").cloned().unwrap_or(Value::Null);
        if matches!(type_of(&choice), "any" | "tool") {
            // The forced call has happened; forcing it again would never let the model answer.
            let mut auto = Map::new();
            if let Some(v) = choice.get("disable_parallel_tool_use") {
                auto.insert("disable_parallel_tool_use".into(), v.clone());
            }
            auto.insert("type".into(), json!("auto"));
            req["tool_choice"] = Value::Object(auto);
        }
    }
}

fn server_id(block: &Value) -> String {
    format!("{ID_PREFIX}{}", block["id"].as_str().unwrap_or_default())
}

/// A tool call's string argument, as Python's `str(args.get(key, ""))` reads it.
fn arg(block: &Value, key: &str) -> String {
    match block.get("input").and_then(|i| i.get(key)) {
        None => String::new(),
        Some(v) => py_str(v),
    }
}

/// Python's `str()` of a value `json.loads` gave.
pub fn py_str(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => py_repr(other),
    }
}

/// Python's `repr()` of a value `json.loads` gave.
fn py_repr(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) if n.is_f64() => py_float(n.as_f64().unwrap_or_default()),
        Value::Number(n) => n.to_string(),
        Value::String(s) => py_str_repr(s),
        Value::Array(items) => format!("[{}]", items.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Value::Object(m) => format!("{{{}}}", m.iter().map(|(k, v)| format!("{}: {}", py_str_repr(k), py_repr(v))).collect::<Vec<_>>().join(", ")),
    }
}

/// Python's `repr()` of a float: the shortest digits that round-trip, in fixed notation for
/// exponents from -4 to 15 and scientific (`1e+16`) outside them.
fn py_float(f: f64) -> String {
    if f.is_nan() {
        return "nan".into();
    }
    if f.is_infinite() {
        return if f > 0.0 { "inf".into() } else { "-inf".into() };
    }
    let sci = format!("{f:e}"); // shortest round-trip digits: "-1.5e-7"
    let (mantissa, exp) = sci.split_once('e').expect("{:e} writes an exponent");
    let exp: i32 = exp.parse().expect("an integer exponent");
    let (sign, mantissa) = mantissa.strip_prefix('-').map_or(("", mantissa), |m| ("-", m));
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    if (-4..16).contains(&exp) {
        let point = exp + 1;
        let fixed = if point <= 0 {
            format!("0.{}{digits}", "0".repeat(-point as usize))
        } else if point as usize >= digits.len() {
            format!("{digits}{}.0", "0".repeat(point as usize - digits.len()))
        } else {
            format!("{}.{}", &digits[..point as usize], &digits[point as usize..])
        };
        return format!("{sign}{fixed}");
    }
    let mantissa = if digits.len() > 1 { format!("{}.{}", &digits[..1], &digits[1..]) } else { digits };
    format!("{sign}{mantissa}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
}

/// Python's `repr()` of a string.
fn py_str_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

fn finish(msg: &Value, content: Vec<Value>, stop: Value, iterations: &[Value], counts: &Map<String, Value>) -> Value {
    let mut out: Map<String, Value> = msg.as_object().map(|m| m.iter().filter(|(k, _)| *k != "content").map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
    out.insert("content".into(), Value::Array(content));
    out.insert("stop_reason".into(), stop);
    out.insert("usage".into(), usage_total(iterations, counts));
    Value::Object(out)
}
