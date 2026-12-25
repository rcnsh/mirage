//! Calls the real APIs: Anthropic's (or the shell's `ANTHROPIC_BASE_URL`), and OpenAI's in the tests named
//! `openai_…`, which need `OPENAI_API_KEY`. Ignored by default, and each fails without its credentials:
//! `cargo test -p mirage-model --test it -- --ignored live:: --nocapture` (`live::openai` in place of `live::` runs
//! only OpenAI's, which spend two calls on `gpt-6-luna`).

use async_trait::async_trait;
use mirage_model::{Client, ContentBlock, LoopConfig, LoopEnd, Message, Request, Tool, ToolError, ToolExecutor, ToolUseBlock, openai, run_tool_loop};
use serde_json::{Value, json};

use crate::common::CannedWeb;

const MODEL: &str = "haiku-5-5";
const OPENAI_MODEL: &str = "gpt-6-luna";

#[tokio::test]
#[ignore = "calls the real API"]
async fn streams_say_ok() {
    let client = Client::from_env().unwrap();
    let request = Request::for_model(MODEL).with_message(Message::user("say ok"));
    let reply = client.create_streamed(&request).await.unwrap();
    println!("model {} said {:?}, stop {:?}, usage {:?}", reply.model, reply.text(), reply.stop_reason, reply.usage);
    assert!(reply.text().to_lowercase().contains("ok"));
}

struct Echo;

#[async_trait]
impl ToolExecutor for Echo {
    async fn execute(&self, call: &ToolUseBlock) -> Result<mirage_model::ToolOutput, ToolError> {
        match call.name.as_str() {
            "echo" => Ok(call.input["text"].as_str().unwrap_or_default().into()),
            other => Err(ToolError::new(format!("Tool {other} not found"))),
        }
    }
}

#[tokio::test]
#[ignore = "calls the real API"]
async fn runs_a_tool_loop() {
    let client = Client::from_env().unwrap();
    let echo = Tool::custom(
        "echo",
        "Returns the text it is given.",
        json!({"type": "object", "properties": {"text": {"type": "string", "description": "The text to echo."}}, "required": ["text"], "additionalProperties": false}),
    );
    let request = Request::for_model(MODEL).with_tools(vec![echo]).with_message(Message::user("Call the echo tool with the text \"mirage\", then tell me what it returned."));
    let mut heard = vec![];
    let end = run_tool_loop(&client, request, &Echo, &LoopConfig::default(), |m| heard.push(m.clone())).await.unwrap();
    println!("end {end:?}: {}", serde_json::to_string(&heard).unwrap());
    assert!(matches!(end, LoopEnd::Answered(_)));
    assert!(heard.len() >= 3, "the model called the tool");
    assert!(heard.last().unwrap().text().contains("mirage"));
}

#[tokio::test]
#[ignore = "calls the real API"]
async fn lists_the_credentials_models() {
    let list = Client::from_env().unwrap().list_models().await.unwrap();
    println!("latest: {:?}", list.latest.iter().map(|m| m.short()).collect::<Vec<_>>());
    println!("older: {:?}", list.older.iter().map(|m| m.short()).collect::<Vec<_>>());
    assert!(list.find(MODEL).is_some(), "{MODEL} is listed");
}

/// The model's own search tool, declared with the schema the API reserves the name for (the recorded one), on a
/// two-round loop: the call, then the answer read from the result. Proves the request the client writes, the
/// stream it reads, and the reply it sends back against the real API.
#[tokio::test]
#[ignore = "calls the real OpenAI API"]
async fn openai_runs_a_web_run_tool_loop() {
    let client = openai::Client::from_env().expect("OPENAI_API_KEY");
    let fixture: Value = serde_json::from_str(include_str!("../../../../tests/fixtures/openai_responses.json")).unwrap();
    let function = &fixture["tools"][0]["tools"][0];
    let web_run = Tool::custom("web.run", function["description"].as_str().unwrap(), function["parameters"].clone());
    let request = Request::for_model(OPENAI_MODEL)
        .with_system("You answer in one short sentence.")
        .with_tools(vec![web_run])
        .with_message(Message::user("Search the web for the mirage test word, then tell me the word the search result gives."));
    let mut heard = vec![];
    let end = run_tool_loop(&client, request, &CannedWeb, &LoopConfig::default(), |m| heard.push(m.clone())).await.unwrap();
    println!("end {end:?}: {}", serde_json::to_string(&heard).unwrap());
    assert!(matches!(end, LoopEnd::Answered(_)));
    assert!(heard.len() >= 3, "the model called the tool");
    let blocks = heard[0].blocks();
    let call = blocks.iter().find_map(|b| if let ContentBlock::ToolUse(call) = b { Some(call) } else { None }).expect("a call in the first reply");
    assert_eq!(call.name, "web.run");
    assert_eq!(call.extra[openai::ITEM]["namespace"], "web", "the call keeps the item it came as");
    assert!(heard.last().unwrap().text().to_lowercase().contains("heliotrope"));
}

#[tokio::test]
#[ignore = "calls the real OpenAI API"]
async fn openai_lists_the_keys_models() {
    let list = openai::Client::from_env().expect("OPENAI_API_KEY").list_models().await.unwrap();
    println!("latest: {:?}", list.latest.iter().map(|m| m.short()).collect::<Vec<_>>());
    println!("older: {:?}", list.older.iter().map(|m| m.short()).collect::<Vec<_>>());
    assert!(list.find(OPENAI_MODEL).is_some(), "{OPENAI_MODEL} is listed");
}
