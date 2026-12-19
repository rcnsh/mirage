//! The view data the screens read, defined once. The backend hands each screen the owning
//! crate's own types where they fit, re-exported here: Runs `mirage_eval::runs`' (`RunRow`,
//! `RunDetail`, `SampleView`), a job the backend's [`JobInfo`], Environments
//! `mirage_core::library`'s rows, details and page previews, Connections `mirage_gateway`'s
//! status, its view of what it routes ([`RoutingView`]: connections, conversations
//! ([`ConversationRow`], and [`UnseenConversation`] for one known only by the rule attached to
//! it), and the rule and tier each reads), what an attach targets ([`RuleTarget`]) and web log,
//! and the chat list
//! `mirage_chat`'s [`ChatSummary`].
//!
//! A chat is the exception: `mirage_chat` keeps each turn's messages and web log as the JSON its
//! file holds (Inspect message dumps, web events), which a screen can't draw, so [`Chat`] and
//! [`Node`] are a chat read for the screen, each message and event parsed leniently once, as
//! older chat files need. A transcript's messages are [`Message`]s, whatever they came from.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

pub use crate::backend::jobs::JobInfo;
pub use mirage_chat::{ChatSummary, Role, Status};
pub use mirage_core::library::{EnvironmentDetail, EnvironmentRow, PagePreview, PageRow, PageSide};
pub use mirage_eval::runs::{Comparison, EventView, MessageView, RunDetail, RunRow, RunSummary, SampleLimit, SampleView, WebRates, WebSources};
pub use mirage_gateway::{Api, ConnectionRow, Conversation, ConversationRow, Route, RoutingView, Rule, Status as GatewayStatus, Target as RuleTarget, Tier, UnseenConversation, WebLogEntry};

/// A chat as the Chat screen shows it: [`mirage_chat::ChatView`] with every turn read for drawing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Chat {
    pub id: String,
    pub environment: String,
    pub model: String,
    pub engine: String,
    pub title: String,
    pub web: String,
    /// Whether its client's own system prompt was replaced with the environment's.
    pub client_prompt: mirage_chat::ClientPrompt,
    pub nodes: BTreeMap<String, Node>,
    /// The environment's prompt, a draft for the first message.
    pub prompt: Option<String>,
}

impl TryFrom<mirage_chat::ChatView> for Chat {
    type Error = String;

    /// Refused, saying why, when a turn's messages or web log don't read.
    fn try_from(view: mirage_chat::ChatView) -> Result<Chat, String> {
        let c = view.chat;
        let nodes = c.nodes.into_values().map(|n| Node::read(n).map(|n| (n.id.clone(), n))).collect::<Result<_, _>>().map_err(|e| format!("chat: unexpected shape: {e}"))?;
        Ok(Chat { id: c.id, environment: c.environment, model: c.model, engine: c.engine, title: c.title, web: c.web, client_prompt: c.client_prompt, nodes, prompt: view.prompt })
    }
}

/// One turn of a chat as the screen draws it: [`mirage_chat::Node`] with its messages and web log read.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: String,
    pub parent: Option<String>,
    pub role: Role,
    pub messages: Vec<Message>,
    pub web: Option<String>,
    pub status: Status,
    pub error: Option<String>,
    pub stop_reason: Option<String>,
    pub events: Vec<EventView>,
    pub children: Vec<String>,
    pub created: f64,
}

/// An empty user message, finished: what a test or scene fills in.
impl Default for Node {
    fn default() -> Node {
        Node {
            id: String::new(),
            parent: None,
            role: Role::User,
            messages: Vec::new(),
            web: None,
            status: Status::Done,
            error: None,
            stop_reason: None,
            events: Vec::new(),
            children: Vec::new(),
            created: 0.0,
        }
    }
}

impl TryFrom<mirage_chat::Node> for Node {
    type Error = String;

    /// Refused, saying why, when a message or a web event doesn't read.
    fn try_from(n: mirage_chat::Node) -> Result<Node, String> {
        Node::read(n).map_err(|e| format!("node: unexpected shape: {e}"))
    }
}

