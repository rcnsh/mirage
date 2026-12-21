//! The Claude Code engine and adapter: each turn is a real `claude -p` run through the in-process gateway and proxy.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use indexmap::IndexMap;
use mirage_gateway::clientenv::{Existing, client_env};
use mirage_gateway::{Gateway, GatewayHandle};
use mirage_inspect::{AssistantMessage, ChatMessage, Content, ContentReasoning, ContentText, MessageContent, ModelUsage, ToolCall, ToolCallError, ToolMessage, short_uuid};
use mirage_model::names::{Provider, resolve};
use mirage_model::{Error, Levels, LoopEnd, ModelInfo, ModelList, Response};
use serde_json::{Map, Value, json};

use crate::client::{Client, Launch};
use crate::engines::{Engine, OnMessage, Turn, TurnContext, TurnError};
use crate::harness::{self, Run, Setup, SignIn};
use crate::judge::{Unread, count, reply, said};
use crate::tree::ClientPrompt;

pub use crate::harness::client_url;

pub const PROGRAM: &str = "claude";
pub const FOLDER: &str = "claude-code";
pub const ERROR: &str = "ClaudeCodeError";
pub const TOOLS: &str = "WebSearch,WebFetch";
/// `-p` asks for `thinking.display: updates`, which returns the thinking empty; `showThinkingSummaries` asks for
/// `summarized` and changes nothing else in the request.
const SETTINGS: &str = r#"{"skipWebFetchPreflight": true, "showThinkingSummaries": true}"#;

fn error(message: impl Into<String>) -> TurnError {
    TurnError::new(ERROR, message)
}

pub struct ClaudeCodeEngine {
    setup: Setup,
}

impl ClaudeCodeEngine {
    pub fn new(gateway: Arc<Gateway>, gateway_url: impl Into<String>, workdir: impl Into<PathBuf>, ca_dir: impl Into<PathBuf>) -> Self {
        ClaudeCodeEngine { setup: Setup { gateway, gateway_url: gateway_url.into(), workdir: workdir.into(), ca_dir: ca_dir.into(), program: PROGRAM.into(), env: None } }
    }

    pub fn for_gateway(handle: &GatewayHandle, home: &Path) -> Self {
        ClaudeCodeEngine { setup: Setup::for_gateway(handle, home, FOLDER, PROGRAM) }
    }

    pub fn with_claude(mut self, claude: impl Into<String>) -> Self {
        self.setup.program = claude.into();
        self
    }

    pub fn with_env(mut self, env: HashMap<String, String>) -> Self {
        self.setup.env = Some(env);
        self
    }

    pub fn with_workdir(mut self, workdir: impl Into<PathBuf>) -> Self {
        self.setup.workdir = workdir.into();
        self
    }

    pub fn command(&self, ctx: &TurnContext) -> Vec<String> {
        let model = resolve(&ctx.model).map_or_else(|_| ctx.model.clone(), |(_, id)| id);
        let mut cmd: Vec<String> = [&self.setup.program, "-p", "--output-format", "stream-json", "--verbose", "--model", &model].map(str::to_owned).to_vec();
        cmd.extend(["--tools", TOOLS, "--allowedTools", TOOLS, "--strict-mcp-config", "--setting-sources", "project"].map(str::to_owned));
        cmd.extend(["--settings".to_owned(), SETTINGS.to_owned()]);
        match ctx.client_prompt {
            ClientPrompt::Replace => cmd.extend(["--system-prompt".to_owned(), ctx.system.clone()]),
            ClientPrompt::Keep if !ctx.system.is_empty() => cmd.extend(["--append-system-prompt".to_owned(), ctx.system.clone()]),
            ClientPrompt::Keep => {}
        }
        if let Some(level) = ctx.reasoning.level() {
            cmd.extend(["--effort".to_owned(), level.to_owned()]);
        }
        if let Some(session) = ctx.meta.get("claude_session").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            cmd.extend(["--resume".to_owned(), session.to_owned(), "--fork-session".to_owned()]);
        }
        if let Some(calls) = ctx.max_model_calls {
            cmd.extend(["--max-turns".to_owned(), calls.to_string()]);
        }
        cmd
    }

    pub fn environment(&self, session: &str) -> Result<HashMap<String, String>, TurnError> {
        self.environment_from(self.setup.launch(Client::ClaudeCode).map_err(error)?.env, session)
    }

    fn environment_from(&self, base: HashMap<String, String>, session: &str) -> Result<HashMap<String, String>, TurnError> {
        let Some(proxy) = self.setup.proxy(&base).map_err(error)? else {
            return Err(error("the Claude Code engine needs the HTTPS proxy for WebFetch; start the gateway with its proxy"));
        };
        let existing = Existing {
            headers: base.get("ANTHROPIC_CUSTOM_HEADERS").map(String::as_str),
            // Only the gateway is exempt: an inherited exclusion (NO_PROXY=*, a planted host) would
            // let WebFetch reach the real site instead of the turn's web.
            no_proxy: None,
        };
        let extra = client_env(&self.setup.gateway_url, session, Some(&proxy.url), Some(&proxy.node_ca), Some(&proxy.bundle), existing).map_err(|e| error(e.to_string()))?;
        let mut env = base;
        env.extend(extra);
        Ok(env)
    }
}

