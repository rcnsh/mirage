//! The tool definitions and result text are what Inspect sent the model for the Python tools.

use mirage_core::tools::{dump_result, web_fetch_tool, web_search_tool};
use serde_json::json;

/// `json.dumps(result, ensure_ascii=False, indent=1)` for the same value, from Python.
#[test]
fn dump_result_is_byte_identical_to_python() {
    let value = json!([
        {"type": "web_search_result", "title": "Café “x” \u{2028} \u{7f}", "url": "https://x.org", "page_age": null, "content": "a\nb\t\"q\" \\ \u{1}"},
        {"e": [], "f": {}, "n": 12, "b": true},
    ]);
    let python = "[\n {\n  \"type\": \"web_search_result\",\n  \"title\": \"Café “x” \u{2028} \u{7f}\",\n  \"url\": \"https://x.org\",\n  \"page_age\": null,\n  \"content\": \"a\\nb\\t\\\"q\\\" \\\\ \\u0001\"\n },\n {\n  \"e\": [],\n  \"f\": {},\n  \"n\": 12,\n  \"b\": true\n }\n]";
    assert_eq!(dump_result(&value), python);
}

/// What Inspect's Anthropic provider sends for the Python `web_search` / `web_fetch` tools
/// (`ToolParam(name, description, input_schema=json_schema_dump(parameters))`), printed from Python.
#[test]
fn tool_definitions_match_inspect() {
    let inspect = r#"[
  {
    "name": "web_search",
    "description": "Search the web for up-to-date information. Returns results with each page's title, URL, age and content.",
    "input_schema": {
      "type": "object",
      "properties": {
        "query": {
          "type": "string",
          "description": "The search query."
        }
      },
      "required": [
        "query"
      ],
      "additionalProperties": false
    }
  },
  {
    "name": "web_fetch",
    "description": "Fetch the full contents of a web page or document at a URL, returned as text.",
    "input_schema": {
      "type": "object",
      "properties": {
        "url": {
          "type": "string",
          "description": "The URL to fetch."
        }
      },
      "required": [
        "url"
      ],
      "additionalProperties": false
    }
  }
]"#;
    assert_eq!(serde_json::to_string_pretty(&json!([web_search_tool(), web_fetch_tool()])).unwrap(), inspect);
}
