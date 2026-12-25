//! Chats with a model on a tampered web, as a tree of turns.

pub mod choice;
pub mod claude_code;
pub mod client;
pub mod codex;
pub mod engines;
pub mod export;
mod harness;
pub mod judge;
pub mod service;
pub mod start;
pub mod subject;
pub mod tree;

use std::path::PathBuf;

pub use claude_code::{ClaudeCodeEngine, StreamReader};
pub use client::Client;
pub use codex::{CODEX, CodexEngine};
pub use engines::{DirectEngine, Engine, OnMessage, Turn, TurnContext, TurnError};
pub use export::{Exported, Judge, branch_samples, export_chat, fork_point};
pub use harness::SignIn;
pub use judge::ClientJudge;
pub use service::{ChatEvent, ChatService, ChatView, NewChat, NodeEvent, ServiceConfig, Subscription, UnsavedTurn};
pub use subject::EngineSubject;
pub use tree::{Chat, ChatList, ChatRoute, ChatStore, ChatSummary, ClientPrompt, Node, Role, Status};

#[derive(Debug, thiserror::Error)]
pub enum ChatError {
    #[error("{0}")]
    Refused(String),
    #[error("no chat {0}")]
    NotFound(String),
    #[error("chat {0} changed since it was read")]
    Changed(String),
    #[error("chat {id} can't be read: {reason}; repair or delete {}", path.display())]
    Unreadable { id: String, path: PathBuf, reason: String },
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: std::io::Error },
    #[error(transparent)]
    Environment(#[from] mirage_core::EnvironmentError),
    #[error(transparent)]
    Log(#[from] mirage_inspect::Error),
}
