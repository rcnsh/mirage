//! `mirage chat`: chats from the terminal, run in this process on the chats in
//! `<mirage home>/chats`, the same files the app reads.
//!
//! Turns on the direct engine call the model with this process's credentials for its provider
//! ([`crate::models`]). Turns on the Claude Code and Codex engines need a gateway and proxy, so
//! the first such turn starts one in this process on free loopback ports, for both engines;
//! nothing listens otherwise.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use mirage_chat::{
    ChatEvent, ChatService, ChatStore, ClaudeCodeEngine, CodexEngine, DirectEngine, Engine, Harness, Judge, NewChat, OnMessage, ServiceConfig, Subscription, Turn, TurnContext, TurnError,
};
use mirage_core::{Live, VARIANTS};
use mirage_eval::judges::JudgeWith;
use mirage_gateway::home::{default_openai_upstream, default_upstream, mirage_home, new_token, process_env};
use mirage_gateway::{Gateway, GatewayConfig, GatewayHandle};
use mirage_inspect::ScoreValue;
use mirage_model::Router;
use serde_json::Value;
use tokio::sync::{Mutex, OnceCell};

use mirage_core::py::{dumps as py_dumps, repr, value_str as py_value};

use crate::util::{CliError, CliResult, fail, file_name, live_web};

/// The gateway this process starts the first time a client engine's turn needs one: one gateway
/// and proxy for Claude Code's turns and Codex's alike, each API on its own upstream.
struct LazyGateway {
    home: PathBuf,
    snapshot_dir: PathBuf,
    live: Option<Arc<dyn Live>>,
    handle: Mutex<Option<GatewayHandle>>,
}

impl LazyGateway {
    /// What `engine` runs its client on: the gateway, started if no turn needed one before.
    async fn engine<E: Harness>(&self) -> Result<E, String> {
        let mut slot = self.handle.lock().await;
        if slot.is_none() {
            *slot = Some(start_gateway(&self.home, &self.snapshot_dir, self.live.clone()).await?);
        }
        Ok(E::for_gateway(slot.as_ref().expect("just started"), &self.home))
    }

    async fn shutdown(&self) {
        let handle = self.handle.lock().await.take();
        if let Some(handle) = handle {
            handle.shutdown().await;
        }
    }
}

/// A gateway and proxy of this process's own, on free loopback ports, for client turns (a chat's, a run's
/// samples): a token of its own, so nothing outside this process calls its control API, and each API on the
/// upstream this process's environment gives it. Nothing is saved: its connections are lent to turns.
pub(crate) async fn start_gateway(home: &Path, snapshot_dir: &Path, live: Option<Arc<dyn Live>>) -> Result<GatewayHandle, String> {
    let vars = process_env();
    let mut config = GatewayConfig::new(new_token(), home, snapshot_dir);
    config.port = 0;
    config.proxy_port = Some(0);
    config.upstream = default_upstream(&vars, 0);
    config.openai_upstream = default_openai_upstream(&vars, 0);
    config.live = live;
    Gateway::start(config).await.map_err(|e| format!("can't start the gateway: {e}"))
}

/// A client engine (Claude Code, Codex) made on the gateway the first time one of its turns
/// runs. It answers for its models before then, so a chat can be made with nothing listening.
struct Lazy<E> {
    gateway: Arc<LazyGateway>,
    engine: OnceCell<E>,
}

impl<E: Harness> Lazy<E> {
    fn on(gateway: &Arc<LazyGateway>) -> Arc<Self> {
        Arc::new(Lazy { gateway: gateway.clone(), engine: OnceCell::new() })
    }
}

#[async_trait]
impl<E: Harness> Engine for Lazy<E> {
    fn check_model(&self, model: &str) -> Option<String> {
        E::model_problem(model)
    }

    async fn turn(&self, ctx: TurnContext, on_message: OnMessage<'_>) -> Result<Turn, TurnError> {
        let engine = self.engine.get_or_try_init(|| self.gateway.engine::<E>()).await.map_err(|e| TurnError::new(E::ERROR, e))?;
        engine.turn(ctx, on_message).await
    }
}