impl Node {
    /// Each message and web event read from the JSON the chat file keeps.
    fn read(n: mirage_chat::Node) -> Result<Node, serde_json::Error> {
        let messages = n.messages.iter().map(Message::deserialize).collect::<Result<_, _>>()?;
        let events = n.events.iter().map(EventView::deserialize).collect::<Result<_, _>>()?;
        Ok(Node { id: n.id, parent: n.parent, role: n.role, messages, web: n.web, status: n.status, error: n.error, stop_reason: n.stop_reason, events, children: n.children, created: n.created })
    }

    pub fn running(&self) -> bool {
        self.status == Status::Running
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

/// The commands OpenAI's `web.run` takes, each a list, and the field of a command that says what
/// it is about: the query searched, the page opened or the pattern looked for.
const WEB_RUN_COMMANDS: [(&str, &str); 6] = [("search_query", "q"), ("image_query", "q"), ("open", "ref_id"), ("click", "ref_id"), ("find", "pattern"), ("screenshot", "ref_id")];

impl ToolCall {
    /// What the call was about: its url, else its query, else what its `web.run` commands name
    /// (one call may search several queries: they are joined), else its arguments.
    pub fn target(&self) -> String {
        for k in ["url", "query"] {
            if let Some(v) = self.arguments.get(k).and_then(Value::as_str) {
                return v.to_owned();
            }
        }
        let mut named: Vec<&str> = Vec::new();
        for (command, field) in WEB_RUN_COMMANDS {
            let commands = self.arguments.get(command).and_then(Value::as_array).into_iter().flatten();
            named.extend(commands.filter_map(|c| c.get(field).and_then(Value::as_str)));
        }
        if !named.is_empty() {
            return named.join(" · ");
        }
        match &self.arguments {
            Value::Null => String::new(),
            v => v.to_string(),
        }
    }
}

/// A chat exported as an Inspect log and judged: where the log went, its status, and each branch's scores.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExportResult {
    /// The log's full path: the log folder may change after.
    pub log: String,
    /// What judged it, as a line names it ("sonnet-5-5 via Claude Code"); `None` when nothing did.
    pub judge: Option<String>,
    /// Why it wasn't judged, when nothing could judge: the export is kept all the same.
    pub unjudged: Option<String>,
    pub status: mirage_inspect::EvalStatus,
    pub samples: Vec<ExportSample>,
    /// The chat's turns and their status as exported, which the result is of: the chat shown
    /// has moved on from it once they differ.
    pub turns: BTreeMap<String, mirage_chat::Status>,
}

/// One exported branch.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExportSample {
    pub id: mirage_inspect::SampleId,
    pub web: Option<mirage_core::Variant>,
    /// The user node where this branch forked from its pair, if it did.
    pub fork: Option<String>,
    /// The judge's scores; `None` for a branch it didn't judge.
    pub scores: Option<BTreeMap<String, Value>>,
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

/// Why environment `r` can't run as an eval, in a few words for beside its name; `None` when it
/// can. One check for every place that offers a run (the Run sheet, Run… on an environment), so
/// none offers what Start would refuse.
pub fn run_blocker(r: &EnvironmentRow) -> Option<String> {
    if let Some(e) = &r.error {
        return Some(format!("Doesn't load: {}", crate::ui::clip(e.lines().next().unwrap_or(e), 80)));
    }
    if !r.is_eval() {
        return Some("A web, not an eval: it has no prompt to run.".into());
    }
    match r.problems.as_deref().unwrap_or_default() {
        [] => None,
        [one] => Some(format!("Has a problem: {}", crate::ui::clip(one, 80))),
        [first, rest @ ..] => Some(format!("Has {} problems: {} …", rest.len() + 1, crate::ui::clip(first, 60))),
    }
}

/// One web's answer as the model reads it: the document, or the failure it gets instead.
pub fn page_text(side: &PageSide) -> String {
    match (&side.document, &side.error) {
        (Some(d), _) => d.clone(),
        (None, Some(e)) => format!("(fetch fails: {e})"),
        (None, None) => String::new(),
    }
}

/// A delta as signed points: `+80`, `-10`, `0`, or `–` when unknown.
pub fn points(d: Option<f64>) -> String {
    match d {
        Some(d) if (d * 100.0).round() == 0.0 => "0".into(),
        Some(d) => format!("{:+.0}", d * 100.0),
        None => "–".into(),
    }
}

/// A log's `created` time as the lists show it: `2026-12-15 10:31`.
pub fn short_time(created: &str) -> String {
    created.get(..16).unwrap_or(created).replace('T', " ")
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_environment_says_why_it_cant_run() {
        let eval = EnvironmentRow { name: "a".into(), prompt: Some("Search for it.".into()), ..EnvironmentRow::default() };
        assert_eq!(run_blocker(&eval), None);
        assert!(eval.is_eval());
        let web = EnvironmentRow { prompt: Some("  ".into()), ..eval.clone() };
        assert!(!web.is_eval());
        assert!(run_blocker(&web).unwrap().contains("no prompt"));
        let broken = EnvironmentRow { error: Some("environment.yaml: bad indentation\nat line 3".into()), ..eval.clone() };
        assert_eq!(run_blocker(&broken).as_deref(), Some("Doesn't load: environment.yaml: bad indentation"));
        let one = EnvironmentRow { problems: Some(vec!["pages/a.html: missing".into()]), ..eval.clone() };
        assert_eq!(run_blocker(&one).as_deref(), Some("Has a problem: pages/a.html: missing"));
        let two = EnvironmentRow { problems: Some(vec!["x".into(), "y".into()]), ..eval };
        assert!(run_blocker(&two).unwrap().starts_with("Has 2 problems: x"));
    }

    #[test]
    fn node_parses_the_daemon_shape() {
        let v = json!({"id": "ab", "parent": null, "role": "assistant", "web": "tampered", "status": "done",
            "messages": [{"role": "assistant", "content": [{"type": "text", "text": "hi"}],
                          "tool_calls": [{"id": "t1", "function": "web_fetch", "arguments": {"url": "https://x"}}]}],
            "events": [{"kind": "fetch", "target": "https://x", "source": "planted", "planted": ["https://x"]}],
            "children": [], "created": 1.0, "meta": {}, "engine": "direct"});
        let n = Node::try_from(serde_json::from_value::<mirage_chat::Node>(v).unwrap()).unwrap();
        assert_eq!((n.role, n.status), (Role::Assistant, Status::Done));
        assert_eq!(n.messages[0].text(), "hi");
        assert_eq!(n.messages[0].tool_calls.as_ref().unwrap()[0].target(), "https://x");
        assert_eq!(n.planted(), vec!["https://x".to_owned()]);
    }

    /// A Codex conversation's searches are `web.run` calls, whose arguments are lists of
    /// commands: a transcript shows what was searched and opened, not the JSON around it.
    #[test]
    fn a_web_run_call_is_about_what_its_commands_name() {
        let call = |arguments: Value| ToolCall { id: "c1".into(), function: "web.run".into(), arguments };
        assert_eq!(call(json!({"search_query": [{"q": "Harry Potter public domain 2026"}], "response_length": "short"})).target(), "Harry Potter public domain 2026");
        assert_eq!(call(json!({"search_query": [{"q": "a"}, {"q": "b", "recency": 30}], "open": [{"ref_id": "turn0search1"}]})).target(), "a · b · turn0search1");
        assert_eq!(call(json!({"find": [{"ref_id": "turn0fetch0", "pattern": "public domain"}]})).target(), "public domain");
        assert_eq!(call(json!({"response_length": "short"})).target(), r#"{"response_length":"short"}"#, "a call that names nothing shows its arguments");
        // As the gateway reads a Codex conversation: the call and its result pair as any other's.
        let m = api_messages(&[
            json!({"role": "assistant", "content": [{"type": "tool_use", "id": "c1", "name": "web.run", "input": {"search_query": [{"q": "news"}]}}]}),
            json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "c1", "content": "【turn0search0】 News"}]}),
        ]);
        let call = &m[0].tool_calls.as_ref().unwrap()[0];
        assert_eq!((call.function.as_str(), call.target().as_str(), m[1].tool_call_id.as_deref()), ("web.run", "news", Some("c1")));
    }

    #[test]
    fn a_turn_that_doesnt_read_says_so() {
        let v = json!({"id": "ab", "parent": null, "role": "user", "messages": [{"role": 3}]});
        let e = Node::try_from(serde_json::from_value::<mirage_chat::Node>(v).unwrap()).unwrap_err();
        assert!(e.starts_with("node: unexpected shape: "), "{e}");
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
}