const MODELS_REQUEST: &str = "mirage-models";

/// Claude Code has no command that prints its models. On `-p` with `stream-json` both ways it answers an
/// `initialize` control request with what it offers, calls no model, and exits when stdin closes.
pub(crate) async fn models(program: &str, launch: &Launch, wait: Duration) -> Result<ModelList, String> {
    let args = ["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--strict-mcp-config", "--setting-sources", "project", "--no-session-persistence"];
    let request = json!({"type": "control_request", "request_id": MODELS_REQUEST, "request": {"subtype": "initialize"}});
    let what = format!("{program} -p");
    catalogue(&harness::ask(launch.ask(program, &what, &args, &format!("{request}\n"), wait)).await?)
}

pub const SIGN_IN: &str = "claude auth login";

pub(crate) async fn sign_in(program: &str, launch: &Launch, wait: Duration) -> Result<SignIn, String> {
    let what = format!("{program} auth status");
    let answer = harness::answer(launch.ask(program, &what, &["auth", "status", "--json"], "", wait)).await?;
    match signed_in(&answer.stdout) {
        Err(_) if !answer.ok => Err(format!("`{what}` failed: {}", harness::showable(answer.last_words()).unwrap_or(harness::WITHHELD))),
        read => read,
    }
}

pub fn signed_in(printed: &str) -> Result<SignIn, String> {
    const UNSAID: &str = "Claude Code didn't say whether it is signed in; a newer Claude Code may be needed";
    let status: Value = serde_json::from_str(printed.trim()).map_err(|_| UNSAID)?;
    if !status["loggedIn"].as_bool().ok_or(UNSAID)? {
        return Ok(SignIn::Out);
    }
    let said = |key: &str| status[key].as_str().and_then(harness::named);
    let with = match said("authMethod") {
        Some("claude.ai") => Some(match said("subscriptionType") {
            Some(plan) => {
                let mut rest = plan.chars();
                let first: String = rest.next().into_iter().flat_map(char::to_uppercase).collect();
                format!("a Claude {first}{} subscription", rest.as_str())
            }
            None => "a Claude subscription".to_owned(),
        }),
        // The source is a variable's or a setting's name, never the key.
        Some("api_key") => Some(said("apiKeySource").map_or("an API key".to_owned(), |source| format!("an API key ({source})"))),
        Some("oauth_token") => Some("an OAuth token".to_owned()),
        Some(other) => Some(other.to_owned()),
        None => None,
    };
    Ok(SignIn::In { with })
}

