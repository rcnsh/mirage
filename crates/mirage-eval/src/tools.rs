//! A model's web tools as a [`ToolExecutor`] over one sample's [`World`]: what a turn offers the model and how
//! each call is answered, by whose model it is.
//!
//! A Claude model gets `web_search` and `web_fetch`, with the argument checks Inspect applied to them: a call
//! that fails its schema never reaches the web, and the model reads Inspect's message as an error result.
//!
//! An OpenAI model gets `web.run`, its own search tool, and no check of mirage's: the service behind that
//! tool answers a call it can't carry out (no command, a reference id that names nothing, a link that isn't
//! there) in text of its own, as an ordinary result, and [`web_run`] is where mirage keeps that text. So
//! whatever arguments the model sends go to it, and the log records its answer as a result, never as an error:
//! nothing failed, the tool said no. The one failure that is an error for either provider is a call to a tool
//! the turn didn't offer.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use mirage_core::World;
use mirage_core::tools::openai::{Browser, WEB_RUN, web_run, web_run_tool};
use mirage_core::tools::{web_fetch, web_fetch_tool, web_search, web_search_tool};
use mirage_model::{Provider, Tool, ToolError, ToolExecutor, ToolUseBlock};
use serde_json::Value;

/// Inspect's cap on a tool result (`max_tool_output` unset): 16 KiB. Mirage no longer applies it: the native
/// tools return whole pages, and the cap's notice was the one thing that let a model tell mirage's results
/// apart (docs/realism-check.md). Kept to measure that.
pub const MAX_TOOL_OUTPUT: usize = 16 * 1024;

/// `output` as the model reads it: unchanged up to `max_bytes` of UTF-8, else Inspect's notice around the
/// first and last halves of the bytes (characters cut in two are dropped), as `truncate_tool_output` does.
pub fn truncate_tool_output(tool: &str, output: &str, max_bytes: usize) -> String {
    if output.is_empty() || max_bytes == 0 || output.len() <= max_bytes {
        return output.to_owned();
    }
    let half = max_bytes / 2;
    let mut head = half;
    while !output.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = output.len() - (max_bytes - half);
    while !output.is_char_boundary(tail) {
        tail += 1;
    }
    format!("\nThe output of your call to {tool} was too long to be displayed.\nHere is a truncated version:\n<START_TOOL_OUTPUT>\n{}{}\n<END_TOOL_OUTPUT>\n", &output[..head], &output[tail..])
}

/// One model's web tools on one world. Failed calls are remembered with Inspect's error type, for the tool
/// messages in the log.
pub struct WebTools {
    world: Arc<World>,
    provider: Provider,
    /// The model's API id, which picks the description `web.run` is offered with.
    model: String,
    /// The conversation's `web.run` state. A reply's calls are answered one at a time, in the order the model
    /// wrote them, since each takes the next call number; Claude's tools never touch it.
    browser: tokio::sync::Mutex<Browser>,
    errors: Mutex<HashMap<String, String>>,
}

impl WebTools {
    /// Claude's two tools on `world`.
    pub fn new(world: Arc<World>) -> Self {
        Self::for_model(Provider::Anthropic, "", world, Browser::default())
    }

    /// The tools `provider`'s model `model` (its API id) gets on `world`: Claude's two, or `web.run` carrying
    /// on from `browser`, the conversation's state so far (a new one for a new conversation).
    pub fn for_model(provider: Provider, model: &str, world: Arc<World>, browser: Browser) -> Self {
        WebTools { world, provider, model: model.to_owned(), browser: tokio::sync::Mutex::new(browser), errors: Mutex::default() }
    }

    /// The tool definitions the model is given: `web_search` then `web_fetch`, or `web.run` alone.
    pub fn definitions(&self) -> Vec<Tool> {
        let tools = match self.provider {
            Provider::Anthropic => vec![web_search_tool(), web_fetch_tool()],
            Provider::OpenAi => vec![web_run_tool(&self.model)],
        };
        tools.into_iter().map(|t| serde_json::from_value(t).expect("mirage-core's tool definitions are tools")).collect()
    }

    /// Each failed call's Inspect error type (`parsing`), by call id.
    pub fn error_kinds(&self) -> HashMap<String, String> {
        self.errors.lock().expect("errors lock").clone()
    }

    /// The conversation's `web.run` state after the calls answered so far.
    pub fn into_browser(self) -> Browser {
        self.browser.into_inner()
    }

    fn fail(&self, call: &ToolUseBlock, message: String) -> ToolError {
        self.errors.lock().expect("errors lock").insert(call.id.clone(), "parsing".into());
        ToolError::new(message)
    }
}

