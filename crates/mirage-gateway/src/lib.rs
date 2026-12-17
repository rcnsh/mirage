//! Gateway mode: a local Anthropic Messages API gateway that serves an armed session the fake
//! web, and an HTTPS proxy that serves planted pages to clients that fetch pages themselves.
//! The same gateway takes OpenAI API clients (Codex) under `/openai/v1` ([`openai`]), each API
//! with its own upstream ([`upstream`]).
//!
//! [`Gateway::start`] runs the API gateway on the current tokio runtime and the proxy on a runtime
//! of its own, and returns a [`GatewayHandle`], through which the app arms and disarms rules, reads what
//! the gateway routes ([`Gateway::routing`]) and the web log, and subscribes to it. The control API under
//! `/mirage/api/` offers the same to the `mirage` CLI and other tools, behind the gateway's token.
//!
//! A request comes from a connection and, inside it, a conversation; a rule's target is a
//! conversation, a connection or everyone. Which rule applies to a request, and at which tier
//! ([`Tier`]), is decided in one module (`gateway/routing.rs`): callers read its answers
//! ([`Target`], [`Route`], [`RoutingView`]) and never work them out from a [`Rule`]'s fields.
//! Which `WebFetch` call a fetch through the proxy or a summary call answers, and what a client's
//! page cache holds, is decided in another (`gateway/ledger.rs`).

pub mod ca;
pub mod clientenv;
pub mod clientfetch;
mod gateway;
pub mod home;
pub mod messages;
pub mod openai;
pub mod path;
pub mod proxy;
mod server;
pub mod upstream;
pub mod webtools;

pub use gateway::{
    Api, ArmError, CALLER_HEADER, CodexSearch, Connection, ConnectionRow, Conversation, ConversationRow, Gateway, GatewayConfig, GatewayHandle, GatewayProblem, Lease, Promotable, PromoteError, Route,
    RoutingView, Rule, RuleRow, SESSION_HEADER, StartError, Status, TOKEN_HEADER, Target, TargetKind, Tier, Turn, UnseenConversation, WebLogEntry, Who, saved_rules, who,
};
pub use proxy::ProxyReply;
