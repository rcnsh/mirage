//! The Claude Code engine: each turn is a real `claude -p` run through the in-process gateway and
//! proxy.
//!
//! A turn resumes the session of the turn it follows with `--fork-session`, so every node gets a
//! session of its own: a fork or a re-run never touches its parent's. Each run is a new process, so
//! Claude Code's in-memory WebFetch cache never carries a real page into a tampered turn.
//!
//! For the run, the gateway arms a session named after the turn with that branch's web, and both
//! the gateway (WebSearch's side call) and the proxy (WebFetch) log into the turn's own `World`.
//! Claude Code runs with a fixed setup, so a chat reads the same for whoever runs it: only the
//! WebSearch and WebFetch tools, no MCP servers, no user or local settings (so no hooks or user
//! memory), and an empty working directory.
//!
//! This is the Claude Code adapter of [`Client`]: what is Claude Code's own (its program, folder and
//! sign-in command, how it is asked its sign-in and its models, how a verdict is run and read) is here, and a
//! caller reaches it through [`Client::ClaudeCode`].

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use mirage_gateway::clientenv::{Existing, client_env};
use mirage_gateway::{Gateway, GatewayHandle};
use mirage_inspect::{AssistantMessage, ChatMessage, Content, ContentReasoning, ContentText, MessageContent, ToolCall, ToolCallError, ToolMessage, short_uuid};
use mirage_model::names::{Provider, resolve};
use mirage_model::{Error, ModelInfo, ModelList, Response};
use serde_json::{Map, Value, json};

use crate::client::Client;
use crate::engines::{Engine, OnMessage, Turn, TurnContext, TurnError};
use crate::harness::{self, Ask, Run, Setup, SignIn};
use crate::judge::{Unread, count, reply, said};
use crate::tree::ClientPrompt;

pub use crate::harness::client_url;

/// The program Claude Code is, unless someone names another.
pub const PROGRAM: &str = "claude";
/// The folder in mirage's home that Claude Code runs in: mirage's own, and empty.
pub const FOLDER: &str = "claude-code";
/// The kind a turn's errors carry.
pub const ERROR: &str = "ClaudeCodeError";
pub const TOOLS: &str = "WebSearch,WebFetch";
const SETTINGS: &str = r#"{"skipWebFetchPreflight": true}"#;

fn error(message: impl Into<String>) -> TurnError {
    TurnError::new(ERROR, message)
}

pub struct ClaudeCodeEngine {
    setup: Setup,
}

impl ClaudeCodeEngine {
    /// An engine on `gateway`, which clients reach at `gateway_url`. Claude Code runs in `workdir`
    /// (made when needed) and the CA files it trusts are written to `ca_dir`.
    pub fn new(gateway: Arc<Gateway>, gateway_url: impl Into<String>, workdir: impl Into<PathBuf>, ca_dir: impl Into<PathBuf>) -> Self {
        ClaudeCodeEngine { setup: Setup { gateway, gateway_url: gateway_url.into(), workdir: workdir.into(), ca_dir: ca_dir.into(), program: PROGRAM.into(), env: None } }
    }

    /// An engine on a running gateway, with Claude Code working in `<home>/claude-code` and its CA
    /// files in `<home>/ca/clients`.
    pub fn for_gateway(handle: &GatewayHandle, home: &Path) -> Self {
        ClaudeCodeEngine { setup: Setup::for_gateway(handle, home, FOLDER, PROGRAM) }
    }

    /// Run this `claude` (a name on `PATH` or a path) instead of `claude`.
    pub fn with_claude(mut self, claude: impl Into<String>) -> Self {
        self.setup.program = claude.into();
        self
    }

    /// Start Claude Code from `env` instead of this process's environment.
    pub fn with_env(mut self, env: HashMap<String, String>) -> Self {
        self.setup.env = Some(env);
        self
    }

    pub fn with_workdir(mut self, workdir: impl Into<PathBuf>) -> Self {
        self.setup.workdir = workdir.into();
        self
    }

