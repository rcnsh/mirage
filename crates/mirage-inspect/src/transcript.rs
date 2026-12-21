//! A sample's transcript as Inspect writes it: `events` (spans, `sample_init`, `model`, `tool` and `score`
//! events), the messages every model call's input points into (`events_data`), and the long text they share
//! (`attachments`). Inspect View's Transcript tab reads these three.

use chrono::{DateTime, SecondsFormat, Utc};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::{ChatMessage, EvalSample, Input, MessageContent, ModelOutput, ModelUsage, SampleId, Score, Target, short_uuid};

/// Text in an event longer than this is kept once in `attachments` (Inspect's `events_attachment_fn`).
const INLINE: usize = 100;

/// What a reader takes for a reference to an attachment, so text that starts with one is kept as an
/// attachment of its own and reads back as written.
const REFERENCES: [&str; 2] = ["attachment://", "tc://"];

/// When an event happened: the wall clock, and the sample's working seconds so far.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct At {
    pub time: DateTime<Utc>,
    pub working: f64,
}

impl At {
    fn stamp(&self) -> String {
        stamp(self.time)
    }
}

fn stamp(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Micros, false)
}

/// A sample as it starts: what it was given, and the messages before its first call.
pub struct Start<'a> {
    pub id: &'a SampleId,
    pub input: &'a Input,
    pub target: &'a Target,
    pub metadata: &'a Map<String, Value>,
    pub messages: &'a [ChatMessage],
    pub model: &'a str,
}

/// One call to the model: what it was sent is `input`, every message so far.
pub struct ModelCall<'a> {
    pub model: &'a str,
    pub input: &'a [ChatMessage],
    /// Inspect's `ToolInfo`s.
    pub tools: &'a [Value],
    /// Inspect's `GenerateConfig`.
    pub config: &'a Map<String, Value>,
    pub output: &'a ModelOutput,
    pub completed: DateTime<Utc>,
    /// Seconds the call took.
    pub time: f64,
}

/// One tool call the sample ran.
pub struct ToolRun<'a> {
    pub id: &'a str,
    pub function: &'a str,
    pub arguments: &'a Map<String, Value>,
    pub result: &'a MessageContent,
    /// Inspect's `ToolCallError`.
    pub error: Option<Value>,
    pub completed: DateTime<Utc>,
    pub time: f64,
    /// The tool message that holds the result, and the assistant message that made the call.
    pub message_id: Option<&'a str>,
    pub call_message_id: Option<&'a str>,
}

/// What [`Transcript::finish`] gives a sample.
#[derive(Debug, Default, PartialEq)]
pub struct Events {
    pub events: Vec<Value>,
    pub events_data: Value,
    pub attachments: IndexMap<String, String>,
}

impl Events {
    pub fn into_sample(self, sample: &mut EvalSample) {
        sample.events = self.events;
        sample.events_data = Some(self.events_data);
        sample.attachments.extend(self.attachments);
    }
}

#[derive(Debug, Default)]
pub struct Transcript {
    events: Vec<Value>,
    /// The messages model calls were sent, each once, in order: a call's input is a prefix of it.
    pool: Vec<Value>,
    attachments: IndexMap<String, String>,
    /// Open spans, outermost first.
    spans: Vec<String>,
}

impl Transcript {
    pub fn new() -> Self {
        Self::default()
    }

    fn push(&mut self, at: At, span: Option<&str>, mut event: Value) {
        let fields = event.as_object_mut().expect("an event is an object");
        let mut head = Map::from_iter([("uuid".to_owned(), short_uuid().into())]);
        if let Some(span) = span.or(self.spans.last().map(String::as_str)) {
            head.insert("span_id".into(), span.into());
        }
        head.insert("timestamp".into(), at.stamp().into());
        head.insert("working_start".into(), at.working.into());
        head.append(fields);
        self.events.push(Value::Object(head));
    }

    /// Opens a span inside the one open now: Inspect's `init`, `solvers`, `solver`, `scorers` and `scorer`.
    pub fn begin(&mut self, at: At, kind: &str, name: &str) {
        let id = short_uuid();
        let mut event = json!({"event": "span_begin", "id": id});
        if let Some(parent) = self.spans.last() {
            event["parent_id"] = parent.as_str().into();
        }
        event["type"] = kind.into();
        event["name"] = name.into();
        self.push(at, Some(&id), event);
        self.spans.push(id);
    }

    pub fn end(&mut self, at: At) {
        if let Some(id) = self.spans.pop() {
            self.push(at, Some(&id), json!({"event": "span_end", "id": id}));
        }
    }

