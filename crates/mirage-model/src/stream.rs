//! The streamed (server-sent events) form of a reply: decode events, rebuild the message from them,
//! and write a message back out as events.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::Error;
use crate::types::{ApiErrorBody, ContentBlock, Extra, Response, StopReason, open_enum};

open_enum! {
    /// One event of a streamed reply.
    #[derive(Clone, Debug, PartialEq)]
    pub enum StreamEvent {
        /// The reply starts; `message` has no content yet.
        "message_start" => MessageStart(MessageStart),
        /// A content block starts.
        "content_block_start" => ContentBlockStart(ContentBlockStart),
        /// More of a content block.
        "content_block_delta" => ContentBlockDelta(ContentBlockDelta),
        /// A content block is complete.
        "content_block_stop" => ContentBlockStop(ContentBlockStop),
        /// The stop reason and final usage.
        "message_delta" => MessageDelta(MessageDelta),
        /// The reply is complete.
        "message_stop" => MessageStop(Empty),
        /// Keep-alive.
        "ping" => Ping(Empty),
        /// The API failed mid-stream.
        "error" => Error(ErrorEvent),
    }
}

/// `message_start`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MessageStart {
    /// The reply so far.
    pub message: Response,
    /// Other fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// `content_block_start`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContentBlockStart {
    /// The block's position in the content.
    pub index: usize,
    /// The block as it starts (empty text, `{}` input), or whole for result blocks.
    pub content_block: ContentBlock,
    /// Other fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// `content_block_delta`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContentBlockDelta {
    /// The block it extends.
    pub index: usize,
    /// What to add.
    pub delta: Delta,
    /// Other fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// `content_block_stop`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContentBlockStop {
    /// The finished block.
    pub index: usize,
    /// Other fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// `message_delta`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MessageDelta {
    /// Top-level message fields that changed: `stop_reason`, `stop_sequence`, `stop_details`, `container`.
    #[serde(default)]
    pub delta: Map<String, Value>,
    /// Usage fields to merge over the message's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Map<String, Value>>,
    /// Other fields, such as `context_management`.
    #[serde(flatten)]
    pub extra: Extra,
}

/// `error`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ErrorEvent {
    /// What failed.
    pub error: ApiErrorBody,
    /// Other fields.
    #[serde(flatten)]
    pub extra: Extra,
}

/// An event with no fields of its own (`message_stop`, `ping`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Empty {
    /// Any fields it has anyway.
    #[serde(flatten)]
    pub extra: Extra,
}

open_enum! {
    /// What a `content_block_delta` adds.
    #[derive(Clone, Debug, PartialEq)]
    pub enum Delta {
        /// Text for a text block.
        "text_delta" => Text(TextDelta),
        /// A piece of a tool call's JSON input.
        "input_json_delta" => InputJson(InputJsonDelta),
        /// Thinking text.
        "thinking_delta" => Thinking(ThinkingDelta),
        /// A thinking block's signature.
        "signature_delta" => Signature(SignatureDelta),
        /// A citation for a text block.
        "citations_delta" => Citations(CitationsDelta),
    }
}

/// `text_delta`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextDelta {
    /// The text to append.
    pub text: String,
}

/// `input_json_delta`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InputJsonDelta {
    /// JSON text to append; only the concatenation parses.
    pub partial_json: String,
}

/// `thinking_delta`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThinkingDelta {
    /// Thinking text to append.
    pub thinking: String,
}

/// `signature_delta`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignatureDelta {
    /// Signature text to append.
    pub signature: String,
}

/// `citations_delta`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CitationsDelta {
    /// One citation to add to the block's `citations`.
    pub citation: Value,
}

impl StreamEvent {
    /// The event's `type` tag.
    pub fn kind(&self) -> &str {
        match self {
            StreamEvent::MessageStart(_) => "message_start",
            StreamEvent::ContentBlockStart(_) => "content_block_start",
            StreamEvent::ContentBlockDelta(_) => "content_block_delta",
            StreamEvent::ContentBlockStop(_) => "content_block_stop",
            StreamEvent::MessageDelta(_) => "message_delta",
            StreamEvent::MessageStop(_) => "message_stop",
            StreamEvent::Ping(_) => "ping",
            StreamEvent::Error(_) => "error",
            StreamEvent::Other(v) => v.get("type").and_then(Value::as_str).unwrap_or(""),
        }
    }