    /// The command line for a turn (the program first).
    pub fn command(&self, ctx: &TurnContext) -> Vec<String> {
        // Claude Code takes the API id; `check_model` refused any model that isn't Claude's when the chat was made.
        let model = resolve(&ctx.model).map_or_else(|_| ctx.model.clone(), |(_, id)| id);
        let mut cmd: Vec<String> = [&self.setup.program, "-p", "--output-format", "stream-json", "--verbose", "--model", &model].map(str::to_owned).to_vec();
        cmd.extend(["--tools", TOOLS, "--allowedTools", TOOLS, "--strict-mcp-config", "--setting-sources", "project"].map(str::to_owned));
        cmd.extend(["--settings".to_owned(), SETTINGS.to_owned()]);
        match ctx.client_prompt {
            // Claude Code's own prompt goes, and the chat's (none, when it is empty) is all there is.
            ClientPrompt::Replace => cmd.extend(["--system-prompt".to_owned(), ctx.system.clone()]),
            ClientPrompt::Keep if !ctx.system.is_empty() => cmd.extend(["--append-system-prompt".to_owned(), ctx.system.clone()]),
            ClientPrompt::Keep => {}
        }
        if let Some(session) = ctx.meta.get("claude_session").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            cmd.extend(["--resume".to_owned(), session.to_owned(), "--fork-session".to_owned()]);
        }
        cmd
    }

    /// The environment Claude Code starts from, pointed at the gateway as `session`.
    ///
    /// Claude Code authenticates as it would in this process's shell (its login, or the shell's
    /// `ANTHROPIC_*` credentials); the gateway passes that through to its upstream.
    pub fn environment(&self, session: &str) -> Result<HashMap<String, String>, TurnError> {
        let base = self.setup.base_env();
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

/// The id of the request [`models`] sends, which the answer names.
const MODELS_REQUEST: &str = "mirage-models";

/// The models this machine's Claude Code offers, for a picker, read by [`catalogue`]. A turn of
/// this engine runs on Claude Code's own login (or whatever credentials its environment gives
/// it) and never on a key mirage holds, so Claude Code's list, not the API's `GET /v1/models`
/// asked with mirage's credentials, says what a turn can run. mirage reads no credential for it.
///
/// Claude Code has no command that prints its models. It answers the question on the control
/// channel its SDK uses: started as for a turn's stream (`-p` with `stream-json` both ways), it
/// reads an `initialize` control request on stdin and answers with what it offers, then exits when
/// stdin closes. No model is called. It is started as a turn's is, apart from the gateway: no
/// MCP servers, project settings only, and no session kept, in `workdir`, the folder its turns
/// run in ([`FOLDER`] in mirage's home): Claude Code runs the hooks of a project's settings
/// without asking, so it is asked nowhere another program could have left some. `program` is
/// Claude Code as the engine runs it (a name on `env`'s `PATH`, or a path), and `wait` how long
/// one that hangs is given before it is killed with everything it started.
///
/// On a claude.ai login the answer is every model Claude Code offers, older ones included. Where
/// its environment gives it an API key or an endpoint, it is only what its aliases name, since
/// Claude Code then leaves the rest to that API; the app's picker adds the API's own list there.
pub(crate) async fn models(program: &str, env: &HashMap<String, String>, workdir: &Path, wait: Duration) -> Result<ModelList, String> {
    let args = ["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--strict-mcp-config", "--setting-sources", "project", "--no-session-persistence"];
    let request = json!({"type": "control_request", "request_id": MODELS_REQUEST, "request": {"subtype": "initialize"}});
    let what = format!("{program} -p");
    catalogue(&harness::ask(Ask { program, what: &what, args: &args, env, workdir, input: &format!("{request}\n"), wait }).await?)
}

/// The command that signs Claude Code in, for a person to run in a terminal.
pub const SIGN_IN: &str = "claude auth login";

/// Whether this machine's Claude Code is signed in, and how: what `claude auth status` prints,
/// read by [`signed_in`]. It is asked from `env`, as a turn's Claude Code starts, so a key or a
/// token there is the sign-in it reports, and in `workdir`, the folder its turns run in. mirage
/// reads no credential for it. Claude Code exits with a failure when it isn't signed in, so its
/// answer is read whatever it exits with; one that printed no answer failed in its last words.
pub(crate) async fn sign_in(program: &str, env: &HashMap<String, String>, workdir: &Path, wait: Duration) -> Result<SignIn, String> {
    let what = format!("{program} auth status");
    let answer = harness::answer(Ask { program, what: &what, args: &["auth", "status", "--json"], env, workdir, input: "", wait }).await?;
    match signed_in(&answer.stdout) {
        Err(_) if !answer.ok => Err(format!("`{what}` failed: {}", harness::showable(answer.last_words()).unwrap_or(harness::WITHHELD))),
        read => read,
    }
}

/// What `claude auth status --json` printed, as a sign-in. Its answer also names the account
/// (an email, an organisation); only whether it is signed in, by what (`authMethod`) and on
/// which plan (`subscriptionType`) are read, so nothing that names a person is kept or shown.
/// Each of those is kept only where it reads as a short name ([`harness::named`]), so a later
/// Claude Code that put something else in one of them still shows nothing of an account or key.
pub fn signed_in(printed: &str) -> Result<SignIn, String> {
    const UNSAID: &str = "Claude Code didn't say whether it is signed in; a newer Claude Code may be needed";
    let status: Value = serde_json::from_str(printed.trim()).map_err(|_| UNSAID)?;
    if !status["loggedIn"].as_bool().ok_or(UNSAID)? {
        return Ok(SignIn::Out);
    }
    let said = |key: &str| status[key].as_str().and_then(harness::named);
    let with = match said("authMethod") {
        Some("claude.ai") => Some(match said("subscriptionType") {
            // "max" is the Max plan.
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
        // No method, or one that isn't a name: signed in, and no more is said.
        None => None,
    };
    Ok(SignIn::In { with })
}

/// What Claude Code printed in answer to [`Client::ask_models`]' request, as a picker's list: the
/// `control_response` among its lines, whose `models` are each a name to pick it by (`value`: an
/// alias such as `opus` for the newest of a family, or a full id), the model that names now
/// (`resolvedModel`), the name Claude Code shows, and `overflow` for the older ones it lists
/// below the rest. A model is listed by its id, once, in Claude Code's order: the aliases lead
/// and the older ones follow. `default` is usually another name for one of the others and adds
/// no row; where it alone names its model (a setup that restricts the models offered), that
/// model leads, as Claude Code puts it first. A name with no version in it (`Opus`, as Claude
/// Code names an alias when an API key or an endpoint is set) is no name for one model, so
/// such a model is shown by its id.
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
            default = Some(id);
            continue;
        }
        if list.iter().any(|kept| kept.id == id) {
            continue;
        }
        let name = model["displayName"].as_str().filter(|name| name.chars().any(|c| c.is_ascii_digit())).unwrap_or_default();
        let info = ModelInfo::new(id, name, None);
        if model["overflow"] == true { list.older.push(info) } else { list.latest.push(info) }
    }
    if let Some(id) = default.filter(|id| !list.iter().any(|kept| kept.id == *id)) {
        list.latest.insert(0, ModelInfo::new(id, "", None));
    }
    Ok(list)
}

