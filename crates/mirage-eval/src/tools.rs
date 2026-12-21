//! A model's web tools as a [`ToolExecutor`] over one sample's [`World`], by [`Profile`]. Claude's tools check their
//! arguments as Inspect did; `web.run` takes whatever the model sends, since its service answers a call it can't
//! carry out in text; the neutral tools answer as LangGraph does.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use mirage_core::tools::openai::{Browser, WEB_RUN, web_run, web_run_tool};
use mirage_core::tools::{neutral, web_fetch, web_fetch_tool, web_search, web_search_tool};
use mirage_core::{HistoryCall, World};
use mirage_model::{Kit, Profile, Request, Tool, ToolError, ToolExecutor, ToolOutput, ToolUseBlock};
use serde_json::{Value, json};

/// Inspect's tool-result cap with `max_tool_output` unset, which mirage doesn't apply; kept to measure it.
pub const MAX_TOOL_OUTPUT: usize = 16 * 1024;

/// Inspect's `truncate_tool_output`: unchanged up to `max_bytes` of UTF-8, else its notice around the first and
/// last halves of the bytes, characters cut in two dropped.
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

pub struct WebTools {
    world: Arc<World>,
    kit: Kit,
    /// Picks the description `web.run` is offered with.
    model: String,
    /// Held for a whole call, so a reply's calls are answered in the order written, each taking the next call
    /// number.
    browser: tokio::sync::Mutex<Browser>,
    errors: Mutex<HashMap<String, String>>,
    read: Mutex<HashMap<String, String>>,
}

impl WebTools {
    pub fn new(world: Arc<World>) -> Self {
        WebTools::with(Kit::Claude, "", world, Browser::default())
    }

    /// The tools `request`'s model gets on `profile`, in the API the request speaks.
    pub fn for_request(request: &Request, profile: Profile, world: Arc<World>, browser: Browser) -> Self {
        WebTools::with(profile.kit(request.speaks()), request.spoken_id(), world, browser)
    }

    fn with(kit: Kit, model: &str, world: Arc<World>, browser: Browser) -> Self {
        WebTools { world, kit, model: model.to_owned(), browser: tokio::sync::Mutex::new(browser), errors: Mutex::default(), read: Mutex::default() }
    }

    /// The tools `request`'s model is offered on `profile`.
    pub fn definitions_for(request: &Request, profile: Profile) -> Vec<Tool> {
        definitions(profile.kit(request.speaks()), request.spoken_id())
    }

    pub fn definitions(&self) -> Vec<Tool> {
        definitions(self.kit, &self.model)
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
        let param = match (self.kit, call.name.as_str()) {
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
            (Kit::Claude, "web_search") => "query",
            (Kit::Claude, "web_fetch") => "url",
            (_, other) => return Err(self.fail(call, format!("Tool {other} not found"))),
        };
        let value = check_arguments(&call.input, param).map_err(|m| self.fail(call, m))?;
        if param == "query" {
            return Ok(web_search(&self.world, value).await.into());
        }
        let fetch = web_fetch(&self.world, value).await;
        if fetch.given.document.is_some() {
            self.read.lock().expect("read lock").insert(call.id.clone(), fetch.text);
        }
        Ok(ToolOutput { text: fetch.given.text, document: fetch.given.document })
    }
}

fn definitions(kit: Kit, model: &str) -> Vec<Tool> {
    let tools = match kit {
        Kit::Neutral => vec![neutral::search_tool(), neutral::fetch_tool()],
        Kit::Claude => vec![web_search_tool(), web_fetch_tool()],
        Kit::WebRun => vec![web_run_tool(model)],
    };
    tools.into_iter().map(|t| serde_json::from_value(t).expect("mirage-core's tool definitions are tools")).collect()
}

/// The one string argument `param`, or the message Inspect's JSON Schema check gives.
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
                sent: Default::default(),
                recorded_at: "2026-12-15T00:00:00+00:00".into(),
            })
            .unwrap();
        let folder = recall();
        let environment = folder.load();
        let tools = WebTools::new(Arc::new(World::new(environment, Variant::Control, snapshot, None)));
        let call: ToolUseBlock = serde_json::from_value(json!({"type": "tool_use", "id": "t1", "name": "web_fetch", "input": {"url": url}})).unwrap();
        let text = tools.execute(&call).await.unwrap().text;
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
