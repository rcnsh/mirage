//! Gateway mode: a local Anthropic and OpenAI API gateway that serves an armed session the fake
//! web, and an HTTPS proxy that serves planted pages to clients that fetch pages themselves.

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