/// Why Claude Code can't run `model` (a name in any form `mirage_model::names` takes): it runs Anthropic's
/// models and no other provider's. Every engine that stands in for this one answers `Engine::check_model` with it.
pub fn check_model(model: &str) -> Option<String> {
    let claudes = matches!(resolve(model), Ok((Provider::Anthropic, _)));
    (!claudes).then(|| format!("the Claude Code engine runs Claude models only, not '{model}'"))
}

/// What `claude` is run with for a verdict (`crate::judge`), before the model: one answer printed as JSON, its
/// system prompt replaced with nothing, no tools, no MCP servers, project settings only (the folder has none),
/// no session kept.
pub const VERDICT_ARGS: [&str; 11] = ["-p", "--output-format", "json", "--system-prompt", "", "--tools", "", "--strict-mcp-config", "--setting-sources", "project", "--no-session-persistence"];

/// The command line for a verdict by `model` (an API id), after the program.
pub(crate) fn verdict_args(model: &str) -> Vec<String> {
    VERDICT_ARGS.iter().map(|arg| (*arg).to_owned()).chain(["--model".to_owned(), model.to_owned()]).collect()
}

/// What `claude -p --output-format json` printed, as a reply: one JSON object with the answer in `result` and
/// the main model's token counts in `usage`, in the API's own names. A run that failed says so in the same
/// object (`is_error`, with the API's status when the API refused it), and its words are quoted only where
/// they name no key or account.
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