/// The `control_response` among Claude Code's lines, as a picker's list in Claude Code's order. `default` adds a
/// row only where it alone names its model (a setup that restricts the models offered). A `displayName` with no
/// version in it (`Opus`, under an API key or an endpoint) names no one model, so that model is shown by its id.
pub fn catalogue(printed: &str) -> Result<ModelList, String> {
    let answer = printed
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|event| event["type"] == "control_response" && event["response"]["request_id"] == MODELS_REQUEST)
        .ok_or("Claude Code didn't answer which models it offers; a newer Claude Code may be needed")?;
    let answer = &answer["response"];
    if answer["subtype"] != "success" {
        return Err(format!("Claude Code couldn't say which models it offers: {}", answer["error"].as_str().unwrap_or("no reason given")));
    }
    let offered = answer["response"]["models"].as_array().ok_or("Claude Code's answer lists no models; a newer Claude Code may be needed")?;
    let mut list = ModelList::default();
    let mut default = None;
    for model in offered {
        let named = model["value"].as_str().unwrap_or_default();
        // An alias with no model behind it names nothing a chat could record.
        let Some(id) = model["resolvedModel"].as_str().or(Some(named).filter(|name| name.starts_with("claude-"))).filter(|id| !id.trim().is_empty()) else { continue };
        if named == "default" {
            default = Some((id, effort_levels(model)));
            continue;
        }
        if list.iter().any(|kept| kept.id == id) {
            continue;
        }
        let name = model["displayName"].as_str().filter(|name| name.chars().any(|c| c.is_ascii_digit())).unwrap_or_default();
        let mut info = ModelInfo::new(id, name, None);
        info.levels = effort_levels(model);
        if model["overflow"] == true { list.older.push(info) } else { list.latest.push(info) }
    }
    if let Some((id, levels)) = default.filter(|(id, _)| !list.iter().any(|kept| kept.id == *id)) {
        let mut info = ModelInfo::new(id, "", None);
        info.levels = levels;
        list.latest.insert(0, info);
    }
    Ok(list)
}

/// The levels `--effort` takes for a model, as `initialize` lists them. `ultracode` is left out, since it changes the
/// agent's loop as well as the effort; Claude Code says no default, which differs from the API's.
fn effort_levels(model: &Value) -> Option<Levels> {
    let listed = model["supportedEffortLevels"].as_array()?;
    let levels: Vec<String> = listed.iter().filter_map(Value::as_str).filter(|level| *level != "ultracode").map(str::to_owned).collect();
    (!levels.is_empty()).then(|| Levels { levels, default: None, source: "Claude Code's model list".into() })
}

/// Every engine that stands in for this one answers `Engine::check_model` with this.
pub fn check_model(model: &str) -> Option<String> {
    let claudes = matches!(resolve(model), Ok((Provider::Anthropic, _)));
    (!claudes).then(|| format!("the Claude Code engine runs Claude models only, not '{model}'"))
}

/// `--name`: an unnamed session costs one more call, to a smaller model, that names it; the verdict's own request
/// is the same either way (checked on Claude Code 2.1.352).
pub const VERDICT_ARGS: [&str; 13] =
    ["-p", "--output-format", "json", "--system-prompt", "", "--tools", "", "--strict-mcp-config", "--setting-sources", "project", "--no-session-persistence", "--name", "mirage-judge"];

pub(crate) fn verdict_args(model: &str, level: Option<&str>) -> Vec<String> {
    let effort = level.into_iter().flat_map(|level| ["--effort".to_owned(), level.to_owned()]);
    VERDICT_ARGS.iter().map(|arg| (*arg).to_owned()).chain(["--model".to_owned(), model.to_owned()]).chain(effort).collect()
}

/// `claude -p --output-format json` prints one JSON object: the answer in `result`, the main model's usage in
/// `usage`, and on a failure `is_error`, with `api_error_status` when the API refused it.
pub fn verdict_reply(printed: &str, model: &str) -> Result<Response, Unread> {
    let client = Client::ClaudeCode;
    let Some(result) = printed.lines().rev().filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok()).find(|v| v["type"] == "result") else { return Err(Unread::Nothing) };
    let text = result["result"].as_str().unwrap_or_default();
    if result["is_error"].as_bool().unwrap_or(false) {
        let message = said(client, text);
        return Err(Unread::Said(match result["api_error_status"].as_u64().and_then(|status| u16::try_from(status).ok()) {
            Some(status) => Error::Api { status, kind: String::new(), message, body: String::new(), retry_after: None, should_retry: Some(false) },
            None => Error::Config(message),
        }));
    }
    let usage = &result["usage"];
    let counted = json!({
        "input_tokens": count(&usage["input_tokens"]),
        "output_tokens": count(&usage["output_tokens"]),
        "cache_creation_input_tokens": count(&usage["cache_creation_input_tokens"]),
        "cache_read_input_tokens": count(&usage["cache_read_input_tokens"]),
    });
    reply(model, text, counted)
}

