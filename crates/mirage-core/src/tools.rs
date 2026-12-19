//! Client-side clones of each provider's own web tools: the name and schema its models are
//! trained on, and a [`World`](crate::World)'s facts rendered as that tool's results read.
//! Nothing here logs or knows whether a page is planted; the web does that.

pub mod anthropic;
pub mod neutral;
pub mod openai;

pub use anthropic::{dump_result, web_fetch, web_fetch_tool, web_search, web_search_tool};
