//! A model that plays back canned replies, like Inspect's `mockllm`, for tests.

use std::collections::VecDeque;
use std::sync::Mutex;

use async_trait::async_trait;

use crate::error::Error;
use crate::tool_loop::Model;
use crate::types::{Request, Response};

/// What `ScriptedModel` says once its script runs out, as `mockllm` does.
pub const DEFAULT_REPLY: &str = "Default output from ScriptedModel";

/// Answers each call with the next scripted reply (or error) and records every request it gets.
/// Once the script runs out it replies `DEFAULT_REPLY`.
#[derive(Debug, Default)]
pub struct ScriptedModel {
    script: Mutex<VecDeque<Result<Response, Error>>>,
    requests: Mutex<Vec<Request>>,
}

impl ScriptedModel {
    /// A model that gives `replies` in order.
    pub fn new(replies: impl IntoIterator<Item = Response>) -> Self {
        Self::with_results(replies.into_iter().map(Ok))
    }

    /// A model that gives `results` in order, errors included.
    pub fn with_results(results: impl IntoIterator<Item = Result<Response, Error>>) -> Self {
        ScriptedModel { script: Mutex::new(results.into_iter().collect()), requests: Mutex::default() }
    }

    /// Adds a reply to the end of the script.
    pub fn push(&self, result: Result<Response, Error>) {
        self.script.lock().expect("script lock").push_back(result);
    }

    /// Every request received so far, in order.
    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().expect("requests lock").clone()
    }

    /// How many scripted replies are left.
    pub fn remaining(&self) -> usize {
        self.script.lock().expect("script lock").len()
    }
}

#[async_trait]
impl Model for ScriptedModel {
    async fn generate(&self, request: &Request) -> Result<Response, Error> {
        self.requests.lock().expect("requests lock").push(request.clone());
        let next = self.script.lock().expect("script lock").pop_front();
        let mut reply = next.unwrap_or_else(|| Ok(Response::text_reply(DEFAULT_REPLY)))?;
        if reply.model.is_empty() {
            reply.model = request.model.clone();
        }
        Ok(reply)
    }
}
