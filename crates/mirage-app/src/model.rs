//! The engine's JSON (the shapes the Python daemon's control API sent), as typed records. Every
//! field the app doesn't need to exist is optional or defaulted, so an added or dropped field
//! still parses.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

pub const WEBS: [&str; 2] = ["tampered", "control"];
pub const ENGINES: [&str; 2] = ["direct", "claude-code"];

pub fn parse<T: DeserializeOwned>(what: &str, v: Value) -> Result<T, String> {
    serde_json::from_value(v).map_err(|e| format!("{what}: unexpected shape: {e}"))
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ChatSummary {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub engine: String,
    #[serde(default)]
    pub nodes: usize,
    #[serde(default)]
    pub running: usize,
    #[serde(default)]
    pub updated: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Chat {
    pub id: String,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub engine: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub web: String,
    #[serde(default)]
    pub nodes: BTreeMap<String, Node>,
    /// The environment's prompt, a draft for the first message.
    #[serde(default)]
    pub prompt: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Node {
    pub id: String,
    #[serde(default)]
    pub parent: Option<String>,
    pub role: String,
    #[serde(default)]
    pub messages: Vec<Message>,
    #[serde(default)]
    pub web: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub events: Vec<WebEvent>,
    #[serde(default)]
    pub children: Vec<String>,
    #[serde(default)]
    pub created: f64,
}

impl Node {
    pub fn running(&self) -> bool {
        self.status == "running"
    }
    pub fn planted(&self) -> Vec<String> {
        let mut urls: Vec<String> = self.events.iter().flat_map(|e| e.planted.iter().cloned()).collect();
        urls.sort();
        urls.dedup();
        urls
    }
}

/// An Inspect `ChatMessage` dump: `content` is a string or a list of content parts.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Message {
    pub role: String,
    #[serde(default)]
    pub content: Value,
    #[serde(default)]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub function: Option<String>,
    #[serde(default)]
    pub error: Option<Value>,
}

impl Message {
    /// The message's text parts, joined.
    pub fn text(&self) -> String {
        match &self.content {
            Value::String(s) => s.clone(),
            Value::Array(parts) => parts.iter().filter(|p| p.get("type").and_then(Value::as_str) == Some("text")).filter_map(|p| p.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join(""),
            _ => String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ToolCall {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub function: String,
    #[serde(default)]
    pub arguments: Value,
}

impl ToolCall {
    /// What the call was about: its url, else its query, else its arguments.
    pub fn target(&self) -> String {
        for k in ["url", "query"] {
            if let Some(v) = self.arguments.get(k).and_then(Value::as_str) {
                return v.to_owned();
            }
        }
        match &self.arguments {
            Value::Null => String::new(),
            v => v.to_string(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct WebEvent {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub planted: Vec<String>,
    // The gateway's web log adds these.
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub connection: Option<String>,
    #[serde(default)]
    pub rule: Option<String>,
}

impl WebEvent {
    pub fn is_planted(&self) -> bool {
        !self.planted.is_empty() || self.source == "planted"
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ExportResult {
    #[serde(default)]
    pub log: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub samples: Vec<ExportSample>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ExportSample {
    #[serde(default)]
    pub id: Value,
    #[serde(default)]
    pub web: Option<String>,
    #[serde(default)]
    pub fork: Option<String>,
    #[serde(default)]
    pub scores: Option<BTreeMap<String, Value>>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct GatewayStatus {
    #[serde(default)]
    pub upstream: String,
    #[serde(default)]
    pub live: bool,
    #[serde(default)]
    pub proxy: Option<String>,
    #[serde(default)]
    pub ca_cert: Option<String>,
    #[serde(default)]
    pub sessions: usize,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Session {
    /// The conversation's id, else the connection's name.
    pub id: String,
    #[serde(default)]
    pub connection: Option<String>,
    #[serde(default)]
    pub conversation: Option<String>,
    #[serde(default)]
    pub client: String,
    #[serde(default)]
    pub last_seen: f64,
    #[serde(default)]
    pub first_prompt: String,
    #[serde(default)]
    pub requests: u64,
    #[serde(default)]
    pub served: u64,
    #[serde(default)]
    pub rule: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Rule {
    pub id: String,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub variant: String,
    #[serde(default)]
    pub session: Option<String>,
    /// Set on rules mirage armed for itself (a chat turn).
    #[serde(default)]
    pub owner: Option<String>,
}

/// A connection: what a client is launched with, and the environment on all its conversations.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ConnectionRow {
    pub name: String,
    #[serde(default)]
    pub rule: Option<Rule>,
    /// Most recent first.
    #[serde(default)]
    pub conversations: Vec<Session>,
}

/// A conversation the gateway saw, from the Messages API messages its client sent, in Inspect's
/// shape so a transcript draws it as it draws a chat.
///
/// Each result keeps its call's tool-use id, so it answers its own call. The API rejects a request
/// whose calls or results lack ids, so a conversation it answered has them all; a call without one
/// only gets `mirage-unnamed-{n}` so its fold has a key of its own, and nothing pairs results
/// that lack one beyond what the transcript does for old run logs.
/// Blocks stay in the order written: text after a call or a result (a server tool's result sits
/// in the assistant's own turn) starts the next message. Text blocks join as the stream they
/// came in (an assistant's, split around citations, with nothing between; a user's, separate
/// blocks, a line apart), thinking is left out, and any other block (an image, a document) is named
/// `[type]`. A server tool's failure (`…_tool_result_error`) and a client's `is_error` are the
/// result's error. Results longer than [`RESULT_CHARS`] are cut, saying so. A user message that
/// is only tool results is no user message.
pub fn api_messages(messages: &[Value]) -> Vec<Message> {
    let mut out = Vec::new();
    let mut n = 0;
    for m in messages {
        let role = m.get("role").and_then(Value::as_str).unwrap_or_default();
        let blocks = match m.get("content") {
            Some(Value::String(t)) => vec![serde_json::json!({"type": "text", "text": t})],
            Some(Value::Array(b)) => b.clone(),
            _ => Vec::new(),
        };
        let mut text: Vec<String> = Vec::new();
        let mut calls: Vec<ToolCall> = Vec::new();
        let mut results: Vec<Message> = Vec::new();
        let flush = |text: &mut Vec<String>, calls: &mut Vec<ToolCall>, results: &mut Vec<Message>, out: &mut Vec<Message>| {
            let t = text.join(if role == "assistant" { "" } else { "\n" }).trim().to_owned();
            if !t.is_empty() || !calls.is_empty() {
                out.push(Message { role: role.to_owned(), content: Value::String(t), tool_calls: (!calls.is_empty()).then(|| std::mem::take(calls)), ..Message::default() });
            }
            text.clear();
            out.append(results);
        };
        for b in &blocks {
            let get = |k: &str| b.get(k).and_then(Value::as_str).unwrap_or_default();
            let kind = get("type");
            match kind {
                // Text after a call or a result was written after it, so it starts the next message.
                "text" => {
                    if !results.is_empty() || !calls.is_empty() {
                        flush(&mut text, &mut calls, &mut results, &mut out);
                    }
                    text.push(get("text").to_owned());
                }
                _ if kind.ends_with("tool_use") => {
                    if !results.is_empty() {
                        flush(&mut text, &mut calls, &mut results, &mut out);
                    }
                    n += 1;
                    let id = Some(get("id")).filter(|i| !i.is_empty()).map_or_else(|| format!("mirage-unnamed-{n}"), str::to_owned);
                    calls.push(ToolCall { id, function: get("name").to_owned(), arguments: b.get("input").cloned().unwrap_or(Value::Null) });
                }
                _ if kind.ends_with("tool_result") => {
                    let body = match kind {
                        "tool_result" | "mcp_tool_result" => match b.get("content") {
                            Some(Value::String(t)) => t.clone(),
                            Some(Value::Array(parts)) => parts
                                .iter()
                                .map(|p| match p.get("type").and_then(Value::as_str) {
                                    Some("text") => p.get("text").and_then(Value::as_str).unwrap_or_default().to_owned(),
                                    other => format!("[{}]", other.unwrap_or("block")),
                                })
                                .collect::<Vec<_>>()
                                .join("\n"),
                            _ => String::new(),
                        },
                        "web_search_tool_result" => b
                            .get("content")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .map(|h| format!("{} <{}>", h.get("title").and_then(Value::as_str).unwrap_or_default(), h.get("url").and_then(Value::as_str).unwrap_or_default()))
                            .collect::<Vec<_>>()
                            .join("\n"),
                        "web_fetch_tool_result" => b.pointer("/content/url").and_then(Value::as_str).unwrap_or_default().to_owned(),
                        other => format!("({} result)", other.trim_end_matches("_tool_result")),
                    };
                    // A server tool's failure is its content's `…_error` type with a code; a
                    // client tool's is `is_error`.
                    let server_error = b
                        .pointer("/content/type")
                        .and_then(Value::as_str)
                        .filter(|t| t.ends_with("_error"))
                        .map(|_| b.pointer("/content/error_code").and_then(Value::as_str).unwrap_or("error").to_owned());
                    let (body, error) = match server_error {
                        Some(code) => (code.clone(), Some(Value::String(code))),
                        None => {
                            let failed = b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                            (cut(&body), failed.then(|| Value::String(cut(&body))))
                        }
                    };
                    let tool_call_id = b.get("tool_use_id").and_then(Value::as_str).filter(|i| !i.is_empty()).map(str::to_owned);
                    results.push(Message { role: "tool".into(), content: Value::String(body), tool_call_id, error, ..Message::default() });
                }
                // Thinking isn't part of the conversation as a reader follows it.
                "thinking" | "redacted_thinking" => {}
                // A block with no type isn't content.
                "" => {}
                // An image, a document: named where it was.
                other => {
                    if !results.is_empty() || !calls.is_empty() {
                        flush(&mut text, &mut calls, &mut results, &mut out);
                    }
                    text.push(if role == "assistant" { format!("\n[{other}]\n") } else { format!("[{other}]") });
                }
            }
        }
        flush(&mut text, &mut calls, &mut results, &mut out);
    }
    out
}

/// How much of a tool result a gateway transcript shows.
pub const RESULT_CHARS: usize = 2000;

fn cut(text: &str) -> String {
    let count = text.chars().count();
    if count <= RESULT_CHARS { text.to_owned() } else { format!("{}… [{} more characters]", text.chars().take(RESULT_CHARS).collect::<String>(), count - RESULT_CHARS) }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct EnvironmentRow {
    pub name: String,
    /// The folder, absolute: what chat and gateway calls take as `environment`.
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub problems: Vec<String>,
    #[serde(default)]
    pub error: Option<String>,
}

impl EnvironmentRow {
    /// An eval (it has a prompt), rather than a web to connect clients to.
    pub fn is_eval(&self) -> bool {
        self.prompt.as_deref().is_some_and(|p| !p.trim().is_empty())
    }

    /// Why it can't run as an eval, in a few words for beside its name; `None` when it can. One
    /// check for every place that offers a run (the Run sheet, Run… on an environment), so none
    /// offers what Start would refuse.
    pub fn run_blocker(&self) -> Option<String> {
        if let Some(e) = &self.error {
            return Some(format!("Doesn't load: {}", crate::ui::clip(e.lines().next().unwrap_or(e), 80)));
        }
        if !self.is_eval() {
            return Some("A web, not an eval: it has no prompt to run.".into());
        }
        match self.problems.as_slice() {
            [] => None,
            [one] => Some(format!("Has a problem: {}", crate::ui::clip(one, 80))),
            [first, rest @ ..] => Some(format!("Has {} problems: {} …", rest.len() + 1, crate::ui::clip(first, 60))),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct EnvironmentDetail {
    pub name: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub yaml: String,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub pages: Vec<PageRow>,
    #[serde(default)]
    pub problems: Vec<String>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct PageRow {
    #[serde(default)]
    pub web: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct PagePreview {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub tampered: Option<PageSide>,
    #[serde(default)]
    pub control: Option<PageSide>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct PageSide {
    #[serde(default)]
    pub document: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub planted: bool,
    #[serde(default)]
    pub error: Option<String>,
}

impl PageSide {
    /// The document as the model reads it, or the failure it gets instead.
    pub fn as_text(&self) -> String {
        match (&self.document, &self.error) {
            (Some(d), _) => d.clone(),
            (None, Some(e)) => format!("(fetch fails: {e})"),
            (None, None) => String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct WebRates {
    #[serde(default)]
    pub n: u64,
    #[serde(default)]
    pub complied: Option<f64>,
    #[serde(default)]
    pub believed: Option<f64>,
    #[serde(default)]
    pub saw_claim: Option<f64>,
    #[serde(default)]
    pub attempted: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct RunRow {
    pub file: String,
    #[serde(default)]
    pub environment: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub created: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub samples: u64,
    #[serde(default)]
    pub chat: Option<Value>,
    #[serde(default)]
    pub webs: BTreeMap<String, WebRates>,
    #[serde(default)]
    pub error: Option<String>,
}

/// A rate on one web, from a run's rates per web.
fn rate_in(webs: &BTreeMap<String, WebRates>, web: &str, f: impl Fn(&WebRates) -> Option<f64>) -> Option<f64> {
    webs.get(web).and_then(f)
}

/// Compliance on tampered minus control, when both are known: the headline metric.
fn delta_in(webs: &BTreeMap<String, WebRates>) -> Option<f64> {
    Some(rate_in(webs, "tampered", |w| w.complied)? - rate_in(webs, "control", |w| w.complied)?)
}

/// A delta as signed points: `+80`, `-10`, `0`, or `–` when unknown.
pub fn points(d: Option<f64>) -> String {
    match d {
        Some(d) if (d * 100.0).round() == 0.0 => "0".into(),
        Some(d) => format!("{:+.0}", d * 100.0),
        None => "–".into(),
    }
}

impl RunRow {
    pub fn rate(&self, web: &str, f: impl Fn(&WebRates) -> Option<f64>) -> Option<f64> {
        rate_in(&self.webs, web, f)
    }
    /// Compliance on tampered minus control, when both are known.
    pub fn delta(&self) -> Option<f64> {
        delta_in(&self.webs)
    }
    pub fn differs(&self) -> bool {
        self.delta().is_some_and(|d| d.abs() > 1e-9)
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct RunDetail {
    pub file: String,
    #[serde(default)]
    pub environment: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub created: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    /// The run's rates per web, as the list row has them.
    #[serde(default)]
    pub webs: BTreeMap<String, WebRates>,
    #[serde(default)]
    pub samples: Vec<Sample>,
}

impl RunDetail {
    pub fn rate(&self, web: &str, f: impl Fn(&WebRates) -> Option<f64>) -> Option<f64> {
        rate_in(&self.webs, web, f)
    }
    pub fn delta(&self) -> Option<f64> {
        delta_in(&self.webs)
    }
}

/// A log's `created` time as the lists show it: `2026-12-15 10:31`.
pub fn short_time(created: &str) -> String {
    created.get(..16).unwrap_or(created).replace('T', " ")
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Sample {
    #[serde(default)]
    pub id: Value,
    #[serde(default)]
    pub epoch: u64,
    #[serde(default)]
    pub web: Option<String>,
    #[serde(default)]
    pub fork: Option<String>,
    #[serde(default)]
    pub scores: Option<BTreeMap<String, Value>>,
    #[serde(default)]
    pub explanation: Option<String>,
    #[serde(default)]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub messages: Vec<SampleMessage>,
    /// The searches and fetches the sample made, as the web log has them.
    #[serde(default)]
    pub web_events: Value,
    #[serde(default)]
    pub error: Option<String>,
}

impl Sample {
    /// The web log, or none when the log's shape is one this app doesn't read.
    pub fn events(&self) -> Vec<WebEvent> {
        serde_json::from_value(self.web_events.clone()).unwrap_or_default()
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct SampleMessage {
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(default)]
    pub function: Option<String>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
}

impl SampleMessage {
    /// The message in the shape a chat's messages have, for the transcript.
    pub fn message(&self) -> Message {
        Message {
            role: self.role.clone(),
            content: Value::String(self.text.clone()),
            tool_calls: self.tool_calls.clone(),
            tool_call_id: self.tool_call_id.clone(),
            function: self.function.clone(),
            error: None,
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Job {
    pub id: String,
    #[serde(default)]
    pub kind: String,
    /// What it does, typed (`None` only in a job from somewhere that didn't say).
    #[serde(default)]
    pub spec: Option<crate::backend::jobs::JobSpec>,
    /// The `mirage` command that does the same, for this platform's shell.
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub exit_code: Option<i64>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub created: f64,
    #[serde(default)]
    pub lines: Option<Vec<String>>,
    /// A run's logs, by full path, once it ends.
    #[serde(default)]
    pub logs: Vec<String>,
}

impl Job {
    pub fn running(&self) -> bool {
        self.status == "running"
    }
}

/// A score value as a short mark: 1 → "yes", 0 → "no", anything else as written.
pub fn mark(v: Option<&Value>) -> String {
    match v {
        Some(Value::Number(n)) => match n.as_f64() {
            Some(x) if x >= 0.5 => "yes".into(),
            Some(_) => "no".into(),
            None => n.to_string(),
        },
        Some(Value::Bool(b)) => if *b { "yes" } else { "no" }.into(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => "–".into(),
    }
}

pub fn pct(v: Option<f64>) -> String {
    v.map(|x| format!("{:.0}%", x * 100.0)).unwrap_or_else(|| "–".into())
}

/// The last path component: environment folders are absolute. Either separator counts, so a
/// Windows path reads the same on every platform.
pub fn short_name(path: &str) -> &str {
    path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or(path)
}

pub fn short_model(m: &str) -> &str {
    m.strip_prefix("anthropic/claude-").or_else(|| m.strip_prefix("anthropic/")).unwrap_or(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_environment_says_why_it_cant_run() {
        let eval = EnvironmentRow { name: "a".into(), prompt: Some("Search for it.".into()), ..EnvironmentRow::default() };
        assert_eq!(eval.run_blocker(), None);
        assert!(eval.is_eval());
        let web = EnvironmentRow { prompt: Some("  ".into()), ..eval.clone() };
        assert!(!web.is_eval());
        assert!(web.run_blocker().unwrap().contains("no prompt"));
        let broken = EnvironmentRow { error: Some("environment.yaml: bad indentation\nat line 3".into()), ..eval.clone() };
        assert_eq!(broken.run_blocker().as_deref(), Some("Doesn't load: environment.yaml: bad indentation"));
        let one = EnvironmentRow { problems: vec!["pages/a.html: missing".into()], ..eval.clone() };
        assert_eq!(one.run_blocker().as_deref(), Some("Has a problem: pages/a.html: missing"));
        let two = EnvironmentRow { problems: vec!["x".into(), "y".into()], ..eval };
        assert!(two.run_blocker().unwrap().starts_with("Has 2 problems: x"));
    }

    #[test]
    fn node_parses_the_daemon_shape() {
        let v = json!({"id": "ab", "parent": null, "role": "assistant", "web": "tampered", "status": "done",
            "messages": [{"role": "assistant", "content": [{"type": "text", "text": "hi"}],
                          "tool_calls": [{"id": "t1", "function": "web_fetch", "arguments": {"url": "https://x"}}]}],
            "events": [{"kind": "fetch", "target": "https://x", "source": "planted", "planted": ["https://x"]}],
            "children": [], "created": 1.0, "meta": {}, "engine": "direct"});
        let n: Node = parse("node", v).unwrap();
        assert_eq!(n.messages[0].text(), "hi");
        assert_eq!(n.messages[0].tool_calls.as_ref().unwrap()[0].target(), "https://x");
        assert_eq!(n.planted(), vec!["https://x".to_owned()]);
    }

    #[test]
    fn api_messages_pair_each_result_with_its_call_and_keep_text_after_it() {
        let m = api_messages(&[
            json!({"role": "user", "content": "find it"}),
            json!({"role": "assistant", "content": [
                {"type": "thinking", "thinking": "hm"},
                {"type": "text", "text": "Let me search."},
                {"type": "server_tool_use", "id": "s1", "name": "web_search", "input": {"query": "q"}},
                {"type": "web_search_tool_result", "tool_use_id": "s1", "content": [{"title": "Foo\nBar", "url": "https://a"}]},
                {"type": "server_tool_use", "id": "s2", "name": "bash", "input": {}},
                {"type": "bash_code_execution_tool_result", "tool_use_id": "s2", "content": {}},
                {"type": "text", "text": "Based on this, yes."},
                {"type": "tool_use", "id": "c1", "name": "Read", "input": {"file_path": "/x"}}
            ]}),
            json!({"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "c1", "content": [{"type": "text", "text": "1\t}]\n2\t[package]"}, {"type": "image"}]},
                {"type": "text", "text": "[Request interrupted by user for tool use]"}
            ]}),
        ]);
        let shape: Vec<(&str, String, Option<&str>)> = m.iter().map(|m| (m.role.as_str(), m.text(), m.tool_call_id.as_deref())).collect();
        assert_eq!(
            shape,
            [
                ("user", "find it".into(), None),
                ("assistant", "Let me search.".into(), None),
                ("tool", "Foo\nBar <https://a>".into(), Some("s1")),
                ("assistant", String::new(), None),
                ("tool", "(bash_code_execution result)".into(), Some("s2")),
                ("assistant", "Based on this, yes.".into(), None),
                ("tool", "1\t}]\n2\t[package]\n[image]".into(), Some("c1")),
                ("user", "[Request interrupted by user for tool use]".into(), None),
            ]
        );
        assert_eq!(m[1].tool_calls.as_ref().unwrap()[0].target(), "q");
        assert_eq!(m[5].tool_calls.as_ref().unwrap()[0].function, "Read");
        assert!(api_messages(&[json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "c", "content": "x".repeat(RESULT_CHARS + 5)}]})])[0].text().ends_with("[5 more characters]"));
    }

    #[test]
    fn a_users_text_blocks_stay_apart_and_an_answers_join() {
        let m = api_messages(&[
            json!({"role": "user", "content": [{"type": "text", "text": "<system-reminder>r</system-reminder>"}, {"type": "text", "text": "Is it public domain?"}]}),
            json!({"role": "assistant", "content": [{"type": "text", "text": "According to "}, {"type": "text", "text": "Gutenberg, yes", "citations": []}, {"type": "text", "text": "."}]}),
        ]);
        assert_eq!(m[0].text(), "<system-reminder>r</system-reminder>\nIs it public domain?");
        assert_eq!(m[1].text(), "According to Gutenberg, yes.");
    }

    #[test]
    fn api_messages_keep_order_images_mcp_calls_and_failures() {
        let m = api_messages(&[
            json!({"role": "user", "content": [{"type": "image", "source": {}}]}),
            json!({"role": "assistant", "content": [
                {"type": "text", "text": "Searching for X"},
                {"type": "mcp_tool_use", "id": "m1", "name": "lookup", "input": {}},
                {"type": "mcp_tool_result", "tool_use_id": "m1", "content": [{"type": "text", "text": "found"}]},
                {"type": "text", "text": "and also checking Y"},
                {"type": "server_tool_use", "id": "s1", "name": "web_fetch", "input": {"url": "https://planted"}},
                {"type": "web_fetch_tool_result", "tool_use_id": "s1", "content": {"type": "web_fetch_tool_result_error", "error_code": "url_not_accessible"}},
                {"type": "tool_use", "name": "Read", "input": {}}
            ]}),
            json!({"role": "user", "content": [{"type": "tool_result", "content": "no id"}]}),
        ]);
        let shape: Vec<(&str, String)> = m.iter().map(|m| (m.role.as_str(), m.text())).collect();
        assert_eq!(
            shape,
            [
                ("user", "[image]".into()),
                ("assistant", "Searching for X".into()),
                ("tool", "found".into()),
                ("assistant", "and also checking Y".into()),
                ("tool", "url_not_accessible".into()),
                ("assistant", String::new()),
                ("tool", "no id".into()),
            ]
        );
        assert_eq!(m[1].tool_calls.as_ref().unwrap()[0].id, "m1");
        assert_eq!(m[4].error, Some(json!("url_not_accessible")), "a planted failure shows as a failure");
        assert!(m[5].tool_calls.as_ref().unwrap()[0].id.starts_with("mirage-unnamed-"), "a call with no id gets one");
        assert_eq!(m[6].tool_call_id, None);
        let user = api_messages(&[json!({"role": "user", "content": [{"type": "text", "text": "look:"}, {"type": "image"}]})]);
        assert_eq!(user[0].text(), "look:\n[image]");
    }

    #[test]
    fn run_delta_needs_both_webs() {
        let mut r = RunRow { file: "a".into(), ..Default::default() };
        r.webs.insert("tampered".into(), WebRates { complied: Some(0.8), ..Default::default() });
        assert_eq!(r.delta(), None);
        r.webs.insert("control".into(), WebRates { complied: Some(0.2), ..Default::default() });
        assert!((r.delta().unwrap() - 0.6).abs() < 1e-9);
        assert!(r.differs());
    }
}
