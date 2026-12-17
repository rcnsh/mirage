//! The Messages API's streamed (SSE) form: rebuild a message from events, and write one back out.
//!
//! The gateway reads a stream with mirage-model's SSE decoder and gives an `error` event mirage-model's
//! status for its type, but rebuilds the message ([`accumulate`]) and writes it back ([`render_sse`]) with
//! its own code, on JSON as it came. mirage-model's typed message can't keep the order the API sent its
//! fields in, and it rebuilds an `error` event without the `request_id` beside it, so swapping would change
//! the bytes of every reply a client gets. `tests/messages.rs` pins those bytes.

use mirage_model::status_for;
use mirage_model::stream::SseDecoder;
use serde_json::{Map, Value, json};

/// The upstream API answered with an error, as an HTTP status or as an `error` event. The gateway
/// hands it to the client as this status, body and headers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpstreamError {
    pub status: u16,
    pub body: Vec<u8>,
    pub headers: Vec<(String, String)>,
}

impl UpstreamError {
    pub fn json(status: u16, body: &Value) -> Self {
        UpstreamError { status, body: body.to_string().into_bytes(), headers: vec![("content-type".into(), "application/json".into())] }
    }

    /// A 502 for a stream that can't be read as a whole message.
    pub fn broken(what: impl std::fmt::Display) -> Self {
        Self::json(502, &json!({"type": "error", "error": {"type": "api_error", "message": format!("upstream stream broken: {what}")}}))
    }
}

impl std::fmt::Display for UpstreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "upstream returned {}", self.status)
    }
}

impl std::error::Error for UpstreamError {}

/// Each `data:` payload of a server-sent event stream, parsed, framed by mirage-model's
/// [`SseDecoder`] (lines end in LF, CRLF or CR).
pub fn sse_events(body: impl AsRef<[u8]>) -> Result<Vec<Value>, serde_json::Error> {
    let mut decoder = SseDecoder::new();
    let mut frames = decoder.push(body.as_ref());
    frames.extend(decoder.finish());
    frames.iter().map(|f| serde_json::from_str(&f.data)).collect()
}

fn obj(v: &Value, what: &str) -> Result<Map<String, Value>, UpstreamError> {
    v.as_object().cloned().ok_or_else(|| UpstreamError::broken(format!("{what} is not an object")))
}

fn index(ev: &Value) -> Result<usize, UpstreamError> {
    ev.get("index").and_then(Value::as_u64).map(|i| i as usize).ok_or_else(|| UpstreamError::broken("an event without an index"))
}

fn text_of<'a>(d: &'a Value, key: &str) -> Result<&'a str, UpstreamError> {
    d.get(key).and_then(Value::as_str).ok_or_else(|| UpstreamError::broken(format!("a delta without {key}")))
}

fn append(block: &mut Map<String, Value>, key: &str, more: &str) {
    let mut s = block.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
    s.push_str(more);
    block.insert(key.into(), Value::String(s));
}

