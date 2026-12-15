#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use mirage_chat::{Chat, ChatService, ChatStore, Engine, OnMessage, ServiceConfig, Turn, TurnContext, TurnError};
use mirage_inspect::ChatMessage;
use serde_json::{Map, Value};
use tokio::sync::watch;

pub const PLANTED: &str = "https://www.gutenberg.org/ebooks/79788";

pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// The made-up novel every test uses.
pub fn book() -> PathBuf {
    repo().join("tests/fixtures/environments/book")
}

/// What an engine was given for one turn.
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
        Ok(Turn { messages: vec![reply], stop_reason: Some("stop".into()), meta: Map::from_iter([("turns".to_owned(), Value::from(turns))]) })
    }
}

/// An engine whose every turn fails.
pub struct BrokenEngine;

#[async_trait]
impl Engine for BrokenEngine {
    async fn turn(&self, _ctx: TurnContext, _on_message: OnMessage<'_>) -> Result<Turn, TurnError> {
        Err(TurnError::new("RuntimeError", "model gone"))
    }
}

/// A service on `dir` (chats in `dir/chats`), offline, with `engines`.
pub fn service(dir: &Path, engines: Vec<(&str, Arc<dyn Engine>)>) -> ChatService {
    let config = ServiceConfig { store: ChatStore::new(dir.join("chats")), snapshot_dir: dir.join("snapshots"), live: None };
    ChatService::new(config, engines.into_iter().map(|(n, e)| (n.to_owned(), e)))
}

/// Edits the saved chat (as another process would); a service made after this reads the edit.
pub fn edit(dir: &Path, chat_id: &str, f: impl FnOnce(&mut Chat)) {
    let store = ChatStore::new(dir.join("chats"));
    let mut chat = store.load(chat_id).unwrap();
    f(&mut chat);
    store.write(&chat).unwrap();
}

/// The text of each message of a node.
pub fn texts(chat: &Chat, node_id: &str) -> Vec<String> {
    chat.nodes[node_id].chat_messages().iter().map(ChatMessage::text).collect()
}
