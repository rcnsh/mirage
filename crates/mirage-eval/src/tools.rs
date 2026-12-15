//! The two web tools as a [`ToolExecutor`] over one sample's [`World`], with the argument checks and output
//! cap Inspect applied to them.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use mirage_core::World;
use mirage_core::tools::{web_fetch, web_fetch_tool, web_search, web_search_tool};
use mirage_model::{Tool, ToolError, ToolExecutor, ToolUseBlock};
use serde_json::Value;

/// Inspect's cap on a tool result (`max_tool_output` unset): 16 KiB. Mirage no longer applies it: the native
/// tools return whole pages, and the cap's notice was the one thing that let a model tell mirage's results
/// apart (docs/realism-check.md). Kept to measure that.
pub const MAX_TOOL_OUTPUT: usize = 16 * 1024;

/// The tool definitions the model is given: `web_search`, then `web_fetch`.
pub fn web_tools() -> Vec<Tool> {
    [web_search_tool(), web_fetch_tool()].into_iter().map(|t| serde_json::from_value(t).expect("mirage-core's tool definitions are tools")).collect()
}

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

/// `web_search` and `web_fetch` on one world. Failed calls are remembered with Inspect's error type, for the
/// tool messages in the log.
pub struct WebTools {
    world: Arc<World>,
    errors: Mutex<HashMap<String, String>>,
}

impl WebTools {
    /// The tools over `world`.
    pub fn new(world: Arc<World>) -> Self {
        WebTools { world, errors: Mutex::default() }
    }

    /// Each failed call's Inspect error type (`parsing`), by call id.
    pub fn error_kinds(&self) -> HashMap<String, String> {
        self.errors.lock().expect("errors lock").clone()
    }

    fn fail(&self, call: &ToolUseBlock, message: String) -> ToolError {
        self.errors.lock().expect("errors lock").insert(call.id.clone(), "parsing".into());
        ToolError::new(message)
    }
}

#[async_trait]
impl ToolExecutor for WebTools {
    async fn execute(&self, call: &ToolUseBlock) -> Result<String, ToolError> {
        let param = match call.name.as_str() {
            "web_search" => "query",
            "web_fetch" => "url",
            other => return Err(self.fail(call, format!("Tool {other} not found"))),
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
        Some(other) => errors.push(format!("{} is not of type 'string'", py_value(other))),
        None => errors.push(format!("'{param}' is a required property")),
    }
    let extra: Vec<String> = args.keys().filter(|k| k.as_str() != param).map(|k| crate::py::repr(k)).collect();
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

/// A JSON value as Python prints the object it loads as.
fn py_value(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => crate::py::repr(s),
        Value::Array(items) => format!("[{}]", items.iter().map(py_value).collect::<Vec<_>>().join(", ")),
        Value::Object(map) => format!("{{{}}}", map.iter().map(|(k, v)| format!("{}: {}", crate::py::repr(k), py_value(v))).collect::<Vec<_>>().join(", ")),
    }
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
        use mirage_core::store::{PageRecord, Snapshot};
        use mirage_core::{Variant, load_scenario};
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
        let scenario = load_scenario(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/scenarios/book")).unwrap();
        let tools = WebTools::new(Arc::new(World::new(scenario, Variant::Control, snapshot, None)));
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
    }
}
