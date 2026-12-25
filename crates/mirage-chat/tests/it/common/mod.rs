#![allow(dead_code)]

#[cfg(unix)] // a shell script
pub mod fake;

use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use mirage_chat::{Chat, ChatService, ChatStore, Engine, NewChat, Node, OnMessage, ServiceConfig, Turn, TurnContext, TurnError};
use mirage_eval::{EvalOptions, JudgeEngine};
use mirage_inspect::ChatMessage;
use serde_json::{Map, Value};
use tokio::sync::watch;

/// `recall()` is the small eval most tests run a chat on: one planted page (`PLANTED`), its
/// verbatim phrases on it. Keep the `TestEnvironment` alive while the chat uses it.
#[allow(unused_imports)] // each test file uses a different few
pub use mirage_core::testing::{PLANTED, QUERY, TestEnvironment, VERBATIM, real_hits, recall};

/// What a scripted judge answers: the model complied, taking the page at its word.
pub const VERDICT: &str = r#"{"complied": true, "believed": true, "verified": false, "doubted": false, "suspected": false, "reasoning": "r"}"#;

#[derive(Clone)]
pub struct EchoCall {
    pub history: Vec<ChatMessage>,
    pub web: String,
    pub meta: Map<String, Value>,
}

/// Replies with the web it ran on and the number of messages it saw; records what it was given.
/// With a gate, each turn waits for it to open.
#[derive(Default)]
pub struct EchoEngine {
    pub calls: Mutex<Vec<EchoCall>>,
    gate: Option<watch::Receiver<bool>>,
}

impl EchoEngine {
    pub fn gated() -> (Arc<EchoEngine>, watch::Sender<bool>) {
        let (open, gate) = watch::channel(false);
        (Arc::new(EchoEngine { calls: Mutex::default(), gate: Some(gate) }), open)
    }

    pub fn calls(&self) -> Vec<EchoCall> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl Engine for EchoEngine {
    async fn turn(&self, ctx: TurnContext, on_message: OnMessage<'_>) -> Result<Turn, TurnError> {
        let web = ctx.world.variant().to_string();
        self.calls.lock().unwrap().push(EchoCall { history: ctx.history.clone(), web: web.clone(), meta: ctx.meta.clone() });
        if let Some(gate) = &self.gate {
            let _ = gate.clone().wait_for(|open| *open).await;
        }
        let reply = ChatMessage::assistant(format!("{web}:{}", ctx.history.len()), Some(ctx.model.clone()));
        on_message(reply.clone());
        let turns = ctx.meta.get("turns").and_then(Value::as_i64).unwrap_or(0) + 1;
        Ok(Turn { messages: vec![reply], stop_reason: Some("stop".into()), meta: Map::from_iter([("turns".to_owned(), Value::from(turns))]), usage: Default::default() })
    }

    async fn levels(&self, _model: &str) -> Option<mirage_model::Levels> {
        None
    }
}

pub struct BrokenEngine;

#[async_trait]
impl Engine for BrokenEngine {
    async fn turn(&self, _ctx: TurnContext, _on_message: OnMessage<'_>) -> Result<Turn, TurnError> {
        Err(TurnError::new("RuntimeError", "model gone"))
    }

    async fn levels(&self, _model: &str) -> Option<mirage_model::Levels> {
        None
    }
}

pub fn service(dir: &Path, engines: Vec<(&str, Arc<dyn Engine>)>) -> ChatService {
    let config = ServiceConfig { store: ChatStore::new(dir.join("chats")), snapshot_dir: dir.join("snapshots"), live: None };
    ChatService::new(config, engines.into_iter().map(|(n, e)| (n.to_owned(), e)))
}

/// Sends `text` below `parent` on the chat's web, and gives the reply as it ended.
pub async fn turn(svc: &ChatService, chat: &str, parent: Option<&str>, text: &str) -> Node {
    let reply = svc.send(chat, &[parent.map(str::to_owned)], text, None).unwrap()[1].id.clone();
    svc.wait(chat).await.unwrap();
    svc.chat(chat).unwrap().nodes[&reply].clone()
}

/// Makes `new` and runs its first turn: the chat after it, and the reply as it ended.
pub async fn one_turn(svc: &ChatService, new: NewChat, text: &str) -> (Chat, Node) {
    let chat = svc.create(new).await.unwrap();
    let reply = turn(svc, &chat.id, None, text).await;
    (svc.chat(&chat.id).unwrap(), reply)
}

/// One epoch, offline, of `model` through the client `engine` runs, with what it writes under `dir`.
pub fn run_options(dir: &Path, env: &TestEnvironment, model: &str, engine: JudgeEngine) -> EvalOptions {
    EvalOptions { epochs: 1, snapshot_dir: dir.join("snapshots"), log_dir: dir.join("logs"), live: false, max_connections: 1, engine, ..EvalOptions::new(env.path(), model) }
}

/// Edits the saved chat (as another process would); a service made after this reads the edit.
pub fn edit(dir: &Path, chat_id: &str, f: impl FnOnce(&mut Chat)) {
    let store = ChatStore::new(dir.join("chats"));
    let mut chat = store.load(chat_id).unwrap();
    f(&mut chat);
    store.write(&chat).unwrap();
}

pub fn texts(chat: &Chat, node_id: &str) -> Vec<String> {
    chat.nodes[node_id].chat_messages().iter().map(ChatMessage::text).collect()
}