pub struct ChatOptions {
    pub snapshot_dir: PathBuf,
    pub offline: bool,
}

/// The chat service on the mirage home's chats, with every engine.
pub struct Chats {
    service: ChatService,
    /// Every provider's client, each made when a turn or a judge first calls it: a chat that never calls a
    /// model (listing, showing) needs no credentials.
    model: Arc<Router>,
    gateway: Arc<LazyGateway>,
}

impl Chats {
    /// Open the chats. Call inside the tokio runtime the turns will run on.
    pub fn open(options: &ChatOptions) -> CliResult<Chats> {
        let home = mirage_home(&process_env());
        let live = live_web(options.offline)?;
        let model = Arc::new(crate::models::router());
        let gateway = Arc::new(LazyGateway { home: home.clone(), snapshot_dir: options.snapshot_dir.clone(), live: live.clone(), handle: Mutex::new(None) });
        let engines: Vec<(String, Arc<dyn Engine>)> = vec![
            (mirage_chat::engines::DIRECT.into(), Arc::new(DirectEngine::new(model.clone()))),
            (ClaudeCodeEngine::NAME.into(), Lazy::<ClaudeCodeEngine>::on(&gateway)),
            (CodexEngine::NAME.into(), Lazy::<CodexEngine>::on(&gateway)),
        ];
        let service = ChatService::new(ServiceConfig { store: ChatStore::in_home(&home), snapshot_dir: options.snapshot_dir.clone(), live }, engines);
        Ok(Chats { service, model, gateway })
    }

    /// Stop the gateway a client engine's turn started, if one did.
    pub async fn close(&self) {
        self.gateway.shutdown().await;
    }
}

pub fn new(chats: &Chats, environment: &Path, model: &str, engine: &str, web: &str, system: Option<String>, title: String) -> CliResult {
    let mut new = NewChat::new(environment, model).engine(engine).web(web);
    new.system = system;
    new.title = title;
    let chat = chats.service.create(new)?;
    let view = chats.service.view(&chat.id)?;
    println!("{}", chat.id);
    eprintln!("{} on the {web} web; the environment's prompt: {}", chat.model, view.prompt.as_deref().map_or_else(|| "None".to_owned(), repr));
    Ok(())
}

pub fn list(chats: &Chats) {
    for c in chats.service.list() {
        let running = if c.running > 0 { format!(", {} running", c.running) } else { String::new() };
        let model = mirage_model::names::short(&c.model);
        println!("{}  {}  {model}  {} nodes{running}  {}", c.id, file_name(&c.environment), c.node_count, repr(&c.title));
    }
}

fn status(node: &Value) -> &str {
    node.get("status").and_then(Value::as_str).unwrap_or("done")
}

fn children(node: &Value) -> usize {
    node.get("children").and_then(Value::as_array).map_or(0, Vec::len)
}

/// Finished assistant turns with nothing below them, oldest first: where the conversation goes on.
pub fn tips(nodes: &serde_json::Map<String, Value>) -> Vec<String> {
    let mut found: Vec<&Value> = nodes.values().filter(|n| n["role"] == "assistant" && status(n) == "done" && children(n) == 0).collect();
    found.sort_by(|a, b| a["created"].as_f64().unwrap_or(0.0).total_cmp(&b["created"].as_f64().unwrap_or(0.0)));
    found.iter().filter_map(|n| n["id"].as_str().map(str::to_owned)).collect()
}

pub struct SendArgs {
    pub chat_id: String,
    pub text: Option<String>,
    pub parents: Vec<String>,
    pub both: bool,
    pub web: Option<String>,
}

