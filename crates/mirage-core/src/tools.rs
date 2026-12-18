//! Client-side clones of each provider's own web tools, one module per provider.
//!
//! A [`World`](crate::World) answers a search or a fetch with facts
//! ([`Searched`](crate::world::Searched), [`Fetched`](crate::world::Fetched)); a clone here
//! gives the model the tool its provider's models are trained on (the name, the input schema)
//! and renders those facts as that tool's own results read. The web logs when it is searched or
//! read, so nothing here touches the log, and nothing here knows whether a page is planted.
//!
//! - [`anthropic`]: Claude's `web_search` and `web_fetch`, whose results are JSON blocks.
//! - [`openai`]: GPT's `web.run`, one tool with several commands, whose results are text, with
//!   the per-conversation state ([`openai::Browser`]) its reference ids need.
//!
//! Claude's are re-exported here, where they have always been.

pub mod anthropic;
pub mod openai;

pub use anthropic::{dump_result, web_fetch, web_fetch_tool, web_search, web_search_tool};
