//! The Anthropic Messages API for mirage, in place of Inspect's model layer.
//!
//! AGENTS.md (Layout) shows where this sits among the crates.

mod client;
mod config;
mod error;
mod models;
pub mod names;
mod provenance;
mod scripted;
pub mod stream;
mod tool_loop;
pub mod types;

pub use client::{API_VERSION, Auth, Backoff, Client, ClientConfig, OAUTH_BETA};
pub use config::{DEFAULT_MAX_TOKENS, THINKING_BINDING_BETA};
pub use error::{CONTENT_FILTER_REFUSAL, Error, status_for};
pub use models::{ModelInfo, ModelList};
pub use provenance::{ModelProvenance, Origin};
pub use scripted::{DEFAULT_REPLY, ScriptedModel};
pub use stream::{Accumulator, SseDecoder, StreamEvent, decode_sse, events_for};
pub use tool_loop::{LoopConfig, LoopEnd, LoopError, LoopOutcome, Model, ToolError, ToolExecutor, run_tool_loop, tool_result};
pub use types::{ContentBlock, Message, Request, Response, Role, StopReason, Tool, ToolUseBlock, Usage};
