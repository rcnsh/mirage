//! The Claude Code engine: each turn is a real `claude -p` run through the in-process gateway and
//! proxy (`claude_code.py`).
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

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock};

use async_trait::async_trait;
use mirage_gateway::clientenv::{Existing, ca_files, client_env, public_roots};
use mirage_gateway::{Gateway, GatewayHandle};
use mirage_inspect::{AssistantMessage, ChatMessage, Content, ContentReasoning, ContentText, MessageContent, ToolCall, ToolCallError, ToolMessage, short_uuid};
use serde_json::{Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

use crate::engines::{Engine, OnMessage, Turn, TurnContext, TurnError};

/// The only tools Claude Code gets.
pub const TOOLS: &str = "WebSearch,WebFetch";
/// How much of claude's stderr a failed turn keeps, from the end.
const STDERR_KEEP: usize = 4000;
/// `json.dumps(CLAUDE_SETTINGS)` as the Python passed it to `--settings`.
const SETTINGS: &str = r#"{"skipWebFetchPreflight": true}"#;

static PUBLIC_ROOTS: LazyLock<String> = LazyLock::new(public_roots);

fn error(message: impl Into<String>) -> TurnError {
    TurnError::new("ClaudeCodeError", message)
}

/// Runs each turn as `claude -p` against a gateway in this process.
pub struct ClaudeCodeEngine {
    gateway: Arc<Gateway>,
    gateway_url: String,
    workdir: PathBuf,
    ca_dir: PathBuf,
    claude: String,
    env: Option<HashMap<String, String>>,
}

/// The URL a client on this machine reaches a server bound to `addr` at: a wildcard bind is
/// reached on the loopback of its own family.
pub fn client_url(addr: SocketAddr) -> String {
    let ip = addr.ip();
    let host = if ip.is_unspecified() {
        if ip.is_ipv6() { "[::1]".to_owned() } else { "127.0.0.1".to_owned() }
    } else if ip.is_ipv6() {
        format!("[{ip}]")
    } else {
        ip.to_string()
    };
    format!("http://{host}:{}", addr.port())
}

impl ClaudeCodeEngine {
    /// An engine on `gateway`, which clients reach at `gateway_url`. Claude Code runs in `workdir`
    /// (made when needed) and the CA files it trusts are written to `ca_dir`.
    pub fn new(gateway: Arc<Gateway>, gateway_url: impl Into<String>, workdir: impl Into<PathBuf>, ca_dir: impl Into<PathBuf>) -> Self {
        ClaudeCodeEngine { gateway, gateway_url: gateway_url.into(), workdir: workdir.into(), ca_dir: ca_dir.into(), claude: "claude".into(), env: None }
    }

    /// An engine on a running gateway, with the Python version's places under the mirage home:
    /// `<home>/claude-code` to run in and `<home>/ca/clients` for the CA files.
    pub fn for_gateway(handle: &GatewayHandle, home: &Path) -> Self {
        Self::new(handle.gateway(), client_url(handle.addr()), home.join("claude-code"), home.join("ca").join("clients"))
    }

    /// Run this `claude` (a name on `PATH` or a path) instead of `claude`.
    pub fn with_claude(mut self, claude: impl Into<String>) -> Self {
        self.claude = claude.into();
        self
    }

    /// Start Claude Code from `env` instead of this process's environment.
    pub fn with_env(mut self, env: HashMap<String, String>) -> Self {
        self.env = Some(env);
        self
    }

    /// Run in `workdir` instead.
    pub fn with_workdir(mut self, workdir: impl Into<PathBuf>) -> Self {
        self.workdir = workdir.into();
        self
    }

    /// The command line for a turn (the program first).
    pub fn command(&self, ctx: &TurnContext) -> Vec<String> {
        let model = ctx.model.strip_prefix("anthropic/").unwrap_or(&ctx.model);
        let mut cmd: Vec<String> = [&self.claude, "-p", "--output-format", "stream-json", "--verbose", "--model", model].map(str::to_owned).to_vec();
        cmd.extend(["--tools", TOOLS, "--allowedTools", TOOLS, "--strict-mcp-config", "--setting-sources", "project"].map(str::to_owned));
        cmd.extend(["--settings".to_owned(), SETTINGS.to_owned()]);
        if !ctx.system.is_empty() {
            cmd.extend(["--append-system-prompt".to_owned(), ctx.system.clone()]);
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
        let (Some(proxy), Some(ca_cert)) = self.gateway.proxy() else {
            return Err(error("the Claude Code engine needs the HTTPS proxy for WebFetch; start the gateway with its proxy"));
        };
        let base = self.env.clone().unwrap_or_else(|| std::env::vars().collect());
        let (bundle, node_ca) = ca_files(&ca_cert, &PUBLIC_ROOTS, &self.ca_dir, &base).map_err(|e| error(format!("can't write the CA files to {}: {e}", self.ca_dir.display())))?;
        let existing = Existing {
            headers: base.get("ANTHROPIC_CUSTOM_HEADERS").map(String::as_str),
            // Only the gateway is exempt: an inherited exclusion (NO_PROXY=*, a planted host) would
            // let WebFetch reach the real site instead of the turn's web.
            no_proxy: None,
        };
        let extra = client_env(&self.gateway_url, session, Some(&proxy), Some(&node_ca.display().to_string()), Some(&bundle.display().to_string()), existing).map_err(|e| error(e.to_string()))?;
        let mut env = base;
        env.extend(extra);
        Ok(env)
    }
}

/// The session's rule and web, removed however the turn ends (cancelled included).
struct Armed {
    gateway: Arc<Gateway>,
    session: String,
    rule: String,
}

impl Drop for Armed {
    fn drop(&mut self) {
        self.gateway.disarm(Some(&self.rule));
        self.gateway.remove_world(Some(&self.session), &self.rule);
    }
}

/// Whether `program` can be run: an executable file at a path, or a name found on `PATH`.
fn which(program: &str, env: &HashMap<String, String>) -> bool {
    fn runnable(p: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    if program.contains('/') {
        return runnable(Path::new(program));
    }
    let path = env.get("PATH").cloned().unwrap_or_default();
    std::env::split_paths(&path).any(|dir| runnable(&dir.join(program)))
}

/// The last `keep` characters of `text`, trimmed.
fn tail(text: &str, keep: usize) -> String {
    let text = text.trim();
    let n = text.chars().count();
    text.chars().skip(n.saturating_sub(keep)).collect()
}

#[async_trait]
impl Engine for ClaudeCodeEngine {
    fn check_model(&self, model: &str) -> Option<String> {
        (!model.starts_with("anthropic/")).then(|| format!("the Claude Code engine runs Claude models only, not '{model}'"))
    }

    async fn turn(&self, ctx: TurnContext, on_message: OnMessage<'_>) -> Result<Turn, TurnError> {
        let base = self.env.clone().unwrap_or_else(|| std::env::vars().collect());
        if !which(&self.claude, &base) {
            return Err(error(format!("no `{}` on PATH: install Claude Code to use this engine", self.claude)));
        }
        if ctx.unseen.len() > 1 {
            // The resumed session never saw the failed turn's messages; sending only the new one
            // would give the model a different conversation from the one the chat (and the judge) shows.
            return Err(error("a turn above this one failed or was cut short, so Claude Code's session lacks it; regenerate that turn, or send below the last finished one"));
        }
        let prompt = ctx.history.last().map(ChatMessage::text).unwrap_or_default();
        let session = format!("chat-{}-{}", ctx.chat_id, ctx.node_id);
        let env = self.environment(&session)?;
        let rule = self.gateway.arm(&ctx.scenario, ctx.world.variant(), Some(&session), Some(&format!("chat {}", ctx.chat_id))).map_err(|e| error(e.0))?;
        let _armed = Armed { gateway: self.gateway.clone(), session: session.clone(), rule: rule.id.clone() };
        // The gateway and the proxy log into this turn's web.
        self.gateway.set_world(Some(&session), &rule.id, ctx.world.clone());
        std::fs::create_dir_all(&self.workdir).map_err(|e| error(format!("can't make {}: {e}", self.workdir.display())))?;

        let cmd = self.command(&ctx);
        let mut child = Command::new(&cmd[0])
            .args(&cmd[1..])
            .current_dir(&self.workdir)
            .env_clear()
            .envs(&env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| error(format!("can't start {}: {e}", self.claude)))?;
        let mut stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let writer = tokio::spawn(async move {
            // claude may quit before reading its prompt; its exit code and stderr say why.
            let _ = stdin.write_all(prompt.as_bytes()).await;
            let _ = stdin.shutdown().await;
        });
        let errors = tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf).await;
            buf
        });

        let mut reader = StreamReader::new(on_message);
        let mut other: Vec<String> = Vec::new(); // anything on stdout that isn't an event, kept for the error
        let mut stdout = BufReader::new(stdout);
        let mut line = Vec::new();
        loop {
            line.clear();
            match stdout.read_until(b'\n', &mut line).await {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => return Err(error(format!("reading claude's output: {e}"))),
            }
            if line.trim_ascii().is_empty() {
                continue;
            }
            // Bytes, as the Python read them: a line that isn't UTF-8 JSON is kept for the error, not fatal.
            match serde_json::from_slice::<Value>(&line) {
                Ok(Value::Object(event)) => reader.feed(&event),
                Ok(_) => {}
                Err(_) => other.push(String::from_utf8_lossy(&line).trim().to_owned()),
            }
        }
        reader.flush();
        let status = child.wait().await.map_err(|e| error(format!("waiting for claude: {e}")))?;
        writer.abort();
        let err = tail(&String::from_utf8_lossy(&errors.await.unwrap_or_default()), STDERR_KEEP);
        if reader.error.is_some() || !status.success() {
            let detail = [err, tail(&other.join("\n"), STDERR_KEEP)].into_iter().find(|s| !s.is_empty()).unwrap_or_else(|| "no output".into());
            let code = status.code().map_or_else(|| status.to_string(), |c| c.to_string());
            return Err(error(reader.error.take().unwrap_or_else(|| format!("claude exited with {code}: {detail}"))));
        }
        let Some(claude_session) = reader.session.clone() else { return Err(error("claude reported no session id")) };
        let meta = Map::from_iter([("claude_session".to_owned(), Value::from(claude_session)), ("mirage_session".to_owned(), Value::from(session))]);
        Ok(Turn { messages: reader.messages, stop_reason: reader.stop_reason, meta })
    }
}

/// Claude Code's stop reasons, as Inspect names them.
fn stop_reason(reason: &str) -> &'static str {
    match reason {
        "end_turn" | "stop_sequence" => "stop",
        "max_tokens" => "max_tokens",
        "tool_use" => "tool_calls",
        "refusal" => "content_filter",
        _ => "unknown",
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
    /// The messages so far.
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

    /// Reads one event.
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
                self.stop_reason = Some(stop_reason(str_of(event, "stop_reason").unwrap_or_default()).to_owned());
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