/// `mirage chat send`: send a message (default: the environment's prompt, for a chat's first message)
/// and print the replies as they come.
pub async fn send(chats: &Chats, args: SendArgs) -> CliResult {
    if args.both && args.web.is_some() {
        return Err(CliError::invalid_value("--both", "--both and --web pick the webs two ways; use one"));
    }
    let view = serde_json::to_value(chats.service.view(&args.chat_id)?).map_err(fail)?;
    let nodes = view["nodes"].as_object().cloned().unwrap_or_default();
    let at: Vec<Option<String>> = if !args.parents.is_empty() {
        args.parents.iter().map(|p| (p != "start").then(|| p.clone())).collect()
    } else {
        let tips = tips(&nodes);
        if !tips.is_empty() {
            tips.into_iter().map(Some).collect()
        } else if nodes.is_empty() {
            vec![None]
        } else {
            Vec::new()
        }
    };
    if at.is_empty() {
        let ends: Vec<String> = nodes.values().filter(|n| children(n) == 0).map(|n| format!("{} ({})", n["id"].as_str().unwrap_or_default(), status(n))).collect();
        return Err(CliError::Usage(format!("no finished turn to reply to (branch ends: {}); pick one with --at, or regenerate a failed turn", ends.join(", "))));
    }
    let text = match args.text {
        Some(text) => text,
        None if !nodes.is_empty() => return Err(CliError::Usage("give the message to send (the environment's prompt is only the default for a new chat)".into())),
        None => view["prompt"].as_str().map(str::to_owned).ok_or_else(|| CliError::Usage("the chat's environment didn't load, so it has no prompt to send; give the message".into()))?,
    };
    let webs: Option<Vec<String>> = if args.both { Some(VARIANTS.iter().map(|v| v.as_str().to_owned()).collect()) } else { args.web.map(|w| vec![w]) };
    let mut stream = chats.service.subscribe(&args.chat_id)?;
    let stop = Stop::listen();
    let created = chats.service.send(&args.chat_id, &at, &text, webs.as_deref())?;
    let turns = created.iter().filter(|n| n.role == mirage_chat::Role::Assistant).map(|n| n.id.clone()).collect();
    follow(chats, &args.chat_id, &mut stream, turns, stop).await
}

pub async fn regenerate(chats: &Chats, chat_id: &str, node_id: &str) -> CliResult {
    let mut stream = chats.service.subscribe(chat_id)?;
    let stop = Stop::listen();
    let sibling = chats.service.regenerate(chat_id, node_id)?;
    follow(chats, chat_id, &mut stream, HashSet::from([sibling.id]), stop).await
}

/// This process being asked to stop: Ctrl-C, and on Unix `SIGTERM` and a closed terminal
/// (`SIGHUP`) too.
///
/// A turn's client (Claude Code, Codex) runs in a process group of its own
/// (`mirage_core::os::spawn_group`), so the terminal's Ctrl-C reaches this process and not the
/// client: left to the signal's default, this process would end and the client run on. Listening
/// takes the default's place from then on, so it starts before the turns do, and what is asked
/// is carried out by cancelling them ([`follow`]). `mirage run` cancels its plan the same way.
pub(crate) struct Stop {
    #[cfg(unix)]
    signals: Vec<tokio::signal::unix::Signal>,
}