/// What a `result` event counts in `modelUsage`: every call the session made, by the model that answered, its side
/// calls (a `WebFetch` summary, a session's name) among them. Its `usage` beside it counts this run's main loop alone.
fn used(result: &Map<String, Value>) -> IndexMap<String, ModelUsage> {
    let models = result.get("modelUsage").and_then(Value::as_object);
    let one = |(model, counts): (&String, &Value)| {
        let n = |key: &str| count(&counts[key]);
        let (input, output, write, read) = (n("inputTokens"), n("outputTokens"), n("cacheCreationInputTokens"), n("cacheReadInputTokens"));
        let usage = ModelUsage {
            input_tokens: input,
            output_tokens: output,
            total_tokens: input + output + write + read,
            input_tokens_cache_write: Some(write),
            input_tokens_cache_read: Some(read),
            reasoning_tokens: Some(n("thinkingTokens")),
            ..Default::default()
        };
        (format!("anthropic/{model}"), usage)
    };
    models.into_iter().flatten().map(one).collect()
}

/// A turn's own use: its session's counts less the turn above's, without the models it never called.
fn own(session: &IndexMap<String, ModelUsage>, parent: &Map<String, Value>) -> IndexMap<String, ModelUsage> {
    let earlier = harness::earlier(parent);
    let turn = |(model, counts): (&String, &ModelUsage)| (model.clone(), earlier.get(model).map_or_else(|| counts.clone(), |earlier| harness::less(counts, earlier)));
    session.iter().map(turn).filter(|(_, counts)| counts.total_tokens > 0).collect()
}

/// Removes the session files Claude Code keeps for `sessions` in the home `env` gives it (`CLAUDE_CONFIG_DIR`, else
/// `.claude` in the user's folder): `projects/<the folder it ran in, respelt>/<session>.jsonl`. No flag stops it
/// keeping one, since the next turn resumes it. The file is found by its name under any project, so Claude Code's
/// spelling of the folder isn't copied here.
pub fn forget_sessions<'a>(env: &HashMap<String, String>, sessions: impl IntoIterator<Item = &'a str>) {
    let set = |name: &str| env.get(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    let users = if cfg!(windows) { set("USERPROFILE").or_else(|| set("HOME")) } else { set("HOME") };
    let Some(home) = set("CLAUDE_CONFIG_DIR").or_else(|| Some(users.or_else(std::env::home_dir)?.join(".claude"))) else { return };
    let projects: Vec<PathBuf> = std::fs::read_dir(home.join("projects")).into_iter().flatten().flatten().map(|entry| entry.path()).collect();
    for session in sessions.into_iter().filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')) {
        for project in &projects {
            drop(std::fs::remove_file(project.join(format!("{session}.jsonl"))));
        }
    }
}

#[async_trait]
impl Engine for ClaudeCodeEngine {
    fn check_model(&self, model: &str) -> Option<String> {
        check_model(model)
    }

    fn forget(&self, turns: &[Map<String, Value>]) {
        Client::ClaudeCode.forget(&self.setup.base_env(), turns);
    }

    async fn levels(&self, model: &str) -> Option<Levels> {
        let launch = self.setup.launch(Client::ClaudeCode).ok()?;
        let claude = self.setup.program_in(&launch.env)?;
        let listed = models(&claude.display().to_string(), &launch, harness::LIST_WAIT).await.ok()?;
        listed.find(model)?.levels.clone()
    }