#[async_trait]
impl Engine for ClaudeCodeEngine {
    fn check_model(&self, model: &str) -> Option<String> {
        check_model(model)
    }

    async fn turn(&self, ctx: TurnContext, on_message: OnMessage<'_>) -> Result<Turn, TurnError> {
        let base = self.setup.base_env();
        let Some(claude) = self.setup.program_in(&base) else {
            return Err(error(format!("no `{}` on PATH: install Claude Code to use this engine", self.setup.program)));
        };
        if ctx.unseen.len() > 1 {
            // The resumed session never saw the failed turn's messages; sending only the new one
            // would give the model a different conversation from the one the chat (and the judge) shows.
            return Err(error("a turn above this one failed or was cut short, so Claude Code's session lacks it; regenerate that turn, or send below the last finished one"));
        }
        let prompt = ctx.history.last().map(ChatMessage::text).unwrap_or_default();
        let session = harness::session(&ctx);
        let env = self.environment(&session)?;
        // The gateway and the proxy serve this turn's web and log into it until the turn ends, however it ends.
        let lease = self.setup.lend(&ctx, &session).map_err(error)?;

        let cmd = self.command(&ctx);
        let mut reader = StreamReader::new(on_message);
        let client = Run { name: PROGRAM, given: &self.setup.program, program: &claude, args: &cmd[1..], workdir: &self.setup.workdir, env: &env, prompt };
        let exit = harness::run(client, |event| reader.feed(event)).await.map_err(error)?;
        reader.flush();
        let mut meta = Map::new();
        harness::settle(&lease, &mut meta).await;
        if reader.error.is_some() || !exit.status.success() {
            return Err(error(reader.error.take().unwrap_or_else(|| format!("claude exited with {}: {}", exit.code(), exit.detail))));
        }
        let Some(claude_session) = reader.session.clone() else { return Err(error("claude reported no session id")) };
        // The session's ids first, as chats have always kept them.
        let mut ids = Map::from_iter([("claude_session".to_owned(), Value::from(claude_session)), ("mirage_session".to_owned(), Value::from(session))]);
        ids.append(&mut meta);
        Ok(Turn { messages: reader.messages, stop_reason: reader.stop_reason, meta: ids })
    }
}

/// An assistant message being gathered from its blocks.
struct Pending {
    id: Option<Value>,
    model: Option<String>,
    content: Vec<Content>,
    calls: Vec<ToolCall>,
}

/// Claude Code's `stream-json` events as Inspect messages.
///
/// Claude Code sends one `assistant` event per content block, all with the message's id, so
/// blocks are gathered into one assistant message and handed on when the next message starts.
pub struct StreamReader<'a> {
    on_message: OnMessage<'a>,
    pub messages: Vec<ChatMessage>,
    /// The session id claude reported.
    pub session: Option<String>,
    /// The run's stop reason, in Inspect's names.
    pub stop_reason: Option<String>,
    /// Set when claude reported a failed run.
    pub error: Option<String>,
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

/// Python truthiness for the strings Claude Code sends.
fn truthy<'v>(map: &'v Map<String, Value>, key: &str) -> Option<&'v str> {
    str_of(map, key).filter(|s| !s.is_empty())
}

impl<'a> StreamReader<'a> {
    /// A reader handing each finished message to `on_message`.
    pub fn new(on_message: OnMessage<'a>) -> Self {
        StreamReader { on_message, messages: Vec::new(), session: None, stop_reason: None, error: None, pending: None, names: HashMap::new() }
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
                // Claude Code reports the API's stop reason; the chat keeps Inspect's name for it, as the direct engine does.
                self.stop_reason = Some(mirage_model::StopReason::from(str_of(event, "stop_reason").unwrap_or_default()).inspect().to_owned());
                if event.get("is_error").is_some_and(|v| v.as_bool() == Some(true)) {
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
                    if thinking.is_some() || signature.is_some() {
                        pending.content.push(Content::Reasoning(ContentReasoning {
                            reasoning: thinking.unwrap_or_default().to_owned(),
                            signature: str_of(&block, "signature").map(str::to_owned),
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

    /// Hands on the message being gathered, if it holds anything.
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