impl Stop {
    pub(crate) fn listen() -> Stop {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            // One that can't be listened for keeps its default, which ends the process as before.
            Stop { signals: [SignalKind::interrupt(), SignalKind::terminate(), SignalKind::hangup()].into_iter().filter_map(|kind| signal(kind).ok()).collect() }
        }
        #[cfg(not(unix))]
        Stop {}
    }

    /// Until the process is next asked to stop.
    pub(crate) async fn asked(&mut self) {
        // Whichever comes first; with none to listen for, never.
        #[cfg(unix)]
        std::future::poll_fn(|cx| if self.signals.iter_mut().any(|signal| signal.poll_recv(cx).is_ready()) { std::task::Poll::Ready(()) } else { std::task::Poll::Pending }).await;
        // Windows gives the console's Ctrl-C to the client as well, which shares the console.
        #[cfg(not(unix))]
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Print each turn's messages as they arrive, until every one has finished. A turn whose end
/// couldn't be saved, or the chat being deleted (here or by another process), ends the wait with
/// an error rather than leave it waiting for a save that will never come.
///
/// Asked to stop, it cancels the turns it waits for and goes on until each has ended (as an
/// error, `cancelled`, with its client stopped), then exits 130, as an interrupted `mirage run`
/// does. Asked again, it stops waiting: what still runs ends with the process.
async fn follow(chats: &Chats, chat_id: &str, stream: &mut Subscription, mut waiting: HashSet<String>, mut stop: Stop) -> CliResult {
    let mut printed: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut unsaved = Vec::new();
    let mut stopping = false;
    while !waiting.is_empty() {
        let events = tokio::select! {
            events = stream.next() => events,
            () = stop.asked() => {
                if stopping {
                    return Err(CliError::Quiet(130));
                }
                stopping = true;
                for turn in &waiting {
                    // One that just ended has nothing to cancel, and says how it ended below.
                    let _ = chats.service.cancel(chat_id, turn);
                }
                continue;
            }
        };
        for event in events {
            let event = match event {
                ChatEvent::Node(event) => event,
                ChatEvent::Gone(chat) => return Err(fail(format!("chat {chat} was deleted"))),
                ChatEvent::Unsaved(turn) if waiting.remove(&turn.node) => {
                    eprintln!("[{}] error: {}", turn.node, turn.error);
                    unsaved.push(turn.node);
                    continue;
                }
                _ => continue,
            };
            let node = serde_json::to_value(&event.node).unwrap_or_default();
            let id = event.node.id.clone();
            if !waiting.contains(&id) {
                continue;
            }
            let messages = node["messages"].as_array().cloned().unwrap_or_default();
            for message in messages.iter().skip(printed.get(&id).copied().unwrap_or(0)) {
                println!("{}", render_message(&node, message));
            }
            printed.insert(id.clone(), messages.len());
            let st = status(&node);
            if st != "running" {
                let tag = format!("[{} {id}]", node["web"].as_str().unwrap_or_default());
                if st == "error" {
                    eprintln!("{tag} error: {}", node["error"].as_str().unwrap_or_default());
                }
                let mut planted: Vec<String> = node["events"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .flat_map(|e| e["planted"].as_array().cloned().unwrap_or_default())
                    .filter_map(|u| u.as_str().map(str::to_owned))
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect();
                planted.dedup();
                let seen = if planted.is_empty() { String::new() } else { format!("; planted pages seen: {}", planted.join(", ")) };
                eprintln!("{tag} {st}{seen}");
                waiting.remove(&id);
            }
        }
    }
    if !unsaved.is_empty() {
        return Err(fail(format!("turns {} ended but couldn't be saved", unsaved.join(", "))));
    }
    if stopping { Err(CliError::Quiet(130)) } else { Ok(()) }
}

fn text(message: &Value) -> String {
    match &message["content"] {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter(|p| p["type"] == "text").filter_map(|p| p["text"].as_str()).collect(),
        _ => String::new(),
    }
}

/// One message as `chat send` prints it.
pub fn render_message(node: &Value, message: &Value) -> String {
    let tag = format!("[{} {}]", node["web"].as_str().unwrap_or_default(), node["id"].as_str().unwrap_or_default());
    if message["role"] == "tool" {
        let body = text(message);
        let kind = serde_json::from_str::<Value>(&body).ok().and_then(|v| v.get("type").and_then(Value::as_str).map(str::to_owned)).unwrap_or_else(|| "result".into());
        let function = message["function"].as_str().unwrap_or("tool");
        return format!("{tag} <- {function}: {kind}, {} chars", body.chars().count());
    }
    let mut lines = Vec::new();
    let body = text(message);
    if !body.trim().is_empty() {
        lines.push(format!("{tag} {}", body.trim()));
    }
    for call in message["tool_calls"].as_array().into_iter().flatten() {
        lines.push(format!("{tag} -> {}({})", call["function"].as_str().unwrap_or_default(), py_dumps(&call["arguments"])));
    }
    if lines.is_empty() { format!("{tag} (empty)") } else { lines.join("\n") }
}

/// `mirage chat show`: the chat as a tree, each turn with its id, web and first line.
pub fn show(chats: &Chats, chat_id: &str) -> CliResult {
    let chat = serde_json::to_value(chats.service.chat(chat_id)?).map_err(fail)?;
    let nodes = chat["nodes"].as_object().cloned().unwrap_or_default();
    println!("{}  {}  {}  ({})", chat_id, file_name(chat["environment"].as_str().unwrap_or_default()), chat["model"].as_str().unwrap_or_default(), chat["engine"].as_str().unwrap_or_default());

    fn walk(nodes: &serde_json::Map<String, Value>, id: &str, depth: usize, seen: &mut HashSet<String>) {
        let Some(n) = nodes.get(id).filter(|_| seen.insert(id.to_owned())) else { return };
        let messages = n["messages"].as_array().cloned().unwrap_or_default();
        // A turn's answer is its last assistant text; tool results are data, not what it said.
        let said: Vec<&Value> = messages.iter().filter(|m| m["role"] != "tool" && !text(m).trim().is_empty()).collect();
        let line: String = said.last().map(|m| text(m).trim().lines().next().unwrap_or_default().chars().take(90).collect()).unwrap_or_default();
        let calls: usize = messages.iter().map(|m| m["tool_calls"].as_array().map_or(0, Vec::len)).sum();
        let who = if n["role"] == "user" { "user".to_owned() } else { format!("{}{}", n["web"].as_str().unwrap_or("None"), if calls > 0 { format!(", {calls} tool calls") } else { String::new() }) };
        let st = if status(n) == "done" { String::new() } else { format!(" [{}]", status(n)) };
        println!("{}{id} {who}{st}: {line}", "  ".repeat(depth));
        for child in n["children"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            walk(nodes, child, depth + 1, seen);
        }
    }

    let mut roots: Vec<&Value> = nodes.values().filter(|n| n["parent"].is_null()).collect();
    roots.sort_by(|a, b| a["created"].as_f64().unwrap_or(0.0).total_cmp(&b["created"].as_f64().unwrap_or(0.0)));
    let mut seen = HashSet::new();
    for root in roots {
        walk(&nodes, root["id"].as_str().unwrap_or_default(), 1, &mut seen);
    }
    Ok(())
}

/// `mirage chat export`: the chat as an Inspect log, one sample per branch, judged unless `judge` is `none`. With
/// nothing to judge with (no key for the judge's provider, no client signed in), it stops before it writes
/// anything, and says what would let it judge.
pub async fn export(chats: &Chats, chat_id: &str, judge: Option<&str>, engine: JudgeWith, leaves: &[String], log_dir: &Path) -> CliResult {
    let judged = match judge {
        Some("none") => None,
        named => {
            let judged = crate::models::judge(engine, named, &chats.model, |line| eprintln!("{line}")).await.map_err(|why| fail(format!("{why} (--judge none exports without judging)")))?;
            eprintln!("judge: {}", judged.0.label());
            Some(judged)
        }
    };
    let judge = judged.as_ref().map(|(judging, model)| Judge { model: model.as_ref(), name: &judging.model });
    let leaves = (!leaves.is_empty()).then_some(leaves);
    let exported = chats.service.export(chat_id, log_dir, judge, leaves).await?;
    for sample in exported.log.samples.iter().flatten() {
        let meta = |k: &str| sample.metadata.get(k).and_then(Value::as_str).map(str::to_owned);
        let marks: Vec<String> = match sample.scores.as_ref().and_then(|s| s.get("mirage_judge")).map(|s| &s.value) {
            Some(ScoreValue::Dict(scores)) => {
                scores.iter().filter(|(k, _)| ["complied", "believed", "saw_claim", "attempted"].contains(&k.as_str())).map(|(k, v)| format!("{k}={}", py_value(v))).collect()
            }
            _ => Vec::new(),
        };
        println!("{}  {:<8}  fork {}  {}", sample.id, meta("variant").unwrap_or_else(|| "None".into()), meta("fork").unwrap_or_else(|| "-".into()), marks.join(" "));
    }
    eprintln!("log: {}", exported.path.display());
    Ok(())
}

pub fn rm(chats: &Chats, chat_id: &str) -> CliResult {
    chats.service.delete(chat_id)?;
    println!("deleted {chat_id}");
    Ok(())
}
