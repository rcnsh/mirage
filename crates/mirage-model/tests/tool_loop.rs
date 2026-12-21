//! The tool loop over a scripted model.

use std::time::Duration;

use async_trait::async_trait;
use mirage_model::types::{Content, ToolResultBlock};
use mirage_model::{
    CONTENT_FILTER_REFUSAL, ContentBlock, DEFAULT_REPLY, Error, LoopConfig, LoopEnd, Message, Request, Response, Role, ScriptedModel, StopReason, Tool, ToolError, ToolExecutor, ToolUseBlock,
    run_tool_loop,
};
use serde_json::json;

/// `echo` returns its `text`; `fail` fails; `file` hands over a PDF; `wait` waits for a second `wait` call to arrive, so it only
/// finishes when calls run concurrently; anything else is unknown.
struct Tools {
    barrier: tokio::sync::Barrier,
}

impl Tools {
    fn new() -> Self {
        Tools { barrier: tokio::sync::Barrier::new(2) }
    }
}

#[async_trait]
impl ToolExecutor for Tools {
    async fn execute(&self, call: &ToolUseBlock) -> Result<mirage_model::ToolOutput, ToolError> {
        match call.name.as_str() {
            "echo" => Ok(call.input["text"].as_str().unwrap_or_default().into()),
            "fail" => Err(ToolError::new("The page could not be fetched.")),
            "file" => Ok(mirage_model::ToolOutput { text: "about the file".into(), document: Some(pdf()) }),
            "wait" => {
                self.barrier.wait().await;
                Ok(format!("waited {}", call.id).into())
            }
            other => Err(ToolError::unknown_tool(other)),
        }
    }
}