    /// The event as the API frames it: `event: <type>\ndata: <json>\n\n`.
    pub fn to_sse(&self) -> String {
        let data = serde_json::to_string(self).expect("events serialize");
        format!("event: {}\ndata: {data}\n\n", self.kind())
    }
}

/// One server-sent event: its `event:` name and its `data:` lines joined.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SseFrame {
    /// The `event:` field, if any.
    pub event: Option<String>,
    /// The `data:` lines joined with newlines.
    pub data: String,
}

impl SseFrame {
    /// The frame's data as a Messages API event.
    pub fn parse(&self) -> Result<StreamEvent, Error> {
        serde_json::from_str(&self.data).map_err(|e| Error::Stream(format!("bad event data ({e}): {}", truncate(&self.data, 200))))
    }
}

/// Splits a byte stream into server-sent events. Chunks may break anywhere, even inside a UTF-8 character.
#[derive(Debug, Default)]
pub struct SseDecoder {
    buf: Vec<u8>,
    frame: SseFrame,
    has_data: bool,
}

impl SseDecoder {
    /// A decoder with nothing read yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads `chunk` and returns the events it completed.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseFrame> {
        self.buf.extend_from_slice(chunk);
        let mut frames = Vec::new();
        while let Some(end) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=end).collect();
            line.pop();
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if let Some(frame) = self.line(&String::from_utf8_lossy(&line)) {
                frames.push(frame);
            }
        }
        frames
    }

    /// Ends the stream, returning an event the stream left without its closing blank line.
    pub fn finish(&mut self) -> Option<SseFrame> {
        if !self.buf.is_empty() {
            let rest = std::mem::take(&mut self.buf);
            let line = String::from_utf8_lossy(&rest).into_owned();
            if let Some(frame) = self.line(line.trim_end_matches('\r')) {
                return Some(frame);
            }
        }
        self.has_data.then(|| self.take())
    }

    fn line(&mut self, line: &str) -> Option<SseFrame> {
        if line.is_empty() {
            return self.has_data.then(|| self.take());
        }
        if line.starts_with(':') {
            return None;
        }
        let (field, value) = line.split_once(':').map_or((line, ""), |(f, v)| (f, v.strip_prefix(' ').unwrap_or(v)));
        match field {
            "event" => self.frame.event = Some(value.to_owned()),
            "data" => {
                if self.has_data {
                    self.frame.data.push('\n');
                }
                self.frame.data.push_str(value);
                self.has_data = true;
            }
            _ => {}
        }
        None
    }

    fn take(&mut self) -> SseFrame {
        self.has_data = false;
        std::mem::take(&mut self.frame)
    }
}

/// Decodes a whole SSE body into events.
pub fn decode_sse(body: &[u8]) -> Result<Vec<StreamEvent>, Error> {
    let mut decoder = SseDecoder::new();
    let mut frames = decoder.push(body);
    frames.extend(decoder.finish());
    frames.iter().map(SseFrame::parse).collect()
}

/// Rebuilds the complete reply from a stream's events, the way the Python gateway's `accumulate` does.
#[derive(Debug, Default)]
pub struct Accumulator {
    message: Option<Response>,
    partial_json: HashMap<usize, String>,
    stopped: bool,
}

impl Accumulator {
    /// An accumulator that has seen no events.
    pub fn new() -> Self {
        Self::default()
    }

    /// The reply so far, once `message_start` has arrived.
    pub fn message(&self) -> Option<&Response> {
        self.message.as_ref()
    }

