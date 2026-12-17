//! The tool definitions and result text are what Inspect sent the model for the Python tools,
//! and `web.run`'s definition is OpenAI's own.

use mirage_core::tools::openai::{WEB_RUN, web_run_tool};
use mirage_core::tools::{dump_result, web_fetch_tool, web_search_tool};
use serde_json::{Value, json};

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

/// `web.run` is OpenAI's own tool: the schema the API accepts under that name and no other, and
/// the description Codex gives the model, the long one for the models Codex names.
#[test]
fn web_run_is_openais_tool_word_for_word() {
    let vendored = |file: &str| std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tools/openai").join(file)).unwrap();
    let schema: Value = serde_json::from_str(&vendored("web_run_schema.json")).unwrap();
    let (long, compact) = (vendored("web_run_description.md"), vendored("web_run_compact_description.md"));
    assert!(long.contains("## Usage hints") && !compact.contains("## Usage hints"));
    for (model, description) in [("gpt-6-luna", &long), ("openai/gpt-6.1-terra", &long), ("gpt-5.6-sol", &long), ("gpt-5.5", &compact), ("openai/gpt-6-nova", &compact), ("", &compact)] {
        let tool = web_run_tool(model);
        assert_eq!(tool, json!({"name": "web.run", "description": description, "input_schema": schema}), "{model}");
        assert_eq!(tool.as_object().unwrap().keys().collect::<Vec<_>>(), ["name", "description", "input_schema"], "mirage's tool form, as Claude's tools are");
    }
    assert_eq!(WEB_RUN, "web.run");
    // The commands the clone answers are the schema's.
    let commands: Vec<&String> = schema["properties"].as_object().unwrap().keys().collect();
    assert_eq!(commands, ["click", "find", "image_query", "open", "response_length", "screenshot", "search_query"]);
    assert_eq!(schema["properties"]["open"]["items"]["required"], json!(["ref_id"]));
}
