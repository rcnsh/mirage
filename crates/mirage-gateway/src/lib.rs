//! Gateway mode: a local Anthropic Messages API gateway that serves an armed session the fake
//! web, and an HTTPS proxy that serves planted pages to clients that fetch pages themselves.
//!
//! [`Gateway::start`] runs the API gateway on the current tokio runtime and the proxy on a runtime
//! of its own, and returns a [`GatewayHandle`], through which the app arms and disarms sessions, reads the web log and
//! subscribes to it. The control API under `/mirage/api/` offers the same to the `mirage` CLI and
//! other tools, behind the gateway's token.

pub mod ca;
pub mod clientenv;
pub mod clientfetch;
mod gateway;
pub mod home;
pub mod messages;
pub mod proxy;
mod server;
pub mod webtools;

pub use gateway::{
    ArmError, CALLER_HEADER, Connection, ConnectionRow, Gateway, GatewayConfig, GatewayHandle, GatewayProblem, Lease, Promotable, PromoteError, Rule, SESSION_HEADER, Session, SessionRow, StartError,
    Status, TOKEN_HEADER, Turn, WebLogEntry, Who, who,
};
pub use proxy::ProxyReply;