    /// Applies one event. An `error` event becomes the API error it describes.
    pub fn push(&mut self, event: &StreamEvent) -> Result<(), Error> {
        let message = match (event, self.message.as_mut()) {
            (StreamEvent::MessageStart(start), _) => {
                let mut message = start.message.clone();
                message.content.clear();
                self.message = Some(message);
                return Ok(());
            }
            (StreamEvent::Error(e), message) => {
                return Err(match Error::from_stream_error(&e.error) {
                    Error::ContentFiltered { message: text, .. } => Error::ContentFiltered { message: text, usage: message.map(|m| Box::new(m.usage.clone())) },
                    other => other,
                });
            }
            (StreamEvent::Ping(_) | StreamEvent::Other(_), _) => return Ok(()),
            (_, None) => return Err(Error::Stream(format!("{} before message_start", event.kind()))),
            (_, Some(message)) => message,
        };
        match event {
            StreamEvent::ContentBlockStart(start) => {
                if start.index != message.content.len() {
                    return Err(Error::Stream(format!("content block {} started out of order", start.index)));
                }
                let mut block = start.content_block.clone();
                // Any block that starts with an input object (tool_use, server_tool_use, mcp_tool_use, and
                // whatever comes next) has its input streamed as input_json_delta.
                if input_of(&mut block).is_some() {
                    self.partial_json.insert(start.index, String::new());
                }
                message.content.push(block);
            }
            StreamEvent::ContentBlockDelta(d) => {
                let block = message.content.get_mut(d.index).ok_or_else(|| Error::Stream(format!("delta for missing block {}", d.index)))?;
                apply_delta(block, &d.delta, self.partial_json.get_mut(&d.index));
            }
            StreamEvent::ContentBlockStop(stop) => {
                if let Some(raw) = self.partial_json.remove(&stop.index)
                    && let Some(input) = message.content.get_mut(stop.index).and_then(input_of)
                {
                    // Some proxies send the whole input in content_block_start and no deltas.
                    // Arguments cut off by max_tokens become {}; the stop reason says why.
                    *input = if raw.is_empty() { if input.is_null() { json!({}) } else { input.take() } } else { serde_json::from_str(&raw).unwrap_or_else(|_| json!({})) };
                }
            }
            StreamEvent::MessageDelta(d) => {
                for (key, value) in &d.delta {
                    match key.as_str() {
                        "stop_reason" => message.stop_reason = value.as_str().map(StopReason::from),
                        "stop_sequence" => message.stop_sequence = value.as_str().map(str::to_owned),
                        _ => {
                            message.extra.insert(key.clone(), value.clone());
                        }
                    }
                }
                if let Some(usage) = &d.usage {
                    let Value::Object(mut merged) = serde_json::to_value(&message.usage)? else { unreachable!("usage is an object") };
                    // A null in the delta means "not reported"; the SDK keeps the earlier count.
                    merged.extend(usage.iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k.clone(), v.clone())));
                    message.usage = serde_json::from_value(Value::Object(merged))?;
                }
            }
            StreamEvent::MessageStop(_) => self.stopped = true,
            _ => {}
        }
        Ok(())
    }

    /// The complete reply. Fails if the stream ended before the reply did, so a partial answer never passes as whole.
    pub fn finish(self) -> Result<Response, Error> {
        let message = self.message.ok_or_else(|| Error::Stream("no message_start".into()))?;
        if !self.stopped {
            return Err(Error::Stream("no message_stop".into()));
        }
        Ok(message)
    }
}

fn apply_delta(block: &mut ContentBlock, delta: &Delta, partial_json: Option<&mut String>) {
    match (block, delta) {
        (ContentBlock::Text(b), Delta::Text(d)) => b.text.push_str(&d.text),
        (ContentBlock::Text(b), Delta::Citations(d)) => {
            let citations = b.extra.entry("citations").or_insert_with(|| Value::Array(vec![]));
            if let Value::Array(list) = citations {
                list.push(d.citation.clone());
            } else {
                *citations = Value::Array(vec![d.citation.clone()]);
            }
        }
        (ContentBlock::Thinking(b), Delta::Thinking(d)) => b.thinking.push_str(&d.thinking),
        (ContentBlock::Thinking(b), Delta::Signature(d)) => b.signature.push_str(&d.signature),
        (_, Delta::InputJson(d)) => {
            if let Some(buf) = partial_json {
                buf.push_str(&d.partial_json);
            }
        }
        _ => {}
    }
}

/// The input of a block that has one: a tool call, or an unknown block whose `input` is an object.
fn input_of(block: &mut ContentBlock) -> Option<&mut Value> {
    match block {
        ContentBlock::ToolUse(call) | ContentBlock::ServerToolUse(call) => Some(&mut call.input),
        ContentBlock::Other(v) => v.get_mut("input").filter(|input| input.is_object()),
        _ => None,
    }
}

