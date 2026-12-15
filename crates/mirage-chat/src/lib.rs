//! mirage-chat: chats with a model on a tampered web, as a tree of turns (the Python
//! `src/mirage/chat/`, minus its HTTP API and CLI, which the app replaces by calling this in process).
//!
//! - [`tree`]: the chat tree and [`ChatStore`], the same JSON files as the Python (`~/.mirage/chats`).
//! - [`ChatService`]: create, send, fork, regenerate, cancel and subscribe; turns run as tokio tasks.
//! - [`engines`]: the [`Engine`] trait and [`DirectEngine`], mirage's web tools on the model's API.
//! - [`claude_code`]: [`ClaudeCodeEngine`], a real `claude -p` per turn through the in-process gateway.
//! - [`export`]: a chat as an Inspect `.eval` log, one sample per branch, judged on request.
//!
//! See `docs/rust-migration.md` for where this sits in the Rust app.

#![warn(missing_docs)]

pub mod claude_code;
pub mod engines;
pub mod export;
mod pyjson;
pub mod service;
pub mod tree;

use std::path::PathBuf;

pub use claude_code::{ClaudeCodeEngine, StreamReader};
pub use engines::{DirectEngine, Engine, OnMessage, Turn, TurnContext, TurnError};
pub use export::{Exported, Judge, branch_samples, export_chat, fork_point};
pub use service::{ChatEvent, ChatService, ChatView, NewChat, NodeEvent, ServiceConfig, Subscription};
pub use tree::{Chat, ChatStore, ChatSummary, Node, Role, Status};

/// Why a chat request failed.
#[derive(Debug, thiserror::Error)]
pub enum ChatError {
    /// A request the chat can't take: an unknown node, web or engine, an empty message, a send
    /// below a user message or a running turn.
    #[error("{0}")]
    Refused(String),
    /// No such chat (or an id that isn't one).
    #[error("no chat {0}")]
    NotFound(String),
    /// A chat file this version can't read.
    #[error("chat {id} can't be read: {reason}")]
    Unreadable {
        /// The chat id.
        id: String,
        /// What's wrong with the file.
        reason: String,
    },
    /// A file couldn't be read or written.
    #[error("{}: {source}", path.display())]
    Io {
        /// The file.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// The chat's scenario didn't load.
    #[error(transparent)]
    Scenario(#[from] mirage_core::ScenarioError),
    /// The export's log couldn't be written.
    #[error(transparent)]
    Log(#[from] mirage_inspect::Error),
}
