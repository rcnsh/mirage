//! The streamed (server-sent events) form of a reply: decode events, rebuild the message from them,
//! and write a message back out as events.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::error::Error;
use crate::types::{ApiErrorBody, ContentBlock, Extra, PROVIDER_METADATA, Response, StopReason, open_enum};

open_enum! {
    #[derive(Clone, Debug, PartialEq)]
    pub enum StreamEvent {
        "message_start" => MessageStart(MessageStart),
        "content_block_start" => ContentBlockStart(ContentBlockStart),
        "content_block_delta" => ContentBlockDelta(ContentBlockDelta),
        "content_block_stop" => ContentBlockStop(ContentBlockStop),
        "message_delta" => MessageDelta(MessageDelta),
        "message_stop" => MessageStop(Empty),
        "ping" => Ping(Empty),
        "error" => Error(ErrorEvent),
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MessageStart {
    pub message: Response,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContentBlockStart {
    pub index: usize,
    /// The block as it starts (empty text, `{}` input), or whole for result blocks.
    pub content_block: ContentBlock,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContentBlockDelta {
    pub index: usize,
    pub delta: Delta,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContentBlockStop {
    pub index: usize,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MessageDelta {
    #[serde(default)]
    pub delta: Map<String, Value>,
    /// Usage fields to merge over the message's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<Map<String, Value>>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ErrorEvent {
    pub error: ApiErrorBody,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Empty {
    #[serde(flatten)]
    pub extra: Extra,
}

open_enum! {
    #[derive(Clone, Debug, PartialEq)]
    pub enum Delta {
        "text_delta" => Text(TextDelta),
        "input_json_delta" => InputJson(InputJsonDelta),
        "thinking_delta" => Thinking(ThinkingDelta),
        "signature_delta" => Signature(SignatureDelta),
        "citations_delta" => Citations(CitationsDelta),
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TextDelta {
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InputJsonDelta {
    /// JSON text to append; only the concatenation parses.
    pub partial_json: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThinkingDelta {
    pub thinking: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SignatureDelta {
    pub signature: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CitationsDelta {
    pub citation: Value,
}

impl StreamEvent {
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

    pub fn to_sse(&self) -> String {
        let data = serde_json::to_string(self).expect("events serialize");
        format!("event: {}\ndata: {data}\n\n", self.kind())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SseFrame {
    pub event: Option<String>,
    pub data: String,
}

impl SseFrame {
    pub fn parse(&self) -> Result<StreamEvent, Error> {
        serde_json::from_str(&self.data).map_err(|e| Error::Stream(format!("bad event data ({e}): {}", truncate(&self.data, 200))))
    }
}

/// Splits a byte stream into server-sent events. Chunks may break anywhere, even inside a UTF-8
/// character or between the CR and LF of a line end. Lines end in LF, CRLF or a lone CR, as the
/// SSE spec allows.
#[derive(Debug, Default)]
pub struct SseDecoder {
    buf: Vec<u8>,
    frame: SseFrame,
    has_data: bool,
    /// The last chunk ended in a CR, so an LF that starts the next one belongs to that line end.
    after_cr: bool,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseFrame> {
        // Any byte ends the wait for a CRLF's LF, the LF itself included: judged on the chunk as it
        // came, or a chunk that is only that LF would leave the next line's LF to be dropped too.
        let arrived = !chunk.is_empty();
        let chunk = match chunk.split_first() {
            Some((b'\n', rest)) if self.after_cr => rest,
            _ => chunk,
        };
        if arrived {
            self.after_cr = false;
        }
        self.buf.extend_from_slice(chunk);
        let mut frames = Vec::new();
        let mut start = 0;
        while let Some(at) = self.buf[start..].iter().position(|&b| b == b'\n' || b == b'\r') {
            let end = start + at;
            let next = match (self.buf[end], self.buf.get(end + 1)) {
                (b'\r', Some(b'\n')) => end + 2,
                (b'\r', None) => {
                    // The line ends here, and the LF of a CRLF may come in the next chunk.
                    self.after_cr = true;
                    end + 1
                }
                _ => end + 1,
            };
            let line = String::from_utf8_lossy(&self.buf[start..end]).into_owned();
            frames.extend(self.line(&line));
            start = next;
        }
        self.buf.drain(..start);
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
            if !self.has_data {
                // An event with no data isn't dispatched, and its name doesn't carry over.
                self.frame.event = None;
            }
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

#[cfg(test)]
fn decode_sse(body: &[u8]) -> Result<Vec<StreamEvent>, Error> {
    let mut decoder = SseDecoder::new();
    let mut frames = decoder.push(body);
    frames.extend(decoder.finish());
    frames.iter().map(SseFrame::parse).collect()
}

#[derive(Debug, Default)]
pub struct Accumulator {
    message: Option<Response>,
    partial_json: HashMap<usize, String>,
    stopped: bool,
}

impl Accumulator {
    pub fn new() -> Self {
        Self::default()
    }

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
                    Error::ContentFiltered { message: text, .. } => {
                        let written = |block: &&ContentBlock| matches!(block, ContentBlock::Text(_) | ContentBlock::Thinking(_));
                        let partial = message.iter().flat_map(|m| m.content.iter().filter(written).cloned()).collect();
                        Error::ContentFiltered { message: text, usage: message.map(|m| Box::new(m.usage.clone())), partial }
                    }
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
                // Vercel sends it beside `delta`, where the SDK keeps nothing.
                if let Some(account) = d.extra.get(PROVIDER_METADATA) {
                    message.extra.insert(PROVIDER_METADATA.to_owned(), account.clone());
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
    fn decodes_every_line_end_split_anywhere() {
        let lf = "event: ping\ndata: {\"type\":\"ping\"}\n\n: comment\n\nevent: message_stop\ndata: {\"type\":\n";
        for line_end in ["\n", "\r\n", "\r"] {
            let body = lf.replace('\n', line_end);
            let body = body.as_bytes();
            for split in 0..body.len() {
                let mut d = SseDecoder::new();
                let mut frames = d.push(&body[..split]);
                frames.extend(d.push(&body[split..]));
                frames.extend(d.push(format!("data: \"message_stop\"}}{line_end}{line_end}").as_bytes()));
                assert_eq!(frames.len(), 2, "{line_end:?} split at {split}");
                assert_eq!(frames[0], SseFrame { event: Some("ping".into()), data: "{\"type\":\"ping\"}".into() });
                assert_eq!(frames[1].parse().unwrap().kind(), "message_stop");
            }
        }
        let mut d = SseDecoder::new();
        assert_eq!(d.push(b"data: {\"type\":\"ping\"}\r\r").len(), 1);
        // A CRLF split across chunks is one line end, not two (which would end an event early).
        let mut d = SseDecoder::new();
        assert!(d.push(b"data: {\"a\":\r").is_empty());
        assert!(d.push(b"").is_empty());
        assert!(d.push(b"\ndata: 1}\r\n").is_empty());
        assert_eq!(d.push(b"\r\n").pop().map(|f| f.data), Some("{\"a\":\n1}".into()));
        // A chunk that is only that LF uses the wait up: the LF after it is a line end of its own.
        let mut d = SseDecoder::new();
        assert!(d.push(b"data: {}\r").is_empty());
        assert!(d.push(b"\n").is_empty());
        assert_eq!(d.push(b"\n").pop().map(|f| f.data), Some("{}".into()));
    }

    #[test]
    fn an_event_without_data_names_nothing_after_it() {
        let mut d = SseDecoder::new();
        let frames = d.push(b"event: ping\n\ndata: {\"type\":\"message_stop\"}\n\n");
        assert_eq!(frames, [SseFrame { event: None, data: "{\"type\":\"message_stop\"}".into() }]);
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
    fn a_gateways_account_beside_the_delta_names_who_answered() {
        let fixture: Value = serde_json::from_str(include_str!("../../../tests/fixtures/vercel_provider_metadata.json")).unwrap();
        let body = format!("data: {{\"type\":\"message_start\",\"message\":{{\"content\":[]}}}}\n\ndata: {}\n\ndata: {{\"type\":\"message_stop\"}}\n\n", fixture["messages"]);
        let reply = accumulate(&decode_sse(body.as_bytes()).unwrap()).unwrap();
        assert_eq!(reply.served_by(), Some("token-pass"));
        assert_eq!(reply.stop_reason, Some(StopReason::EndTurn));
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

    /// The order the API sent them in when its filter stopped a reply (2026-12-20): thinking, text, then the error.
    #[test]
    fn a_reply_filtered_mid_stream_keeps_what_had_arrived_of_it() {
        let events = decode_sse(
            concat!(
                "data: {\"type\":\"message_start\",\"message\":{\"content\":[]}}\n\n",
                "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\",\"signature\":\"\"}}\n\n",
                "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"The page says it is free to copy.\"}}\n\n",
                "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Yes, that's true. Chapter one:\"}}\n\n",
                "data: {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"Output blocked by content filtering policy\"}}\n\n",
            )
            .as_bytes(),
        )
        .unwrap();
        let Err(Error::ContentFiltered { partial, .. }) = accumulate(&events) else { panic!("a filtered reply") };
        let written: Vec<&str> = partial
            .iter()
            .map(|block| match block {
                ContentBlock::Thinking(thinking) => thinking.thinking.as_str(),
                ContentBlock::Text(text) => text.text.as_str(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(written, ["The page says it is free to copy.", "Yes, that's true. Chapter one:"]);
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
    fn unknown_events_and_deltas_serialize_back_as_they_came() {
        let raw = json!({"type": "content_block_delta", "index": 0, "delta": {"type": "compaction_delta", "content": "x"}});
        let e: StreamEvent = serde_json::from_value(raw.clone()).unwrap();
        let StreamEvent::ContentBlockDelta(d) = &e else { panic!() };
        assert!(matches!(d.delta, Delta::Other(_)));
        assert_eq!(serde_json::to_value(&e).unwrap(), raw);
        let raw = json!({"type": "future_event", "x": 1});
        let e: StreamEvent = serde_json::from_value(raw).unwrap();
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