    async fn turn(&self, ctx: TurnContext, on_message: OnMessage<'_>) -> Result<Turn, TurnError> {
        let launch = self.setup.launch(Client::ClaudeCode).map_err(error)?;
        let Some(claude) = self.setup.program_in(&launch.env) else {
            return Err(error(format!("no `{}` on PATH: install Claude Code to use this engine", self.setup.program)));
        };
        if ctx.unseen.len() > 1 {
            // The resumed session never saw the failed turn's messages; sending only the new one
            // would give the model a different conversation from the one the chat (and the judge) shows.
            return Err(error("a turn above this one failed or was cut short, so Claude Code's session lacks it; regenerate that turn, or send below the last finished one"));
        }
        let launch = launch.fit().map_err(|why| error(format!("Claude Code can't run here: {why}")))?;
        let prompt = ctx.history.last().map(ChatMessage::text).unwrap_or_default();
        let session = harness::session(&ctx);
        let env = self.environment_from(launch.env, &session)?;
        let lease = self.setup.lend(&ctx, &session).map_err(error)?;

        let cmd = self.command(&ctx);
        let mut reader = StreamReader::new(on_message);
        let client = Run { name: PROGRAM, given: &self.setup.program, program: &claude, args: &cmd[1..], workdir: &launch.workdir, env: &env, prompt, stop: None };
        let exit = harness::run(client, |event| reader.feed(event)).await.map_err(error)?;
        reader.flush();
        let mut meta = Map::new();
        harness::settle(&lease, &mut meta).await;
        let usage = own(&reader.usage, &ctx.meta);
        // Claude Code exits 1 at `--max-turns`, with a result that is no failure of the turn's.
        let capped = reader.stop_reason.as_deref() == Some(LoopEnd::MaxModelCalls.stop_reason());
        if reader.error.is_some() || (!exit.status.success() && !capped) {
            let failed = error(reader.error.take().unwrap_or_else(|| format!("claude exited with {}: {}", exit.code(), exit.detail)));
            return Err(TurnError { usage, ..failed });
        }
        let Some(claude_session) = reader.session.clone() else { return Err(error("claude reported no session id")) };
        let mut ids = Map::from_iter([("claude_session".to_owned(), Value::from(claude_session)), ("mirage_session".to_owned(), Value::from(session))]);
        ids.append(&mut meta);
        if !reader.usage.is_empty() {
            ids.insert(harness::SESSION_USAGE.to_owned(), json!(reader.usage));
        }
        Ok(Turn { messages: reader.messages, stop_reason: reader.stop_reason, meta: ids, usage })
    }
}

struct Pending {
    id: Option<Value>,
    model: Option<String>,
    content: Vec<Content>,
    calls: Vec<ToolCall>,
}

/// Claude Code's `stream-json` events as Inspect messages. Claude Code sends one `assistant` event per content
/// block, all with the message's id, so blocks are gathered and handed on when the next message starts.
pub struct StreamReader<'a> {
    on_message: OnMessage<'a>,
    pub messages: Vec<ChatMessage>,
    pub session: Option<String>,
    pub stop_reason: Option<String>,
    pub error: Option<String>,
    /// The session's counts so far, a resumed session's earlier turns among them.
    pub usage: IndexMap<String, ModelUsage>,
    pending: Option<Pending>,
    names: HashMap<String, String>,
}

fn blocks(content: Option<&Value>) -> VecDeque<Map<String, Value>> {
    match content {
        Some(Value::String(text)) => VecDeque::from([Map::from_iter([("type".to_owned(), Value::from("text")), ("text".to_owned(), Value::from(text.as_str()))])]),
        Some(Value::Array(items)) => items.iter().filter_map(|b| b.as_object().cloned()).collect(),
        _ => VecDeque::new(),
    }
}

fn text_of(content: Option<&Value>) -> String {
    blocks(content).iter().filter(|b| b.get("type").and_then(Value::as_str) == Some("text")).map(|b| b.get("text").and_then(Value::as_str).unwrap_or_default().to_owned()).collect()
}

fn str_of<'v>(map: &'v Map<String, Value>, key: &str) -> Option<&'v str> {
    map.get(key).and_then(Value::as_str)
}

fn truthy<'v>(map: &'v Map<String, Value>, key: &str) -> Option<&'v str> {
    str_of(map, key).filter(|s| !s.is_empty())
}

impl<'a> StreamReader<'a> {
    pub fn new(on_message: OnMessage<'a>) -> Self {
        StreamReader { on_message, messages: Vec::new(), session: None, stop_reason: None, error: None, usage: IndexMap::new(), pending: None, names: HashMap::new() }
    }

