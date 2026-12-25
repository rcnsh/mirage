//! The crate's integration tests, one binary: each separate one costs a link and a slow first launch.

mod client;
mod common;
mod endpoint;
mod live;
mod openai;
mod openai_client;
mod router;
mod tool_loop;
