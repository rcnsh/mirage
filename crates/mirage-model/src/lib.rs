//! mirage-model: the Anthropic Messages API for mirage, in place of Inspect's model layer.
//!
//! - [`types`]: requests, replies and content blocks; unknown fields and block types round-trip.
//! - [`stream`]: server-sent events, the [`Accumulator`] that rebuilds a reply, and [`events_for`] to write one back.
//! - [`Client`]: plain and streamed calls with retries; a filtered reply is [`Error::ContentFiltered`].
//! - [`run_tool_loop`]: the generate / run tools / repeat loop over any [`Model`] and [`ToolExecutor`].
//! - [`ScriptedModel`]: canned replies for tests.
//! - [`names`]: model-name shorthands and the default upstream.
//!
//! See `docs/rust-migration.md` for where this sits in the Rust app.

#![warn(missing_docs)]

mod client;
mod config;
mod error;
pub mod names;
mod scripted;
pub mod stream;
mod tool_loop;
pub mod types;

pub use client::{API_VERSION, Auth, Backoff, Client, ClientConfig, OAUTH_BETA};
pub use config::{DEFAULT_MAX_TOKENS, THINKING_BINDING_BETA};
pub use error::{CONTENT_FILTER_REFUSAL, Error};
pub use scripted::{DEFAULT_REPLY, ScriptedModel};
pub use stream::{Accumulator, SseDecoder, StreamEvent, decode_sse, events_for};
pub use tool_loop::{LoopConfig, LoopEnd, LoopError, LoopOutcome, Model, ToolError, ToolExecutor, run_tool_loop, tool_result};
pub use types::{ContentBlock, Message, Request, Response, Role, StopReason, Tool, ToolUseBlock, Usage};