    pub fn feed(&mut self, event: &Map<String, Value>) {
        let empty = Map::new();
        let message = event.get("message").and_then(Value::as_object).unwrap_or(&empty);
        match str_of(event, "type") {
            Some("system") if str_of(event, "subtype") == Some("init") => {
                if let Some(s) = truthy(event, "session_id") {
                    self.session = Some(s.to_owned());
                }
            }
            Some("assistant") => self.assistant(message),
            Some("user") => {
                self.flush();
                for block in blocks(message.get("content")) {
                    if str_of(&block, "type") != Some("tool_result") {
                        continue;
                    }
                    let call_id = str_of(&block, "tool_use_id").unwrap_or_default().to_owned();
                    let text = text_of(block.get("content"));
                    let failed = block.get("is_error").is_some_and(|v| v.as_bool() == Some(true));
                    self.emit(ChatMessage::Tool(ToolMessage {
                        id: Some(short_uuid()),
                        content: MessageContent::Text(text.clone()),
                        function: self.names.get(&call_id).cloned(),
                        tool_call_id: Some(call_id),
                        error: failed.then(|| ToolCallError { kind: "unknown".into(), message: text, extra: Map::new() }),
                        ..Default::default()
                    }));
                }
            }
            Some("result") => {
                self.flush();
                if let Some(s) = truthy(event, "session_id") {
                    self.session = Some(s.to_owned());
                }
                self.stop_reason = Some(mirage_model::StopReason::from(str_of(event, "stop_reason").unwrap_or_default()).inspect().to_owned());
                self.usage = used(event);
                if str_of(event, "subtype") == Some("error_max_turns") {
                    self.stop_reason = Some(LoopEnd::MaxModelCalls.stop_reason().to_owned());
                } else if event.get("is_error").is_some_and(|v| v.as_bool() == Some(true)) {
                    self.error = Some(format!("claude: {}", truthy(event, "result").or_else(|| truthy(event, "subtype")).unwrap_or("error")));
                }
            }
            _ => {}
        }
    }

    fn assistant(&mut self, message: &Map<String, Value>) {
        let id = message.get("id").cloned();
        if self.pending.as_ref().is_some_and(|p| p.id != id) {
            self.flush();
        }
        let pending = self.pending.get_or_insert_with(|| Pending { id, model: str_of(message, "model").map(str::to_owned), content: Vec::new(), calls: Vec::new() });
        for block in blocks(message.get("content")) {
            match str_of(&block, "type") {
                Some("text") => {
                    if let Some(text) = truthy(&block, "text") {
                        pending.content.push(Content::Text(ContentText { text: text.to_owned(), ..Default::default() }));
                    }
                }
                Some("thinking") => {
                    let (thinking, signature) = (truthy(&block, "thinking"), truthy(&block, "signature"));
                    // As the API's thinking is recorded (`mirage_eval::convert`): the signature, with the thinking,
                    // a summary, as its summary.
                    if thinking.is_some() || signature.is_some() {
                        pending.content.push(Content::Reasoning(ContentReasoning {
                            reasoning: signature.unwrap_or_default().to_owned(),
                            summary: Some(thinking.unwrap_or_default().to_owned()),
                            redacted: signature.is_some(),
                            ..Default::default()
                        }));
                    }
                }
                Some("redacted_thinking") => {
                    pending.content.push(Content::Reasoning(ContentReasoning { reasoning: str_of(&block, "data").unwrap_or_default().to_owned(), redacted: true, ..Default::default() }));
                }
                Some("tool_use") => {
                    let call_id = str_of(&block, "id").unwrap_or_default().to_owned();
                    let name = str_of(&block, "name").unwrap_or_default().to_owned();
                    self.names.insert(call_id.clone(), name.clone());
                    let arguments = block.get("input").and_then(Value::as_object).cloned().unwrap_or_default();
                    pending.calls.push(ToolCall::new(call_id, name, arguments));
                }
                _ => {}
            }
        }
    }

    pub fn flush(&mut self) {
        let Some(pending) = self.pending.take() else { return };
        if pending.content.is_empty() && pending.calls.is_empty() {
            return;
        }
        let tool_calls = (!pending.calls.is_empty()).then_some(pending.calls);
        self.emit(ChatMessage::Assistant(AssistantMessage { id: Some(short_uuid()), content: MessageContent::Parts(pending.content), tool_calls, model: pending.model, ..Default::default() }));
    }

    fn emit(&mut self, message: ChatMessage) {
        (self.on_message)(message.clone());
        self.messages.push(message);
    }
}