    /// The `init` span: the sample as it was given, and the messages it started with.
    pub fn init(&mut self, at: At, start: &Start) {
        let Start { id, target, metadata, model, .. } = start;
        self.begin(at, "init", "init");
        let messages: Vec<Value> = start.messages.iter().map(|m| self.condensed(m)).collect();
        let input = match to_value(start.input) {
            Value::Array(given) => given.into_iter().map(|m| self.message(m)).collect(),
            text => self.text(text),
        };
        let sample = json!({"input": input, "target": target, "id": id, "metadata": metadata});
        let state = json!({
            "messages": messages,
            "tools": [],
            "tool_choice": null,
            "store": {},
            "output": {"model": model, "choices": [], "completion": ""},
            "completed": false,
            "metadata": metadata,
        });
        self.push(at, None, json!({"event": "sample_init", "sample": sample, "state": state}));
        self.end(at);
    }

    pub fn model(&mut self, at: At, call: &ModelCall) {
        for message in call.input.iter().skip(self.pool.len()) {
            let pooled = self.condensed(message);
            self.pool.push(pooled);
        }
        let tools: Vec<Value> = call.tools.iter().map(|tool| self.described(tool.clone())).collect();
        let mut output = to_value(call.output);
        for choice in output.get_mut("choices").and_then(Value::as_array_mut).into_iter().flatten() {
            if let Some(message) = choice.get_mut("message") {
                *message = self.message(message.take());
            }
        }
        let event = json!({
            "event": "model",
            "model": call.model,
            "input": [],
            "input_refs": [[0, call.input.len()]],
            "tools": tools,
            "tool_choice": if tools.is_empty() { "none" } else { "auto" },
            "config": call.config,
            "output": output,
            "completed": stamp(call.completed),
            "working_time": call.time,
        });
        self.push(at, None, event);
    }

    /// A tool call, in a span of its own as Inspect runs one; the event itself belongs to the span around it.
    pub fn tool(&mut self, at: At, run: &ToolRun) {
        let around = self.spans.last().cloned();
        self.begin(at, "tool", run.function);
        let mut event = json!({
            "event": "tool",
            "type": "function",
            "id": run.id,
            "function": run.function,
            "arguments": self.text(Value::Object(run.arguments.clone())),
            "result": self.result(run.result),
            "events": [],
            "completed": stamp(run.completed),
            "working_time": run.time,
        });
        for (key, value) in [("error", run.error.clone()), ("message_id", run.message_id.map(Value::from)), ("call_message_id", run.call_message_id.map(Value::from))] {
            if let Some(value) = value {
                event[key] = value;
            }
        }
        self.push(at, around.as_deref(), event);
        self.end(At { time: run.completed, working: at.working + run.time });
    }

    /// A scorer's span and its score.
    pub fn score(&mut self, at: At, scorer: &str, score: &Score, target: &Target, usage: &IndexMap<String, ModelUsage>) {
        self.begin(at, "scorer", scorer);
        self.push(at, None, json!({"event": "score", "score": score, "target": target, "intermediate": false, "scorer": scorer, "model_usage": usage}));
        self.end(at);
    }

    pub fn finish(self) -> Events {
        Events { events: self.events, events_data: json!({"messages": self.pool, "calls": []}), attachments: self.attachments }
    }

    /// A tool's result as its event holds it (Inspect's `walk_tool_result`): its text as it is, since the tool
    /// message holds the same text, and a file as an attachment.
    fn result(&mut self, result: &MessageContent) -> Value {
        match to_value(result) {
            Value::Array(parts) => parts.into_iter().map(|part| if part["type"] == "document" { self.part(part) } else { part }).collect(),
            text => text,
        }
    }

    fn condensed(&mut self, message: &ChatMessage) -> Value {
        self.message(to_value(message))
    }

    /// A message as an event holds it (Inspect's `walk_chat_message`): its text, reasoning and tool-call
    /// arguments, each as an attachment when long.
    fn message(&mut self, mut message: Value) -> Value {
        match message.get_mut("content").map(Value::take) {
            Some(Value::Array(parts)) => {
                let parts: Vec<Value> = parts.into_iter().map(|part| self.part(part)).collect();
                message["content"] = parts.into();
                for call in message.get_mut("tool_calls").and_then(Value::as_array_mut).into_iter().flatten() {
                    if let Some(arguments) = call.get_mut("arguments") {
                        *arguments = self.text(arguments.take());
                    }
                }
            }
            Some(text) => message["content"] = self.text(text),
            None => {}
        }
        message
    }