/// A complete reply as the events the API would have streamed for it (the Python gateway's `render_sse`).
pub fn events_for(message: &Response) -> Vec<StreamEvent> {
    let mut head = message.clone();
    head.content.clear();
    head.stop_reason = None;
    head.stop_sequence = None;
    let stop_details = head.extra.remove("stop_details");
    let usage = serde_json::to_value(&message.usage).unwrap_or_default();
    let mut start_usage = Map::new();
    for key in ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"] {
        if let Some(v) = usage.get(key) {
            start_usage.insert(key.into(), v.clone());
        }
    }
    start_usage.insert("output_tokens".into(), json!(1));
    head.usage = serde_json::from_value(Value::Object(start_usage)).unwrap_or_default();

    let mut events = vec![StreamEvent::MessageStart(MessageStart { message: head, extra: Extra::new() })];
    for (index, block) in message.content.iter().enumerate() {
        block_events(index, block, &mut events);
    }
    let mut delta = Map::new();
    delta.insert("stop_reason".into(), serde_json::to_value(&message.stop_reason).unwrap_or_default());
    delta.insert("stop_sequence".into(), serde_json::to_value(&message.stop_sequence).unwrap_or_default());
    if let Some(details) = stop_details {
        delta.insert("stop_details".into(), details);
    }
    events.push(StreamEvent::MessageDelta(MessageDelta { delta, usage: usage.as_object().cloned(), extra: Extra::new() }));
    events.push(StreamEvent::MessageStop(Empty::default()));
    events
}

fn block_events(index: usize, block: &ContentBlock, out: &mut Vec<StreamEvent>) {
    let start = |content_block: ContentBlock| StreamEvent::ContentBlockStart(ContentBlockStart { index, content_block, extra: Extra::new() });
    let delta = |delta: Delta| StreamEvent::ContentBlockDelta(ContentBlockDelta { index, delta, extra: Extra::new() });
    match block {
        ContentBlock::Text(b) => {
            let mut head = b.clone();
            head.text.clear();
            let citations = head.extra.get_mut("citations").map(std::mem::take);
            if citations.is_some() {
                head.extra.insert("citations".into(), json!([]));
            }
            out.push(start(ContentBlock::Text(head)));
            for citation in citations.as_ref().and_then(Value::as_array).into_iter().flatten() {
                out.push(delta(Delta::Citations(CitationsDelta { citation: citation.clone() })));
            }
            if !b.text.is_empty() {
                out.push(delta(Delta::Text(TextDelta { text: b.text.clone() })));
            }
        }
        ContentBlock::Thinking(b) => {
            out.push(start(ContentBlock::Thinking(Default::default())));
            if !b.thinking.is_empty() {
                out.push(delta(Delta::Thinking(ThinkingDelta { thinking: b.thinking.clone() })));
            }
            if !b.signature.is_empty() {
                out.push(delta(Delta::Signature(SignatureDelta { signature: b.signature.clone() })));
            }
        }
        ContentBlock::ToolUse(b) | ContentBlock::ServerToolUse(b) => {
            let mut head = b.clone();
            head.input = json!({});
            let input = if b.input.is_null() { json!({}) } else { b.input.clone() };
            out.push(start(if matches!(block, ContentBlock::ToolUse(_)) { ContentBlock::ToolUse(head) } else { ContentBlock::ServerToolUse(head) }));
            out.push(delta(Delta::InputJson(InputJsonDelta { partial_json: input.to_string() })));
        }
        // Results, redacted thinking and anything newer arrive whole.
        other => out.push(start(other.clone())),
    }
    out.push(StreamEvent::ContentBlockStop(ContentBlockStop { index, extra: Extra::new() }));
}

