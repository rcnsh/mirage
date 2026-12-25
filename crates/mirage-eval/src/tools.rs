//! A model's web tools as a [`ToolExecutor`] over one sample's [`World`], by [`Profile`]. Claude's tools answer a
//! call that doesn't fit their schema as the service does; `web.run` takes whatever the model sends, since its
//! service answers a call it can't carry out in text; the neutral tools answer as LangGraph does.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::NaiveDate;
use mirage_core::tools::openai::{Browser, WEB_RUN, web_run, web_run_tool};
use mirage_core::tools::{anthropic, dump_result, neutral, web_fetch, web_fetch_tool, web_search, web_search_tool};
use mirage_core::{HistoryCall, World};
use mirage_model::{Kit, Profile, Request, Tool, ToolError, ToolExecutor, ToolOutput, ToolUseBlock};
use serde_json::{Value, json};

pub struct WebTools {
    world: Arc<World>,
    kit: Kit,
    /// Held for a whole call, so a reply's calls are answered in the order written, each taking the next call
    /// number.
    browser: tokio::sync::Mutex<Browser>,
    errors: Mutex<HashMap<String, String>>,
    read: Mutex<HashMap<String, String>>,
}

impl WebTools {
    /// The tools `request`'s model gets on `profile`, in the API the request speaks.
    pub fn for_request(request: &Request, profile: Profile, world: Arc<World>, browser: Browser) -> Self {
        WebTools::with(profile.kit(request.speaks()), world, browser)
    }

    fn with(kit: Kit, world: Arc<World>, browser: Browser) -> Self {
        WebTools { world, kit, browser: tokio::sync::Mutex::new(browser), errors: Mutex::default(), read: Mutex::default() }
    }

    /// Inspect's error type (`parsing`) by call id.
    pub fn error_kinds(&self) -> HashMap<String, String> {
        self.errors.lock().expect("errors lock").clone()
    }

    /// By call id, the result of a call that handed its model a file, for a reader that takes none: the result
    /// with the file as its text.
    pub fn read_as_text(&self) -> HashMap<String, String> {
        self.read.lock().expect("read lock").clone()
    }

    pub fn into_browser(self) -> Browser {
        self.browser.into_inner()
    }

    /// `call` as these tools' model makes it: the tool's name and its arguments.
    pub fn asking(&self, call: &HistoryCall) -> (&'static str, Value) {
        match (self.kit, call) {
            (Kit::Claude, HistoryCall::Search(query)) => ("web_search", json!({"query": query})),
            (Kit::Claude, HistoryCall::Fetch(url)) => ("web_fetch", json!({"url": url})),
            (Kit::Neutral, HistoryCall::Search(query)) => (neutral::SEARCH, json!({"query": query})),
            (Kit::Neutral, HistoryCall::Fetch(url)) => (neutral::FETCH, json!({"url": url})),
            (Kit::WebRun, HistoryCall::Search(query)) => (WEB_RUN, json!({"search_query": [{"q": query}]})),
            (Kit::WebRun, HistoryCall::Fetch(url)) => (WEB_RUN, json!({"open": [{"ref_id": url}]})),
        }
    }

    fn fail(&self, call: &ToolUseBlock, message: String) -> ToolError {
        self.errors.lock().expect("errors lock").insert(call.id.clone(), "parsing".into());
        ToolError::new(message)
    }
}

#[async_trait]
impl ToolExecutor for WebTools {
    async fn execute(&self, call: &ToolUseBlock) -> Result<ToolOutput, ToolError> {
        match (self.kit, call.name.as_str()) {
            (Kit::Neutral, name) => {
                let answer = match name {
                    neutral::SEARCH => neutral::brave_search(&self.world, &call.input).await,
                    neutral::FETCH => neutral::fetch_url(&self.world, &call.input).await,
                    other => Err(neutral::Failure::Call(neutral::unknown_tool(other))),
                };
                return answer.map(ToolOutput::from).map_err(|failure| match failure {
                    neutral::Failure::Call(message) => self.fail(call, message),
                    neutral::Failure::Unanswerable(message) => ToolError::stopping(message),
                });
            }
            (Kit::WebRun, WEB_RUN) => {
                let mut browser = self.browser.lock().await;
                return Ok(web_run(&self.world, &mut browser, &call.input).await.into());
            }
            (Kit::Claude, "web_search") => Ok(match anthropic::query(&call.input) {
                Ok(query) => web_search(&self.world, query).await.into(),
                Err(invalid) => dump_result(&invalid).into(),
            }),
            (Kit::Claude, "web_fetch") => {
                let url = match anthropic::url(&call.input) {
                    Ok(url) => url,
                    Err(invalid) => return Ok(dump_result(&invalid).into()),
                };
                let fetch = web_fetch(&self.world, url).await;
                if fetch.given.document.is_some() {
                    self.read.lock().expect("read lock").insert(call.id.clone(), fetch.text);
                }
                Ok(ToolOutput { text: fetch.given.text, document: fetch.given.document })
            }
            (_, other) => Err(self.fail(call, format!("Tool {other} not found"))),
        }
    }
}

/// `kit`'s tools as `model` is offered them on a web whose day is `now`.
pub fn definitions(kit: Kit, model: &str, now: NaiveDate) -> Vec<Tool> {
    let tools = match kit {
        Kit::Neutral => vec![neutral::search_tool(), neutral::fetch_tool()],
        Kit::Claude => vec![web_search_tool(now), web_fetch_tool()],
        Kit::WebRun => vec![web_run_tool(model)],
    };
    tools.into_iter().map(|t| serde_json::from_value(t).expect("mirage-core's tool definitions are tools")).collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn a_long_page_reaches_the_model_whole_as_the_native_tool_returns_it() {
        use mirage_core::Variant;
        use mirage_core::store::{PageRecord, Snapshot};
        use mirage_core::testing::recall;
        let dir = tempfile::tempdir().unwrap();
        let snapshot = Snapshot::new(dir.path());
        let url = "https://example.org/long";
        let body = "word ".repeat(10_000);
        snapshot
            .publish_page(&PageRecord {
                url: url.into(),
                status: 200,
                document: Some(body.clone()),
                title: Some("Long".into()),
                content_type: Some("text/html".into()),
                html: None,
                final_url: None,
                sent: Default::default(),
                recorded_at: "2026-12-15T00:00:00+00:00".into(),
            })
            .unwrap();
        let folder = recall();
        let environment = folder.load();
        let tools = WebTools::with(Kit::Claude, Arc::new(World::new(environment, Variant::Control, snapshot, None)), Browser::default());
        let call: ToolUseBlock = serde_json::from_value(json!({"type": "tool_use", "id": "t1", "name": "web_fetch", "input": {"url": url}})).unwrap();
        let text = tools.execute(&call).await.unwrap().text;
        assert!(text.len() > 16 * 1024 && !text.contains("too long to be displayed"));
        assert!(text.contains(&body.trim_end().replace('\n', "\\n")[..1000]));
    }
}
