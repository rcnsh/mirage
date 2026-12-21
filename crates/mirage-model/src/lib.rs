//! The model APIs mirage calls, in place of Inspect's model layer: Anthropic's Messages API, whose request and
//! reply every caller reads and writes, OpenAI's Responses API translated to that shape ([`openai`]), and a
//! [`Router`] that sends each request to its model's provider.

mod client;
mod config;
mod endpoint;
mod error;
mod models;
pub mod names;
pub mod openai;
mod profile;
mod provenance;
pub mod reasoning;
mod route;
mod router;
mod scripted;
pub mod stream;
mod tool_loop;
pub mod types;

pub use client::{API_VERSION, Auth, Backoff, Client, ClientConfig, OAUTH_BETA};
pub use config::{DEFAULT_MAX_TOKENS, THINKING_BINDING_BETA};
pub use endpoint::{Api, Endpoint};
pub use error::{CONTENT_FILTER_REFUSAL, Error, status_for};
pub use models::{ModelInfo, ModelList};
pub use names::Provider;
pub use profile::{Kit, Profile, RouteRead, Settled};
pub use provenance::{ModelProvenance, Origin};
pub use reasoning::{Levels, Reasoning};
pub use route::{Identity, Route, identify, maker};
pub use router::Router;
pub use scripted::{DEFAULT_REPLY, ScriptedModel};
pub use stream::{Accumulator, SseDecoder, StreamEvent, events_for};
pub use tool_loop::{LoopConfig, LoopEnd, LoopError, LoopOutcome, Model, ToolError, ToolExecutor, ToolOutput, run_tool_loop, tool_result};
pub use types::{ContentBlock, Message, Request, Response, Role, StopReason, Tool, ToolUseBlock, Usage};