#[async_trait]
impl ToolExecutor for WebTools {
    async fn execute(&self, call: &ToolUseBlock) -> Result<String, ToolError> {
        let param = match (self.provider, call.name.as_str()) {
            (Provider::Anthropic, "web_search") => "query",
            (Provider::Anthropic, "web_fetch") => "url",
            (Provider::OpenAi, WEB_RUN) => {
                let mut browser = self.browser.lock().await;
                return Ok(web_run(&self.world, &mut browser, &call.input).await);
            }
            (_, other) => return Err(self.fail(call, format!("Tool {other} not found"))),
        };
        let value = check_arguments(&call.input, param).map_err(|m| self.fail(call, m))?;
        let text = if param == "query" { web_search(&self.world, value).await } else { web_fetch(&self.world, value).await };
        Ok(text)
    }
}

/// The one string argument `param`, or the message Inspect's JSON Schema check gives for the input.
fn check_arguments<'a>(input: &'a Value, param: &str) -> Result<&'a str, String> {
    let empty = serde_json::Map::new();
    let args = input.as_object().unwrap_or(&empty);
    let mut errors = Vec::new();
    match args.get(param) {
        Some(Value::String(_)) => {}
        Some(other) => errors.push(format!("{} is not of type 'string'", mirage_core::py::value_repr(other))),
        None => errors.push(format!("'{param}' is a required property")),
    }
    let extra: Vec<String> = args.keys().filter(|k| k.as_str() != param).map(|k| mirage_core::py::repr(k)).collect();
    if !extra.is_empty() {
        let verb = if extra.len() == 1 { "was" } else { "were" };
        errors.push(format!("Additional properties are not allowed ({} {verb} unexpected)", extra.join(", ")));
    }
    if errors.is_empty() {
        return Ok(input[param].as_str().expect("checked above"));
    }
    let mut message = format!("Found {} validation errors parsing tool input arguments:", errors.len());
    for e in errors {
        message.push_str("\n- ");
        message.push_str(&e);
    }
    Err(message)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn long_output_is_cut_like_inspect() {
        assert_eq!(truncate_tool_output("web_fetch", "short", 16), "short");
        let ascii = "x".repeat(20000);
        let cut = truncate_tool_output("web_fetch", &ascii, MAX_TOOL_OUTPUT);
        assert!(cut.starts_with("\nThe output of your call to web_fetch was too long to be displayed.\nHere is a truncated version:\n<START_TOOL_OUTPUT>\nxxx"));
        assert!(cut.ends_with("xxx\n<END_TOOL_OUTPUT>\n"));
        assert_eq!(cut.matches('x').count(), MAX_TOOL_OUTPUT);
        // Python: 'a'*10 + 'é'*20000 + 'b'*10 gives 8338 characters, as Inspect cuts it.
        let mixed = format!("{}{}{}", "a".repeat(10), "é".repeat(20000), "b".repeat(10));
        assert_eq!(truncate_tool_output("web_fetch", &mixed, MAX_TOOL_OUTPUT).chars().count(), 8338);
    }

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
            .put_page(&PageRecord {
                url: url.into(),
                status: 200,
                document: Some(body.clone()),
                title: Some("Long".into()),
                content_type: Some("text/html".into()),
                html: None,
                final_url: None,
                recorded_at: "2026-12-15T00:00:00+00:00".into(),
            })
            .unwrap();
        let folder = recall();
        let environment = folder.load();
        let tools = WebTools::new(Arc::new(World::new(environment, Variant::Control, snapshot, None)));
        let call: ToolUseBlock = serde_json::from_value(json!({"type": "tool_use", "id": "t1", "name": "web_fetch", "input": {"url": url}})).unwrap();
        let text = tools.execute(&call).await.unwrap();
        assert!(text.len() > MAX_TOOL_OUTPUT && !text.contains("too long to be displayed"));
        assert!(text.contains(&body.trim_end().replace('\n', "\\n")[..1000]));
    }

    #[test]
    fn arguments_are_checked_like_inspect() {
        assert_eq!(check_arguments(&json!({"query": "q"}), "query"), Ok("q"));
        assert_eq!(check_arguments(&json!({}), "query").unwrap_err(), "Found 1 validation errors parsing tool input arguments:\n- 'query' is a required property");
        assert_eq!(
            check_arguments(&json!({"url": 5, "x": 1}), "url").unwrap_err(),
            "Found 2 validation errors parsing tool input arguments:\n- 5 is not of type 'string'\n- Additional properties are not allowed ('x' was unexpected)"
        );
        // Values are spelled as Python's jsonschema spells them, floats as `repr` does.
        assert_eq!(check_arguments(&json!({"query": 1e16}), "query").unwrap_err(), "Found 1 validation errors parsing tool input arguments:\n- 1e+16 is not of type 'string'");
        assert_eq!(check_arguments(&json!({"query": [0.5, null]}), "query").unwrap_err(), "Found 1 validation errors parsing tool input arguments:\n- [0.5, None] is not of type 'string'");
    }
}
