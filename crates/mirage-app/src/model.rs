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
    /// Saved (made here or with the API), not just seen.
    #[serde(default)]
    pub saved: bool,
    #[serde(default)]
    pub rule: Option<Rule>,
    /// Most recent first.
    #[serde(default)]
    pub conversations: Vec<Session>,
}

/// One message of a conversation the gateway saw: its text, with tool calls and results written
/// into it as `[calls name {input}]`, `[tool result: …]`, `[search results: …]` and `[fetched url]`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Turn {
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub text: String,
}

impl Turn {
    /// The turns as messages in Inspect's shape, so a transcript draws them as it draws a chat:
    /// each `[calls …]` line becomes a tool call and each result a tool message answering the
    /// calls in order.
    ///
    /// The gateway writes a server tool's result on one line (`[search results: …]`,
    /// `[fetched …]`, or only its name, `[bash_code_execution_tool_result]`). A client tool's
    /// `[tool result: …]` may span lines and hold brackets of its own, and the gateway may have
    /// cut it short, so it runs to the next line that starts a block, and within that ends at the
    /// last line ending in `]`: lines after that are text written after the result (the user's,
    /// in a user turn). Text after a result in an assistant turn is the model's next message, read
    /// after the result. A user turn that is only tool results is no user message.
    pub fn messages(turns: &[Turn]) -> Vec<Message> {
        const CLIENT: &str = "[tool result: ";
        const SERVER: [&str; 2] = ["[search results: ", "[fetched "];
        /// A line the gateway writes for a block of its own: a call, a result, or a block it
        /// names only by its type (`[image]`, `[x_tool_result]`).
        fn starts_block(line: &str) -> bool {
            let named = line.strip_prefix('[').and_then(|r| r.strip_suffix(']')).is_some_and(|r| !r.is_empty() && r.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
            named || line.starts_with(CLIENT) || SERVER.iter().any(|p| line.starts_with(p)) || (line.starts_with("[calls ") && line.ends_with(']'))
        }
        /// What one turn has read so far: text and calls not yet written out, and the results
        /// answering them.
        #[derive(Default)]
        struct Part<'a> {
            text: Vec<&'a str>,
            calls: Vec<ToolCall>,
            results: Vec<String>,
        }
        fn flush(role: &str, p: &mut Part, out: &mut Vec<Message>, first: bool) {
            let text = p.text.join("\n").trim().to_owned();
            if !text.is_empty() || !p.calls.is_empty() || (role == "assistant" && first) {
                let calls = std::mem::take(&mut p.calls);
                out.push(Message { role: role.to_owned(), content: Value::String(text), tool_calls: (!calls.is_empty()).then_some(calls), ..Message::default() });
            }
            p.text.clear();
            out.extend(p.results.drain(..).map(|r| Message { role: "tool".into(), content: Value::String(r), ..Message::default() }));
        }
        let mut out = Vec::new();
        let mut n = 0;
        for t in turns {
            let lines: Vec<&str> = t.text.lines().collect();
            let mut p = Part::default();
            let mut first = true;
            let mut i = 0;
            while i < lines.len() {
                let line = lines[i];
                i += 1;
                if let Some(call) = line.strip_prefix("[calls ").and_then(|r| r.strip_suffix(']')) {
                    if !p.results.is_empty() {
                        flush(&t.role, &mut p, &mut out, first);
                        first = false;
                    }
                    let (function, input) = call.split_once(' ').unwrap_or((call, ""));
                    n += 1;
                    p.calls.push(ToolCall { id: format!("call{n}"), function: function.to_owned(), arguments: serde_json::from_str(input).unwrap_or(Value::Null) });
                } else if let Some(r) = line.strip_prefix(CLIENT) {
                    let next = (i..lines.len()).find(|&j| starts_block(lines[j])).unwrap_or(lines.len());
                    let last = (i - 1..next).rev().find(|&j| lines[j].ends_with(']')).unwrap_or(next - 1);
                    let mut result = std::iter::once(r).chain(lines[i..last + 1].iter().copied()).collect::<Vec<_>>().join("\n");
                    if lines[last].ends_with(']') {
                        result.pop();
                    }
                    p.results.push(result);
                    i = last + 1;
                } else if let Some(r) = SERVER.iter().find_map(|pre| line.strip_prefix(pre)) {
                    p.results.push(r.strip_suffix(']').unwrap_or(r).to_owned());
                } else if let Some(kind) = line.strip_prefix('[').and_then(|r| r.strip_suffix("_tool_result]")) {
                    p.results.push(format!("({kind} result)"));
                } else {
                    if !p.results.is_empty() {
                        // Text after a result was written after it.
                        flush(&t.role, &mut p, &mut out, first);
                        first = false;
                    }
                    p.text.push(line);
                }
            }
            flush(&t.role, &mut p, &mut out, first);
        }
        out
    }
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
    #[serde(default)]
    pub argv: Vec<String>,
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
    /// A run's logs, by file name (what [`crate::screens::runs::open`] takes), once it ends.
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

/// The last path component: environment folders are absolute.
pub fn short_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

pub fn short_model(m: &str) -> &str {
    m.strip_prefix("anthropic/claude-").or_else(|| m.strip_prefix("anthropic/")).unwrap_or(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
    fn gateway_turns_become_calls_and_results() {
        let turns = [
            Turn { role: "user".into(), text: "find it".into() },
            Turn { role: "assistant".into(), text: "Let me check.\n[calls WebSearch {\"query\":\"q\"}]".into() },
            Turn { role: "user".into(), text: "[tool result: hits:\n\nLinks: [{\"title\":\"A\"}]\n- one\n- two]".into() },
            Turn { role: "assistant".into(), text: "Done.".into() },
        ];
        let m = Turn::messages(&turns);
        assert_eq!(m.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(), ["user", "assistant", "tool", "assistant"]);
        assert_eq!(m[1].text(), "Let me check.");
        assert_eq!(m[1].tool_calls.as_ref().unwrap()[0].target(), "q");
        assert_eq!(m[2].text(), "hits:\n\nLinks: [{\"title\":\"A\"}]\n- one\n- two", "a result's later lines stay in it, even one ending in ]");
    }

    #[test]
    fn a_client_result_runs_to_its_last_bracket_before_the_next_block() {
        let turns = [
            Turn { role: "assistant".into(), text: "[calls WebFetch {}]".into() },
            Turn { role: "user".into(), text: "[tool result: the page]\nActually, stop and summarise".into() },
            Turn { role: "assistant".into(), text: "[calls Read {}]\n[calls Grep {}]".into() },
            // Brackets that don't balance: a stray `]` early, and a result the gateway cut short.
            Turn { role: "user".into(), text: "[tool result:      1\t}]\n     2\tfoo]\n[tool result: [{\"a\":1}… [5000 more characters]]\n[image]".into() },
            Turn { role: "assistant".into(), text: "[calls web_search {}]\n[search results: Spec [draft… <https://a>]\nBased on this, yes.".into() },
        ];
        let m = Turn::messages(&turns);
        let shape: Vec<(&str, String)> = m.iter().map(|m| (m.role.as_str(), m.text())).collect();
        assert_eq!(
            shape,
            [
                ("assistant", String::new()),
                ("tool", "the page".into()),
                ("user", "Actually, stop and summarise".into()),
                ("assistant", String::new()),
                ("tool", "     1\t}]\n     2\tfoo".into()),
                ("tool", "[{\"a\":1}… [5000 more characters]".into()),
                ("user", "[image]".into()),
                ("assistant", String::new()),
                ("tool", "Spec [draft… <https://a>".into()),
                ("assistant", "Based on this, yes.".into()),
            ]
        );
    }

    #[test]
    fn an_answer_after_a_server_tool_result_follows_the_result() {
        let turns = [
            Turn { role: "user".into(), text: "find it".into() },
            Turn {
                role: "assistant".into(),
                text: "Let me search.\n[calls web_search {\"query\":\"q\"}]\n[search results: A <https://a>]\n[calls bash {}]\n[bash_code_execution_tool_result]\n[calls web_fetch {\"url\":\"https://a\"}]\n[fetched https://a]\nBased on these results, yes.".into(),
            },
        ];
        let m = Turn::messages(&turns);
        assert_eq!(m.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(), ["user", "assistant", "tool", "assistant", "tool", "assistant", "tool", "assistant"]);
        assert_eq!(m[1].text(), "Let me search.");
        assert_eq!(m[2].text(), "A <https://a>");
        assert_eq!(m[3].tool_calls.as_ref().unwrap()[0].function, "bash");
        assert_eq!(m[4].text(), "(bash_code_execution result)", "a result written by name still answers its call");
        assert_eq!(m[6].text(), "https://a");
        assert_eq!(m[7].text(), "Based on these results, yes.", "the answer isn't swallowed by the result before it");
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