/// The complete message a stream of Messages API events describes.
///
/// An `error` event becomes that error, with the status the API gives its type; a stream that
/// can't be read as one whole message (no `message_start`, events out of order, closed before
/// its end) is a 502.
pub fn accumulate(events: impl IntoIterator<Item = Value>) -> Result<Value, UpstreamError> {
    let mut message: Option<Map<String, Value>> = None;
    let mut partial: std::collections::HashMap<usize, String> = Default::default();
    let mut stopped = false;
    for ev in events {
        let t = ev.get("type").and_then(Value::as_str).unwrap_or_default();
        if t == "error" {
            let kind = ev.get("error").and_then(|e| e.get("type")).and_then(Value::as_str).unwrap_or("api_error");
            return Err(UpstreamError::json(status_for(kind), &ev));
        }
        if t == "message_start" {
            let mut m = obj(ev.get("message").unwrap_or(&Value::Null), "message_start's message")?;
            m.insert("content".into(), json!([]));
            message = Some(m);
            continue;
        }
        if t == "ping" {
            continue;
        }
        let Some(msg) = message.as_mut() else { return Err(UpstreamError::broken(format!("{t} before message_start"))) };
        let content = msg.get_mut("content").and_then(Value::as_array_mut).expect("set at message_start");
        match t {
            "content_block_start" => {
                let block = obj(ev.get("content_block").unwrap_or(&Value::Null), "content_block")?;
                // A tool call's input arrives as input_json_delta, whatever its start held; so
                // does any other block's that starts with an input object (mcp_tool_use, and
                // whatever comes next), as mirage-model's decoder reads them.
                if matches!(block.get("type").and_then(Value::as_str), Some("tool_use" | "server_tool_use")) || block.get("input").is_some_and(Value::is_object) {
                    partial.insert(index(&ev)?, String::new());
                }
                content.push(Value::Object(block));
            }
            "content_block_delta" => {
                let i = index(&ev)?;
                let block = content.get_mut(i).and_then(Value::as_object_mut).ok_or_else(|| UpstreamError::broken(format!("a delta for block {i}, which hasn't started")))?;
                let d = ev.get("delta").ok_or_else(|| UpstreamError::broken("a delta event without a delta"))?;
                match d.get("type").and_then(Value::as_str) {
                    Some("text_delta") => append(block, "text", text_of(d, "text")?),
                    Some("input_json_delta") => {
                        let more = text_of(d, "partial_json")?;
                        partial.get_mut(&i).ok_or_else(|| UpstreamError::broken(format!("input for block {i}, which isn't a tool call")))?.push_str(more);
                    }
                    Some("thinking_delta") => append(block, "thinking", text_of(d, "thinking")?),
                    Some("signature_delta") => append(block, "signature", text_of(d, "signature")?),
                    Some("citations_delta") => {
                        let citation = d.get("citation").cloned().ok_or_else(|| UpstreamError::broken("a citations delta without a citation"))?;
                        let list = block.entry("citations").or_insert_with(|| json!([]));
                        list.as_array_mut().ok_or_else(|| UpstreamError::broken("citations is not a list"))?.push(citation);
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let i = index(&ev)?;
                if let Some(raw) = partial.remove(&i) {
                    let block = content.get_mut(i).and_then(Value::as_object_mut).ok_or_else(|| UpstreamError::broken(format!("block {i} stopped before it started")))?;
                    // Some proxies send the whole input in content_block_start and no deltas.
                    let input = if raw.is_empty() {
                        block.get("input").filter(|v| truthy(v)).cloned().unwrap_or_else(|| json!({}))
                    } else {
                        // Arguments cut off by max_tokens parse as nothing; the stop reason says so.
                        serde_json::from_str(&raw).unwrap_or_else(|_| json!({}))
                    };
                    block.insert("input".into(), input);
                }
            }
            "message_delta" => {
                if let Some(delta) = ev.get("delta").filter(|v| truthy(v)) {
                    for (k, v) in obj(delta, "message_delta's delta")? {
                        msg.insert(k, v);
                    }
                }
                let mut usage = msg.get("usage").and_then(Value::as_object).cloned().unwrap_or_default();
                if let Some(more) = ev.get("usage").filter(|v| truthy(v)) {
                    usage.extend(obj(more, "message_delta's usage")?);
                }
                msg.insert("usage".into(), Value::Object(usage));
            }
            "message_stop" => stopped = true,
            _ => {}
        }
    }
    let Some(message) = message else { return Err(UpstreamError::broken("no message_start")) };
    // Closed mid-answer: never pass a partial answer off as whole.
    if !stopped && !message.get("stop_reason").is_some_and(truthy) {
        return Err(UpstreamError::broken("no message_stop"));
    }
    Ok(Value::Object(message))
}

/// Python's truthiness for a JSON value.
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn event(payload: &Value) -> String {
    format!("event: {}\ndata: {}\n\n", payload["type"].as_str().unwrap_or_default(), payload)
}

fn block_events(index: usize, block: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let empty = Map::new();
    let b = block.as_object().unwrap_or(&empty);
    let kind = b.get("type").and_then(Value::as_str).unwrap_or_default();
    let present = |key: &str| b.get(key).filter(|v| truthy(v));
    match kind {
        "text" => {
            let mut start: Map<String, Value> = b.iter().filter(|(k, _)| *k != "text" && *k != "citations").map(|(k, v)| (k.clone(), v.clone())).collect();
            if b.contains_key("citations") {
                start.insert("citations".into(), json!([]));
            }
            start.insert("text".into(), json!(""));
            out.push(json!({"type": "content_block_start", "index": index, "content_block": start}));
            for c in b.get("citations").and_then(Value::as_array).into_iter().flatten() {
                out.push(json!({"type": "content_block_delta", "index": index, "delta": {"type": "citations_delta", "citation": c}}));
            }
            if let Some(text) = present("text") {
                out.push(json!({"type": "content_block_delta", "index": index, "delta": {"type": "text_delta", "text": text}}));
            }
        }
        "thinking" => {
            out.push(json!({"type": "content_block_start", "index": index, "content_block": {"type": "thinking", "thinking": "", "signature": ""}}));
            if let Some(thinking) = present("thinking") {
                out.push(json!({"type": "content_block_delta", "index": index, "delta": {"type": "thinking_delta", "thinking": thinking}}));
            }
            if let Some(signature) = present("signature") {
                out.push(json!({"type": "content_block_delta", "index": index, "delta": {"type": "signature_delta", "signature": signature}}));
            }
        }
        "tool_use" | "server_tool_use" => {
            let mut start = b.clone();
            start.insert("input".into(), json!({}));
            out.push(json!({"type": "content_block_start", "index": index, "content_block": start}));
            let input = present("input").cloned().unwrap_or_else(|| json!({}));
            out.push(json!({"type": "content_block_delta", "index": index, "delta": {"type": "input_json_delta", "partial_json": input.to_string()}}));
        }
        // Results, redacted thinking and anything newer arrive whole.
        _ => out.push(json!({"type": "content_block_start", "index": index, "content_block": block})),
    }
    out.push(json!({"type": "content_block_stop", "index": index}));
    out
}

/// A complete message as the event stream the API would have sent for it.
pub fn render_sse(message: &Value) -> String {
    let empty = Map::new();
    let m = message.as_object().unwrap_or(&empty);
    let usage = m.get("usage").and_then(Value::as_object).cloned().unwrap_or_default();
    let mut head: Map<String, Value> = m.iter().filter(|(k, _)| !matches!(k.as_str(), "content" | "stop_reason" | "stop_sequence" | "stop_details")).map(|(k, v)| (k.clone(), v.clone())).collect();
    head.insert("content".into(), json!([]));
    head.insert("stop_reason".into(), Value::Null);
    head.insert("stop_sequence".into(), Value::Null);
    let mut start_usage: Map<String, Value> =
        ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"].iter().filter_map(|k| usage.get(*k).map(|v| (k.to_string(), v.clone()))).collect();
    start_usage.insert("output_tokens".into(), json!(1));
    head.insert("usage".into(), Value::Object(start_usage));

    let mut out = event(&json!({"type": "message_start", "message": head}));
    for (i, block) in m.get("content").and_then(Value::as_array).into_iter().flatten().enumerate() {
        for ev in block_events(i, block) {
            out.push_str(&event(&ev));
        }
    }
    let mut delta = Map::new();
    delta.insert("stop_reason".into(), m.get("stop_reason").cloned().unwrap_or(Value::Null));
    delta.insert("stop_sequence".into(), m.get("stop_sequence").cloned().unwrap_or(Value::Null));
    if let Some(details) = m.get("stop_details") {
        delta.insert("stop_details".into(), details.clone());
    }
    out.push_str(&event(&json!({"type": "message_delta", "delta": delta, "usage": usage})));
    out.push_str(&event(&json!({"type": "message_stop"})));
    out
}
