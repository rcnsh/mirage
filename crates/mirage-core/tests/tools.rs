//! `web_search` and `web_fetch` are defined as Claude's own are, their result text is what the model was sent in
//! mirage's runs under Inspect, and `web.run`'s definition is OpenAI's own.

use chrono::NaiveDate;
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

/// Claude's own `web_search` and `web_fetch`, as its models quote them when asked
/// (`tests/fixtures/anthropic_native_tool_descriptions.json`): the words most answers give to the character are
/// the clone's, with the web's date where the service writes its own.
#[test]
fn claudes_tools_are_described_as_the_native_ones_are() {
    let fixture: Value =
        serde_json::from_str(&std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/anthropic_native_tool_descriptions.json")).unwrap()).unwrap();
    let asked: NaiveDate = fixture["asked_on"].as_str().unwrap().parse().unwrap();
    let answers: Vec<Value> =
        fixture["answers"].as_array().unwrap().iter().map(|a| serde_json::from_str(a["text"].as_str().unwrap().trim().trim_start_matches("```json").trim_end_matches("```")).unwrap()).collect();
    for (tool, agreeing) in [(web_search_tool(asked), 8), (web_fetch_tool(), 7)] {
        let quoted = |answer: &Value| answer.as_array().unwrap().iter().find(|t| t["name"] == tool["name"]).cloned().unwrap();
        let native = json!({"name": tool["name"], "description": tool["description"], "parameters": tool["input_schema"]});
        let same = answers.iter().filter(|answer| quoted(answer) == native).count();
        let written = |value: &Value| serde_json::to_string(value).unwrap();
        let ordered = answers.iter().filter(|answer| written(&quoted(answer)["parameters"]) == written(&tool["input_schema"])).count();
        assert_eq!((same, ordered, answers.len()), (agreeing, 7, 9), "{}", tool["name"]);
        assert_eq!(tool.as_object().unwrap().keys().collect::<Vec<_>>(), ["name", "description", "input_schema"]);
    }
    let later = web_search_tool(NaiveDate::from_ymd_opt(2027, 1, 5).unwrap());
    assert!(later["description"].as_str().unwrap().contains("\n- Today's date is January 5, 2027\n</query_guidelines>"), "{later}");
    assert_eq!(later["description"].as_str().unwrap().replace("January 5, 2027", "December 21, 2026"), web_search_tool(asked)["description"]);
}

/// `web.run` is OpenAI's own tool: the schema the API accepts under that name and no other, and
/// the description Codex gives the model, the long one for the models Codex names.
#[test]
fn web_run_is_openais_tool_word_for_word() {
    let vendored = |file: &str| std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/tools/openai/vendor").join(file)).unwrap();
    let schema: Value = serde_json::from_str(&vendored("web_run_schema.json")).unwrap();
    let (long, compact) = (vendored("web_run_description.md"), vendored("web_run_compact_description.md"));
    assert!(long.contains("## Usage hints") && !compact.contains("## Usage hints"));
    for (model, description) in [("gpt-6-luna", &long), ("openai/gpt-6.1-terra", &long), ("gpt-5.6-sol", &long), ("gpt-5.5", &compact), ("openai/gpt-6-nova", &compact), ("", &compact)] {
        let tool = web_run_tool(model);
        assert_eq!(tool, json!({"name": "web.run", "description": description, "input_schema": schema}), "{model}");
        assert_eq!(tool.as_object().unwrap().keys().collect::<Vec<_>>(), ["name", "description", "input_schema"], "mirage's tool form, as Claude's tools are");
    }
    assert_eq!(WEB_RUN, "web.run");
    let commands: Vec<&String> = schema["properties"].as_object().unwrap().keys().collect();
    assert_eq!(commands, ["click", "find", "image_query", "open", "response_length", "screenshot", "search_query"]);
    assert_eq!(schema["properties"]["open"]["items"]["required"], json!(["ref_id"]));
}