    fn part(&mut self, mut part: Value) -> Value {
        if part["type"] == "document" {
            if let Some(Value::String(file)) = part.get_mut("document") {
                pool_file(file, &mut self.attachments);
            }
            return part;
        }
        let fields: &[&str] = match part.get("type").and_then(Value::as_str) {
            Some("text") => &["text"],
            Some("reasoning") => &["reasoning"],
            Some("tool_use") => &["arguments", "result", "error"],
            Some("data") => &["data"],
            _ => &[],
        };
        for field in fields {
            if let Some(value) = part.get_mut(*field) {
                *value = self.text(value.take());
            }
        }
        part
    }

    fn described(&mut self, mut tool: Value) -> Value {
        if let Some(description) = tool.get_mut("description") {
            *description = self.text(description.take());
        }
        tool
    }

    /// Every string in `value`, as an attachment when long (Inspect's `walk_json_value`).
    fn text(&mut self, value: Value) -> Value {
        match value {
            Value::String(text) if text.chars().count() > INLINE || REFERENCES.iter().any(|prefix| text.starts_with(prefix)) => {
                let key = attachment_key(&text);
                self.attachments.insert(key.clone(), text);
                format!("attachment://{key}").into()
            }
            Value::Array(items) => items.into_iter().map(|item| self.text(item)).collect(),
            Value::Object(fields) => Value::Object(fields.into_iter().map(|(key, value)| (key, self.text(value))).collect()),
            other => other,
        }
    }
}

/// A file held as a data URL, kept once in `attachments` and referred to from where it stood (Inspect's
/// `messages_attachment_fn`); any other form is left as it is.
pub(crate) fn pool_file(file: &mut String, attachments: &mut IndexMap<String, String>) {
    if file.starts_with("data:") {
        let key = attachment_key(file);
        attachments.insert(key.clone(), std::mem::replace(file, format!("attachment://{key}")));
    }
}

fn to_value(value: &impl serde::Serialize) -> Value {
    serde_json::to_value(value).expect("log types serialize")
}

/// The name Inspect keeps a text under in `attachments`: its `mm3_hash`, MurmurHash3's 128-bit x64 form as
/// 32 hex digits, so a log Inspect writes again keeps the keys.
pub fn attachment_key(text: &str) -> String {
    let (h1, h2) = murmur3_x64_128(text.as_bytes());
    format!("{h1:016x}{h2:016x}")
}

fn murmur3_x64_128(data: &[u8]) -> (u64, u64) {
    const C1: u64 = 0x87c3_7b91_1142_53d5;
    const C2: u64 = 0x4cf5_ad43_2745_937f;
    let mix1 = |k: u64| k.wrapping_mul(C1).rotate_left(31).wrapping_mul(C2);
    let mix2 = |k: u64| k.wrapping_mul(C2).rotate_left(33).wrapping_mul(C1);
    let word = |bytes: &[u8]| bytes.iter().enumerate().fold(0u64, |word, (i, byte)| word | u64::from(*byte) << (8 * i));
    let (mut h1, mut h2) = (0u64, 0u64);
    let (blocks, tail) = data.as_chunks::<16>();
    for block in blocks {
        h1 ^= mix1(word(&block[..8]));
        h1 = h1.rotate_left(27).wrapping_add(h2).wrapping_mul(5).wrapping_add(0x52dc_e729);
        h2 ^= mix2(word(&block[8..]));
        h2 = h2.rotate_left(31).wrapping_add(h1).wrapping_mul(5).wrapping_add(0x3849_5ab5);
    }
    if tail.len() > 8 {
        h2 ^= mix2(word(&tail[8..]));
    }
    if !tail.is_empty() {
        h1 ^= mix1(word(&tail[..tail.len().min(8)]));
    }
    let length = data.len() as u64;
    h1 ^= length;
    h2 ^= length;
    h1 = h1.wrapping_add(h2);
    h2 = h2.wrapping_add(h1);
    h1 = fmix(h1);
    h2 = fmix(h2);
    h1 = h1.wrapping_add(h2);
    h2 = h2.wrapping_add(h1);
    (h1, h2)
}

fn fmix(mut k: u64) -> u64 {
    k ^= k >> 33;
    k = k.wrapping_mul(0xff51_afd7_ed55_8ccd);
    k ^= k >> 33;
    k = k.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    k ^ (k >> 33)
}
