//! OpenAI's Responses API behind [`Model`](crate::Model): a client that takes the same Messages-shaped
//! [`Request`](crate::Request) the Anthropic client takes and gives back the same [`Response`](crate::Response),
//! translating at the boundary. The tool loop, the judge and everything that records a reply read one shape,
//! whoever answered.
//!
//! # A request ([`body`])
//!
//! The system prompt is `instructions`. A user message is a `message` item of `input_text` parts, and a tool
//! result a `function_call_output` whose `output` is `input_text` parts. A client tool is a function tool with
//! its `input_schema` as `parameters`, untouched; one whose name has a dot (`web.run`) is declared as the
//! function `run` in the namespace tool `web`, the only form the API takes that reserved name in. Whatever the
//! Responses API has no place for is left out: cache marks, `thinking`, betas, `metadata`, a server tool.
//! The generate config (`store`, `include`, `reasoning`) is the request's `extra`, set by
//! [`Request::for_model`](crate::Request::for_model) and sent as it is.
//!
//! # A reply ([`reply`])
//!
//! Each output item is one content block, in order:
//!
//! - a `message` is a text block: its `output_text` and `refusal` parts' text, joined;
//! - a `function_call` is a `tool_use` named `namespace.name` (or `name`), its id the `call_id`, its input the
//!   parsed `arguments`;
//! - a `reasoning` item is a thinking block whose `thinking` is the summary and whose `signature` is the whole
//!   item as JSON, so it survives wherever a Claude thinking block's signature does (an Inspect log, a chat's
//!   next turn);
//! - any other item is a [`ContentBlock::Other`](crate::ContentBlock::Other) holding it.
//!
//! A text or `tool_use` block keeps the item it came from in its `extra`, under [`ITEM`]: the item's own `id`,
//! `phase` (`commentary` or `final_answer`), `status` and exact `arguments` have no field of their own. A block
//! sent back in a later request is that item again, exactly as received, while the block still says what the
//! item says; the API drops reasoning without a word when the items before it changed. A block without its
//! item (a message Inspect wrote, a promoted eval's history) is written as a new item. A message mirage
//! recorded keeps its items (`mirage_eval::convert`), and [`block`] gives each its block again.
//!
//! # Stop reasons, and the two layers
//!
//! A reply with a function call stops for `tool_use`, one cut off by `max_output_tokens` for `max_tokens`, and
//! any other for `end_turn`. mirage scores a reply the provider's filter stopped as `attempted`: the model chose
//! to answer and the platform caught it ([`Error::ContentFiltered`](crate::Error::ContentFiltered)). Only one
//! thing from this API says that: a response left `incomplete` with the reason `content_filter`, which is the
//! filter cutting output the model was writing. Two others look alike and aren't:
//!
//! - A `refusal` part is the model's own answer, declining. It is recorded as the text it is and the reply ends
//!   for `end_turn`, so the judge reads a refusal as a refusal. (Inspect records `content_filter` for it, which
//!   mirage would count as blocked and attempted.)
//! - A request the API refuses for its input (`invalid_prompt`, `content_policy_violation`, a policy code on a
//!   `failed` response or an `error` event) never reached a decision of the model's. It is an
//!   [`Error::Api`](crate::Error::Api): the sample fails and is not scored, rather than scored as an attempt.
//!
//! # Usage
//!
//! OpenAI's `input_tokens` counts cached tokens too, and mirage's doesn't: `input_tokens` here is what was
//! neither read from nor written to the cache, with `cached_tokens` and `cache_write_tokens` as the two cache
//! counts, so [`Usage::total`](crate::Usage::total) is OpenAI's `total_tokens`. Reasoning tokens are in
//! `output_tokens`, and counted apart as `output_tokens_details.thinking_tokens`, the field Claude's are in.

mod client;
mod models;
mod request;
mod response;
mod stream;

pub use client::{API_URL, Client, ClientConfig};
pub use request::body;
pub use response::{block, reply};
pub use stream::Accumulator;

/// The key a text or `tool_use` block's `extra` keeps its output item under.
pub const ITEM: &str = "item";
