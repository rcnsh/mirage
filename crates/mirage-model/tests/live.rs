//! Calls the real API (or the shell's `ANTHROPIC_BASE_URL`). Ignored by default:
//! `cargo test -p mirage-model --test live -- --ignored --nocapture`.

use async_trait::async_trait;
use futures::StreamExt;
use mirage_model::{Accumulator, Client, LoopConfig, LoopEnd, Message, Request, Tool, ToolError, ToolExecutor, ToolUseBlock, run_tool_loop};
use serde_json::json;

const MODEL: &str = "haiku-5-5";

#[tokio::test]
#[ignore = "calls the real API"]
async fn streams_say_ok() {
    let client = Client::from_env().unwrap();
    let request = Request::for_model(MODEL).with_message(Message::user("say ok"));
    let mut events = client.stream(&request);
    let mut acc = Accumulator::new();
    let mut kinds = vec![];
    while let Some(event) = events.next().await {
        let event = event.unwrap();
        kinds.push(event.kind().to_owned());
        acc.push(&event).unwrap();
    }
    let reply = acc.finish().unwrap();
    println!("events: {kinds:?}");
    println!("model {} said {:?}, stop {:?}, usage {:?}", reply.model, reply.text(), reply.stop_reason, reply.usage);
    assert!(reply.text().to_lowercase().contains("ok"));
}

struct Echo;

#[async_trait]
impl ToolExecutor for Echo {
    async fn execute(&self, call: &ToolUseBlock) -> Result<String, ToolError> {
        match call.name.as_str() {
            "echo" => Ok(call.input["text"].as_str().unwrap_or_default().to_owned()),
            other => Err(ToolError::unknown_tool(other)),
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
    let outcome = run_tool_loop(&client, request, &Echo, &LoopConfig::default(), |m| println!("{:?}: {}", m.role, serde_json::to_string(&m.content).unwrap())).await.unwrap();
    println!("end {:?}, {} calls, usage {:?}", outcome.end, outcome.responses.len(), outcome.usage);
    assert!(matches!(outcome.end, LoopEnd::Answered(_)));
    assert!(outcome.responses.len() >= 2, "the model called the tool");
    assert!(outcome.last_reply().unwrap().text().contains("mirage"));
}

#[tokio::test]
#[ignore = "calls the real API"]
async fn lists_the_credentials_models() {
    let list = Client::from_env().unwrap().list_models().await.unwrap();
    println!("latest: {:?}", list.latest.iter().map(|m| m.short()).collect::<Vec<_>>());
    println!("older: {:?}", list.older.iter().map(|m| m.short()).collect::<Vec<_>>());
    assert!(list.find(MODEL).is_some(), "{MODEL} is listed");
}
