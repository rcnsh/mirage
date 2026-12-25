//! The crate's integration tests, one binary: each separate one costs a link and a slow first launch.

mod codex_env;
mod common;
mod connections;
mod gateway;
mod gateway_env;
mod messages;
mod openai;
mod proxy;