fn pdf() -> serde_json::Value {
    json!({"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "JVBERi0="}})
}

fn call(id: &str, name: &str, text: &str) -> ToolUseBlock {
    ToolUseBlock::new(id, name, json!({"text": text}))
}

fn request() -> Request {
    let echo = Tool::custom("echo", "Echo text.", json!({"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}));
    Request::for_model("haiku-5-5").with_system("You are terse.").with_tools(vec![echo]).with_message(Message::user("go"))
}

fn result_blocks(message: &Message) -> Vec<ToolResultBlock> {
    message
        .blocks()
        .into_iter()
        .map(|b| match b {
            ContentBlock::ToolResult(r) => r,
            other => panic!("not a tool result: {other:?}"),
        })
        .collect()
}

async fn run(model: &ScriptedModel, config: &LoopConfig) -> (Result<mirage_model::LoopOutcome, mirage_model::LoopError>, Vec<Message>) {
    let mut heard = vec![];
    let outcome = run_tool_loop(model, request(), &Tools::new(), config, |m| heard.push(m.clone())).await;
    (outcome, heard)
}

#[tokio::test]
async fn calls_a_tool_then_answers() {
    let model = ScriptedModel::new([Response::tool_calls(vec![call("t1", "echo", "hello")]), Response::text_reply("It said hello.")]);
    let (outcome, heard) = run(&model, &LoopConfig::default()).await;
    let outcome = outcome.unwrap();

    assert_eq!(outcome.end, LoopEnd::Answered(Some(StopReason::EndTurn)));
    assert_eq!(outcome.end.stop_reason(), "stop");
    assert_eq!(outcome.messages.iter().map(|m| m.role).collect::<Vec<_>>(), [Role::Assistant, Role::User, Role::Assistant]);
    assert_eq!(heard, outcome.messages, "on_message hears every message, in order");
    assert_eq!(outcome.last_reply().unwrap().text(), "It said hello.");

    let results = result_blocks(&outcome.messages[1]);
    assert_eq!(
        serde_json::to_value(ContentBlock::ToolResult(results[0].clone())).unwrap(),
        json!({"type": "tool_result", "tool_use_id": "t1", "content": [{"type": "text", "text": "hello"}], "is_error": false})
    );

    let requests = model.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].messages.len(), 3, "the user prompt, the call and its result");
    // Each call goes out with Inspect's cache breakpoints (the lookback mark lands on the call, the
    // second-to-last block); the messages kept are unmarked.
    assert_eq!(requests[1].cache_control, Some(json!({"type": "ephemeral"})));
    let ContentBlock::ToolUse(sent_call) = &requests[1].messages[1].blocks()[0] else { panic!() };
    assert_eq!(sent_call.extra["cache_control"], json!({"type": "ephemeral"}));
    assert_eq!(requests[1].messages[2], outcome.messages[1]);
    assert!(serde_json::to_string(&outcome.messages).unwrap().find("cache_control").is_none());
}

#[tokio::test]
async fn a_file_a_tool_hands_over_follows_its_text_in_the_result() {
    let model = ScriptedModel::new([Response::tool_calls(vec![call("t1", "file", "")]), Response::text_reply("Read it.")]);
    let (outcome, _) = run(&model, &LoopConfig::default()).await;
    let sent = serde_json::to_value(&model.requests()[1].messages[2]).unwrap();
    assert_eq!(sent["content"], json!([{"type": "tool_result", "tool_use_id": "t1", "content": [{"type": "text", "text": "about the file"}, pdf()], "is_error": false}]));
    assert_eq!(outcome.unwrap().messages[1], serde_json::from_value(sent).unwrap(), "and it reads back as it was sent");
}

#[tokio::test]
async fn several_calls_in_one_turn_run_together_and_answer_in_order() {
    let model = ScriptedModel::new([Response::tool_calls(vec![call("a", "wait", ""), call("b", "echo", "second"), call("c", "wait", "")]), Response::text_reply("done")]);
    let (outcome, _) = tokio::time::timeout(Duration::from_secs(5), run(&model, &LoopConfig::default())).await.expect("the two waits only meet if the calls run concurrently");
    let outcome = outcome.unwrap();
    let results = result_blocks(&outcome.messages[1]);
    assert_eq!(results.iter().map(|r| r.tool_use_id.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
    assert_eq!(outcome.messages.len(), 3, "one user message holds all three results");
    let texts: Vec<String> = outcome.messages[1].blocks().iter().map(|b| serde_json::to_value(b).unwrap()["content"][0]["text"].as_str().unwrap().to_owned()).collect();
    assert_eq!(texts, ["waited a", "second", "waited c"]);
}

#[tokio::test]
async fn tool_errors_go_back_to_the_model_as_is_error_results() {
    let model = ScriptedModel::new([Response::tool_calls(vec![call("t1", "fail", ""), call("t2", "missing", ""), call("t3", "echo", "")]), Response::text_reply("The fetch failed.")]);
    let (outcome, _) = run(&model, &LoopConfig::default()).await;
    let outcome = outcome.unwrap();
    let results = result_blocks(&outcome.messages[1]);
    assert_eq!(
        serde_json::to_value(ContentBlock::ToolResult(results[0].clone())).unwrap(),
        json!({"type": "tool_result", "tool_use_id": "t1", "content": "The page could not be fetched.", "is_error": true})
    );
    assert_eq!(results[1].content, Some(Content::Text("Tool missing not found".into())));
    assert_eq!(results[1].is_error, Some(true));
    assert_eq!(serde_json::to_value(ContentBlock::ToolResult(results[2].clone())).unwrap()["content"], json!([{"type": "text", "text": "(no content)"}]), "empty output, as Inspect sends it");
    assert_eq!(outcome.end.stop_reason(), "stop");
}

#[tokio::test]
async fn the_call_limit_cuts_off_a_model_that_keeps_calling() {
    let model = ScriptedModel::new((0..10).map(|i| Response::tool_calls(vec![call(&format!("t{i}"), "echo", "again")])));
    let (outcome, heard) = run(&model, &LoopConfig { max_model_calls: 3, ..LoopConfig::default() }).await;
    let outcome = outcome.unwrap();
    assert_eq!(outcome.end, LoopEnd::MaxModelCalls);
    assert_eq!(outcome.end.stop_reason(), "max_model_calls");
    assert_eq!(model.requests().len(), 3);
    assert_eq!(outcome.responses.len(), 3);
    assert_eq!(heard.len(), 6, "three calls and three sets of results");
}

#[tokio::test]
async fn the_loop_adds_up_every_calls_usage() {
    let mut first = Response::tool_calls(vec![call("t1", "echo", "x")]);
    first.usage.input_tokens = 60;
    let mut second = Response::tool_calls(vec![call("t2", "echo", "y")]);
    second.usage.input_tokens = 50;
    second.usage.cache_read_input_tokens = Some(10);
    let model = ScriptedModel::new([first, second, Response::text_reply("done")]);
    let (outcome, _) = run(&model, &LoopConfig::default()).await;
    let outcome = outcome.unwrap();
    assert!(matches!(outcome.end, LoopEnd::Answered(_)));
    assert_eq!(outcome.usage.total(), 120);
    assert_eq!(outcome.messages.len(), 5, "call, result, call, result, answer");
}

#[tokio::test]
async fn a_filtered_reply_becomes_inspects_refusal() {
    let model = ScriptedModel::with_results([
        Ok(Response::tool_calls(vec![call("t1", "echo", "x")])),
        Err(Error::ContentFiltered { message: "Output blocked by content filtering policy".into(), usage: None, partial: Vec::new() }),
    ]);
    let (outcome, heard) = run(&model, &LoopConfig::default()).await;
    let outcome = outcome.unwrap();
    assert!(matches!(&outcome.end, LoopEnd::ContentFiltered { message, .. } if message == "Output blocked by content filtering policy"));
    assert_eq!(outcome.end.stop_reason(), "content_filter");
    assert_eq!(heard.last().unwrap().text(), CONTENT_FILTER_REFUSAL);
    assert_eq!(heard.last().unwrap().role, Role::Assistant);
}

#[tokio::test]
async fn a_model_error_returns_what_came_before() {
    let model = ScriptedModel::with_results([Ok(Response::tool_calls(vec![call("t1", "echo", "x")])), Err(Error::Stream("connection reset".into()))]);
    let (outcome, _) = run(&model, &LoopConfig::default()).await;
    let err = outcome.unwrap_err();
    assert!(matches!(*err.error, Error::Stream(_)));
    assert_eq!(err.messages.len(), 2);
    assert_eq!(err.responses.len(), 1);
}

#[tokio::test]
async fn pause_turn_is_sent_back_to_continue() {
    let paused = Response::new(vec![ContentBlock::text("Searching...")], StopReason::PauseTurn);
    let model = ScriptedModel::new([paused, Response::text_reply("Found it.")]);
    let (outcome, _) = run(&model, &LoopConfig::default()).await;
    let outcome = outcome.unwrap();
    assert_eq!(model.requests().len(), 2);
    assert_eq!(model.requests()[1].messages.last().unwrap().text(), "Searching...");
    assert_eq!(outcome.end, LoopEnd::Answered(Some(StopReason::EndTurn)));
}

#[tokio::test]
async fn the_scripted_model_answers_its_default_on_the_requests_model_once_its_script_runs_out() {
    let model = ScriptedModel::new([]);
    let outcome = run_tool_loop(&model, request(), &Tools::new(), &LoopConfig::default(), |_| {}).await.unwrap();
    assert_eq!(outcome.last_reply().unwrap().text(), DEFAULT_REPLY);
    assert_eq!(outcome.responses[0].model, "claude-haiku-5-5");
}

#[tokio::test]
async fn caching_can_be_turned_off() {
    let model = ScriptedModel::new([]);
    let (_, _) = run(&model, &LoopConfig { prompt_caching: false, ..LoopConfig::default() }).await;
    assert_eq!(model.requests()[0], request());
}

#[tokio::test]
async fn an_empty_system_prompt_is_never_sent() {
    for prompt_caching in [true, false] {
        let model = ScriptedModel::new([]);
        let request = request().with_system("");
        run_tool_loop(&model, request, &Tools::new(), &LoopConfig { prompt_caching, ..LoopConfig::default() }, |_| {}).await.unwrap();
        assert_eq!(model.requests()[0].system, None, "prompt_caching {prompt_caching}");
    }
}