fn truncate(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accumulate(events: &[StreamEvent]) -> Result<Response, Error> {
        let mut acc = Accumulator::new();
        for e in events {
            acc.push(e)?;
        }
        acc.finish()
    }

    // The recorded Claude Code WebSearch side call: message_start, the content blocks, and message_delta.
    fn recorded_search_reply() -> Response {
        let fixture: Value = serde_json::from_str(include_str!("../../../tests/fixtures/claude_code_search_call.json")).unwrap();
        let r = &fixture["response"];
        let mut message: Response = serde_json::from_value(r["message_start"].clone()).unwrap();
        message.content = serde_json::from_value(r["content"].clone()).unwrap();
        message.stop_reason = r["message_delta"]["delta"]["stop_reason"].as_str().map(StopReason::from);
        message
    }

    #[test]
    fn decodes_frames_split_anywhere() {
        let body = "event: ping\r\ndata: {\"type\":\"ping\"}\r\n\r\n: comment\n\nevent: message_stop\ndata: {\"type\":\n";
        let body = body.as_bytes();
        for split in 0..body.len() {
            let mut d = SseDecoder::new();
            let mut frames = d.push(&body[..split]);
            frames.extend(d.push(&body[split..]));
            frames.extend(d.push(b"data: \"message_stop\"}\n\n"));
            assert_eq!(frames.len(), 2, "split at {split}");
            assert_eq!(frames[0], SseFrame { event: Some("ping".into()), data: "{\"type\":\"ping\"}".into() });
            assert_eq!(frames[1].parse().unwrap().kind(), "message_stop");
        }
    }

    #[test]
    fn decodes_a_last_event_without_its_blank_line() {
        let events = decode_sse(b"data: {\"type\":\"ping\"}\n\ndata: {\"type\":\"message_stop\"}").unwrap();
        assert_eq!(events.iter().map(StreamEvent::kind).collect::<Vec<_>>(), ["ping", "message_stop"]);
    }

    #[test]
    fn rebuilds_a_tool_call_from_a_raw_stream() {
        let body = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"x\",\"content\":[],\"usage\":{\"input_tokens\":7,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"hm\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"web_search\",\"input\":{}}}\n\n",
            "event: ping\ndata: {\"type\":\"ping\"}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"query\\\": \\\"rust\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\" sse\\\"}\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":42}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        );
        let reply = accumulate(&decode_sse(body.as_bytes()).unwrap()).unwrap();
        assert_eq!(reply.stop_reason, Some(StopReason::ToolUse));
        assert_eq!(reply.usage.input_tokens, 7);
        assert_eq!(reply.usage.output_tokens, 42);
        let ContentBlock::Thinking(t) = &reply.content[0] else { panic!() };
        assert_eq!((t.thinking.as_str(), t.signature.as_str()), ("hm", "sig"));
        let call = reply.tool_uses().next().unwrap();
        assert_eq!(call.input, json!({"query": "rust sse"}));
    }

    #[test]
    fn a_tool_call_cut_off_by_max_tokens_gets_empty_input() {
        let body = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"x\",\"content\":[],\"usage\":{\"input_tokens\":1}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"web_search\",\"input\":{}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"query\\\":\\\"unfinished\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"max_tokens\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":9}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        );
        let reply = accumulate(&decode_sse(body.as_bytes()).unwrap()).unwrap();
        assert_eq!(reply.stop_reason, Some(StopReason::MaxTokens));
        assert_eq!(reply.tool_uses().next().unwrap().input, json!({}));
    }

    #[test]
    fn whole_input_in_block_start_is_kept() {
        let mut acc = Accumulator::new();
        for e in decode_sse(
            concat!(
                "data: {\"type\":\"message_start\",\"message\":{\"content\":[]}}\n\n",
                "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"t\",\"name\":\"n\",\"input\":{\"a\":1}}}\n\n",
                "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                "data: {\"type\":\"message_stop\"}\n\n",
            )
            .as_bytes(),
        )
        .unwrap()
        {
            acc.push(&e).unwrap();
        }
        assert_eq!(acc.finish().unwrap().tool_uses().next().unwrap().input, json!({"a": 1}));
    }

    #[test]
    fn a_stream_cut_short_is_an_error() {
        let events = decode_sse(
            b"data: {\"type\":\"message_start\",\"message\":{\"content\":[]}}\n\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        )
        .unwrap();
        assert!(matches!(accumulate(&events), Err(Error::Stream(m)) if m.contains("message_stop")));
        assert!(matches!(accumulate(&events[1..]), Err(Error::Stream(m)) if m.contains("before message_start")));
    }

    #[test]
    fn an_error_event_is_an_api_error() {
        let events = decode_sse(b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"content\":[]}}\n\nevent: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n").unwrap();
        match accumulate(&events) {
            Err(e @ Error::Api { status: 529, .. }) => assert!(e.is_retryable()),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_content_filter_error_mid_stream_is_typed() {
        let events = decode_sse(b"data: {\"type\":\"message_start\",\"message\":{\"content\":[]}}\n\ndata: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"Output blocked by content filtering policy\"}}\n\n").unwrap();
        assert!(matches!(accumulate(&events), Err(Error::ContentFiltered { .. })));
    }

    #[test]
    fn a_reply_filtered_mid_stream_keeps_the_usage_it_had() {
        let events = decode_sse(
            concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"x\",\"content\":[],\"usage\":{\"input_tokens\":120,\"output_tokens\":1}}}\n\n",
            "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"Output blocked by content filtering policy\"}}\n\n",
            )
            .as_bytes(),
        )
        .unwrap();
        match accumulate(&events) {
            Err(Error::ContentFiltered { usage: Some(usage), .. }) => assert_eq!(usage.input_tokens, 120),
            other => panic!("expected a filtered reply with usage, got {other:?}"),
        }
    }

    #[test]
    fn recorded_replies_survive_a_render_and_rebuild() {
        let native: Value = serde_json::from_str(include_str!("../../../tests/fixtures/anthropic_native_web_tools.json")).unwrap();
        let mut native_reply = Response::new(serde_json::from_value(native["content"].clone()).unwrap(), StopReason::EndTurn);
        native_reply.usage.input_tokens = 10;
        native_reply.usage.output_tokens = 20;
        native_reply.extra.insert("stop_details".into(), Value::Null);

        for reply in [recorded_search_reply(), native_reply] {
            let sse: String = events_for(&reply).iter().map(StreamEvent::to_sse).collect();
            let rebuilt = accumulate(&decode_sse(sse.as_bytes()).unwrap()).unwrap();
            assert_eq!(serde_json::to_value(&rebuilt).unwrap(), serde_json::to_value(&reply).unwrap());
        }
    }

    #[test]
    fn unknown_events_and_deltas_round_trip() {
        let raw = json!({"type": "content_block_delta", "index": 0, "delta": {"type": "compaction_delta", "content": "x"}});
        let e: StreamEvent = serde_json::from_value(raw.clone()).unwrap();
        let StreamEvent::ContentBlockDelta(d) = &e else { panic!() };
        assert!(matches!(d.delta, Delta::Other(_)));
        assert_eq!(serde_json::to_value(&e).unwrap(), raw);
        let raw = json!({"type": "future_event", "x": 1});
        let e: StreamEvent = serde_json::from_value(raw.clone()).unwrap();
        assert!(matches!(e, StreamEvent::Other(_)));
        assert!(e.to_sse().starts_with("event: future_event\ndata: "));
    }

    #[test]
    fn a_stop_reason_without_message_stop_is_still_cut_short() {
        let mut events = events_for(&Response::text_reply("half"));
        assert_eq!(events.pop().map(|e| e.kind().to_owned()).as_deref(), Some("message_stop"));
        assert!(matches!(accumulate(&events), Err(Error::Stream(m)) if m.contains("message_stop")));
    }

    #[test]
    fn null_usage_in_message_delta_keeps_the_earlier_counts() {
        let events = decode_sse(
            concat!(
                "data: {\"type\":\"message_start\",\"message\":{\"content\":[],\"usage\":{\"input_tokens\":7,\"cache_read_input_tokens\":3,\"output_tokens\":1}}}\n\n",
                "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":null,\"cache_read_input_tokens\":null,\"output_tokens\":9}}\n\n",
                "data: {\"type\":\"message_stop\"}\n\n",
            )
            .as_bytes(),
        )
        .unwrap();
        let usage = accumulate(&events).unwrap().usage;
        assert_eq!((usage.input_tokens, usage.cache_read_input_tokens, usage.output_tokens), (7, Some(3), 9));
    }

    #[test]
    fn unknown_tool_like_blocks_get_their_streamed_input() {
        let events = decode_sse(
            concat!(
                "data: {\"type\":\"message_start\",\"message\":{\"content\":[]}}\n\n",
                "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"mcp_tool_use\",\"id\":\"mcptoolu_1\",\"name\":\"lookup\",\"server_name\":\"s\",\"input\":{}}}\n\n",
                "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"q\\\":\"}}\n\n",
                "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\"x\\\"}\"}}\n\n",
                "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
                "data: {\"type\":\"message_stop\"}\n\n",
            )
            .as_bytes(),
        )
        .unwrap();
        let reply = accumulate(&events).unwrap();
        let ContentBlock::Other(block) = &reply.content[0] else { panic!("{:?}", reply.content) };
        assert_eq!(block["input"], json!({"q": "x"}));
        assert_eq!(block["server_name"], "s");
    }
}
