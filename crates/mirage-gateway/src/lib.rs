//! Gateway mode: a local Anthropic Messages API gateway that serves an armed session the fake
//! web, and an HTTPS proxy that serves planted pages to clients that fetch pages themselves.
//!
//! [`Gateway::start`] runs both servers on the current tokio runtime and returns a
//! [`GatewayHandle`], through which the app arms and disarms sessions, reads the web log and
//! subscribes to it. The control API under `/mirage/api/` offers the same to the `mirage` CLI and
//! other tools, behind the gateway's token.
//!
//! [`messages`] reads and writes the Messages API's streamed form, [`webtools`] swaps the server
//! web tools for mirage's clones and runs the tool loop, [`clientfetch`] handles Claude Code's
//! WebFetch cache, [`proxy`] is the HTTPS proxy and [`clientenv`] the variables a client needs.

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
    Ambiguous, ArmError, CALLER_HEADER, Connection, ConnectionRow, Gateway, GatewayConfig, GatewayHandle, Lease, Rule, SESSION_HEADER, Session, SessionRow, StartError, Status, TOKEN_HEADER, Turn,
    WebLogEntry, Who, session_id, who,
};
pub use proxy::ProxyReply;
