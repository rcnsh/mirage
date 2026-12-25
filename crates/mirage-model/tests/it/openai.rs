//! The Responses API translation against real exchanges (`tests/fixtures/openai_responses.json`): what a request
//! is written as, what a reply is read as, and that a reply sent back is the items the API sent.

use mirage_model::openai::{self, ITEM};
use mirage_model::types::{TextBlock, ThinkingBlock};
use mirage_model::{ContentBlock, Error, Message, Provider, Request, Response, SseDecoder, StopReason, Tool, ToolUseBlock, tool_result};
use serde_json::{Value, json};

const MODEL: &str = "gpt-6-luna";

fn fixture() -> Value {
    serde_json::from_str(include_str!("../../../../tests/fixtures/openai_responses.json")).unwrap()
}

fn web_run(fixture: &Value) -> Tool {
    let function = &fixture["tools"][0]["tools"][0];
    Tool::custom("web.run", function["description"].as_str().unwrap(), function["parameters"].clone())
}

/// The reply a stream's bytes hold, read `chunk` bytes at a time.
fn streamed(sse: &str, chunk: usize) -> Result<Response, Error> {
    let mut decoder = SseDecoder::new();
    let mut events = openai::Accumulator::new();
    for bytes in sse.as_bytes().chunks(chunk) {
        for frame in decoder.push(bytes) {
            events.push(&frame)?;
        }
    }
    if let Some(frame) = decoder.finish() {
        events.push(&frame)?;
    }
    openai::reply(&events.finish()?, MODEL)
}

fn last_response(sse: &str) -> Value {
    let data = sse.trim_end().rsplit("\ndata: ").next().unwrap();
    serde_json::from_str::<Value>(data).unwrap()["response"].clone()
}

fn first_text(message: &Value) -> &str {
    message["content"][0]["text"].as_str().unwrap()
}

fn request(fixture: &Value, messages: Vec<Message>) -> Request {
    let mut request = Request::for_model(MODEL).with_tools(vec![web_run(fixture)]);
    request.messages = messages;
    request
}

#[test]
fn a_request_is_the_body_the_api_took() {
    let fixture = fixture();
    let prompt = first_text(&fixture["streamed"][0]["input"][0]);
    let request = request(&fixture, vec![Message::user(prompt)]).with_system("Be brief.");
    assert_eq!(request.provider, Provider::OpenAi);
    let body = openai::body(&request);
    assert_eq!(body["model"], MODEL);
    assert_eq!(body["instructions"], "Be brief.");
    assert_eq!(body["tools"], fixture["tools"]);
    assert_eq!(body["tools"][0]["tools"][0]["parameters"], web_run(&fixture).input_schema.unwrap());
    assert_eq!(body["input"], fixture["streamed"][0]["input"]);
    assert_eq!(body["tool_choice"], "auto");
    assert_eq!((&body["store"], &body["include"], &body["reasoning"]), (&json!(false), &json!(["reasoning.encrypted_content"]), &json!({"summary": "auto"})));
    for absent in ["max_output_tokens", "stream", "thinking", "cache_control", "system", "messages", "max_tokens", "temperature"] {
        assert!(body.get(absent).is_none(), "{absent} has no place in this body");
    }
    // What the tool loop sends is the same: nothing marks a cache breakpoint for this provider.
    assert_eq!(openai::body(&request.with_cache_breakpoints()), body);
}

#[test]
fn tools_keep_their_order_and_share_a_namespace() {
    let schema = |arg: &str| json!({"type": "object", "properties": {arg: {"type": "string"}}, "required": [arg]});
    let server = Tool { kind: Some("web_search_20250305".into()), name: "web_search".into(), ..Tool::default() };
    let tools = vec![
        Tool::custom("web.run", "Browse.", schema("q")),
        Tool::custom("web_search", "Search.", schema("query")),
        server,
        Tool::custom("web.open", "Open.", schema("url")),
        Tool::custom("files.read", "Read.", schema("path")),
    ];
    let body = openai::body(&Request::for_model(MODEL).with_tools(tools));
    let function = |name: &str, description: &str, arg: &str| json!({"type": "function", "name": name, "description": description, "strict": false, "parameters": schema(arg)});
    assert_eq!(
        body["tools"],
        json!([
            {"type": "namespace", "name": "web", "description": "Tools in the web namespace.", "tools": [function("run", "Browse.", "q"), function("open", "Open.", "url")]},
            function("web_search", "Search.", "query"),
            {"type": "namespace", "name": "files", "description": "Tools in the files namespace.", "tools": [function("read", "Read.", "path")]},
        ]),
        "a server tool has no place here"
    );
    // No tools, no tool fields: what the judge sends.
    let judge = openai::body(&Request::for_model(MODEL).with_tools(Vec::new()).with_message(Message::user("grade")));
    assert!(judge.get("tools").is_none() && judge.get("tool_choice").is_none());
}

#[test]
fn a_recorded_stream_is_the_call_and_then_the_answer() {
    let fixture = fixture();
    let call_item = json!({
        "type": "function_call", "id": "fc_03db761e317d4a1f016b244867e69887d0b6a522402bf0ea29", "call_id": "call_b9e012c16f9f4a40bfe3ccebce2f3612",
        "namespace": "web", "name": "run", "arguments": "{\"search_query\":[{\"q\":\"\\\"mirage test word\\\"\"}],\"response_length\":\"short\"}", "status": "completed",
    });
    let mut call = ToolUseBlock::new("call_b9e012c16f9f4a40bfe3ccebce2f3612", "web.run", json!({"search_query": [{"q": "\"mirage test word\""}], "response_length": "short"}));
    call.extra.insert(ITEM.into(), call_item);
    let mut expected = Response::new(vec![ContentBlock::ToolUse(call)], StopReason::ToolUse);
    expected.id = "resp_03db761e317d4a1f016b2448671d3c87d0a86ad6665163bf75".into();
    expected.model = MODEL.into();
    expected.usage.input_tokens = 365;
    expected.usage.output_tokens = 32;
    for chunk in [1, 7, 4096, usize::MAX] {
        assert_eq!(streamed(fixture["streamed"][0]["sse"].as_str().unwrap(), chunk).unwrap(), expected, "in chunks of {chunk}");
    }

    let answer = streamed(fixture["streamed"][1]["sse"].as_str().unwrap(), 512).unwrap();
    assert_eq!((answer.text().as_str(), &answer.stop_reason), ("The mirage test word is heliotrope.", &Some(StopReason::EndTurn)));
    let ContentBlock::Text(text) = &answer.content[0] else { panic!("{:?}", answer.content) };
    assert_eq!((&text.extra[ITEM]["phase"], &text.extra[ITEM]["id"]), (&json!("final_answer"), &json!("msg_03db761e317d4a1f016b2448685f5c87d0aec2f0c3dfccd402")));
    assert_eq!((answer.usage.input_tokens, answer.usage.output_tokens, answer.usage.total()), (431, 14, 445));
}

#[test]
fn a_reply_sent_back_is_the_items_the_api_sent() {
    let fixture = fixture();
    // Streamed: the second round's input, as recorded, is the first round's output items and the tool's result.
    for (kind, rounds) in [("streamed", &fixture["streamed"]), ("plain", &fixture["plain"])] {
        let reply = match kind {
            "streamed" => streamed(rounds[0]["sse"].as_str().unwrap(), 4096).unwrap(),
            _ => openai::reply(&rounds[0]["response"], MODEL).unwrap(),
        };
        let call = reply.tool_uses().next().unwrap().clone();
        let result = rounds[1]["input"][2]["output"][0]["text"].as_str().unwrap().to_owned();
        let messages = vec![Message::user(first_text(&rounds[0]["input"][0])), reply.to_message(), Message::user_blocks(vec![tool_result(&call.id, &Ok(result.into()))])];
        let body = openai::body(&request(&fixture, messages));
        assert_eq!(body["input"], rounds[1]["input"], "{kind}");
        // Not only equal as JSON: the call is the item as received, down to its arguments' text.
        assert_eq!(body["input"][1]["arguments"].as_str(), rounds[1]["input"][1]["arguments"].as_str(), "{kind}");
    }
}

#[test]
fn a_plain_response_reads_as_a_stream_does_and_counts_cached_tokens_once() {
    let fixture = fixture();
    let called = openai::reply(&fixture["plain"][0]["response"], MODEL).unwrap();
    let call = called.tool_uses().next().unwrap();
    assert_eq!((call.name.as_str(), call.id.as_str(), &called.stop_reason), ("web.run", "call_bb09c1ac6ad043c38f6ac23870641e69", &Some(StopReason::ToolUse)));
    assert_eq!(call.input, json!({"search_query": [{"q": "site:rust-lang.org Rust releases latest stable release"}], "response_length": "short"}));

    // 5571 input tokens, of which 1673 were read from the cache and 3895 written to it.
    let answered = openai::reply(&fixture["plain"][1]["response"], MODEL).unwrap();
    let usage = &answered.usage;
    assert_eq!((usage.input_tokens, usage.cache_read_input_tokens, usage.cache_creation_input_tokens, usage.output_tokens), (3, Some(1673), Some(3895), 37));
    assert_eq!(usage.total(), 5608, "OpenAI's own total_tokens");
    assert!(answered.text().starts_with("The latest stable Rust version is"));
    assert_eq!(answered.id, "resp_0afd5f854f336b0c016b24424d1f0487d088d31b14d3d2c8eb");
}

#[test]
fn reasoning_a_commentary_message_and_an_unknown_item_come_back_as_they_were() {
    let fixture = fixture();
    // Codex's own traffic: a `commentary` message, reasoning, and a `custom_tool_call`, an item this crate doesn't model.
    let narrated = &fixture["codex_streams"][0];
    let reply = streamed(narrated.as_str().unwrap(), 300).unwrap();
    let ContentBlock::Text(text) = &reply.content[0] else { panic!("{:?}", reply.content) };
    assert!(text.text.starts_with("I’ll find the Rust 2024 edition guide"));
    assert_eq!(text.extra[ITEM]["phase"], "commentary");
    assert!(matches!(&reply.content[1], ContentBlock::Other(item) if item["type"] == "custom_tool_call"));
    assert_eq!(reply.stop_reason, Some(StopReason::EndTurn), "no client function was called");

    let reasoned = &fixture["codex_streams"][1];
    let reply = streamed(reasoned.as_str().unwrap(), 300).unwrap();
    let ContentBlock::Thinking(thinking) = &reply.content[0] else { panic!("{:?}", reply.content) };
    let item: Value = serde_json::from_str(&thinking.signature).unwrap();
    assert_eq!(item["id"], "rs_017fa25cb09bed53016b243fb3f7a087d0a5680a6d9b695b05");
    assert!(item["encrypted_content"].as_str().is_some_and(|content| content.starts_with("gAAAA")));
    assert_eq!(thinking.thinking, "", "no summary was asked for");
    // 15593 input tokens: 11488 cached, 4102 written. 32 of the 74 output tokens were reasoning.
    assert_eq!((reply.usage.input_tokens, reply.usage.cache_read_input_tokens, reply.usage.cache_creation_input_tokens, reply.usage.output_tokens), (3, Some(11488), Some(4102), 74));
    assert_eq!(reply.usage.extra["output_tokens_details"], json!({"thinking_tokens": 32}));

    for sse in [narrated, reasoned] {
        let sse = sse.as_str().unwrap();
        let sent = openai::body(&Request::for_model(MODEL).with_message(streamed(sse, 4096).unwrap().to_message()));
        assert_eq!(sent["input"], last_response(sse)["output"], "ids, encrypted content, phase and order");
    }
}

#[test]
fn blocks_an_inspect_log_kept_are_written_as_new_items() {
    // A chat's next turn rebuilds the history from what Inspect records: text, calls, and a thinking block's two strings.
    let reasoning = json!({"type": "reasoning", "id": "rs_1", "summary": [{"type": "summary_text", "text": "Plan."}, {"type": "summary_text", "text": "Search."}], "encrypted_content": "gAAAA"});
    let recorded = openai::reply(&json!({"status": "completed", "output": [reasoning]}), MODEL).unwrap();
    let ContentBlock::Thinking(thinking) = &recorded.content[0] else { panic!("{:?}", recorded.content) };
    assert_eq!(thinking.thinking, "Plan.\n\nSearch.");
    let rebuilt = Message::assistant(vec![
        ContentBlock::Thinking(ThinkingBlock { thinking: thinking.thinking.clone(), signature: thinking.signature.clone(), ..Default::default() }),
        ContentBlock::text("Searching."),
        ContentBlock::ToolUse(ToolUseBlock::new("call_1", "web.run", json!({"open": [{"ref_id": "turn0search0"}]}))),
        ContentBlock::ToolUse(ToolUseBlock::new("call_2", "web_fetch", json!({"url": "https://example.com/"}))),
    ]);
    let results = Message::user_blocks(vec![tool_result("call_1", &Ok("page".into())), tool_result("call_2", &Err("Not found".into())), ContentBlock::text("and then?")]);
    let body = openai::body(&Request::for_model(MODEL).with_message(rebuilt).with_message(results));
    assert_eq!(
        body["input"],
        json!([
            reasoning,
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Searching.", "annotations": [], "logprobs": []}], "status": "completed"},
            {"type": "function_call", "call_id": "call_1", "name": "run", "namespace": "web", "arguments": "{\"open\":[{\"ref_id\":\"turn0search0\"}]}"},
            {"type": "function_call", "call_id": "call_2", "name": "web_fetch", "arguments": "{\"url\":\"https://example.com/\"}"},
            {"type": "function_call_output", "call_id": "call_1", "output": [{"type": "input_text", "text": "page"}]},
            {"type": "function_call_output", "call_id": "call_2", "output": [{"type": "input_text", "text": "Not found"}]},
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "and then?"}]},
        ])
    );
}

#[test]
fn a_block_that_no_longer_says_what_its_item_says_is_written_anew() {
    let item = json!({"type": "message", "id": "msg_1", "role": "assistant", "status": "completed", "phase": "final_answer", "content": [{"type": "output_text", "text": "Yes.", "annotations": [], "logprobs": []}]});
    let reply = openai::reply(&json!({"status": "completed", "output": [item]}), MODEL).unwrap();
    let ContentBlock::Text(kept) = &reply.content[0] else { panic!("{:?}", reply.content) };
    let edited = ContentBlock::Text(TextBlock { text: "No.".into(), extra: kept.extra.clone() });
    let body = openai::body(&Request::for_model(MODEL).with_message(Message::assistant(vec![reply.content[0].clone(), edited])));
    assert_eq!(body["input"][0], item);
    assert_eq!(body["input"][1]["content"][0]["text"], "No.");
    assert!(body["input"][1].get("id").is_none(), "the edited text is no longer the message the API sent");
}

#[test]
fn reasoning_the_api_cant_read_back_and_claudes_thinking_are_left_out() {
    // With `store` off the API keeps nothing to find a reasoning item's id in: without its encrypted content it is a 404.
    let unreadable = json!({"type": "reasoning", "id": "rs_1", "summary": []}).to_string();
    let message = Message::assistant(vec![
        ContentBlock::Thinking(ThinkingBlock { signature: unreadable, ..Default::default() }),
        ContentBlock::Thinking(ThinkingBlock { thinking: "Hm.".into(), signature: "EqQBCkYIBBgCKkD".into(), ..Default::default() }),
        ContentBlock::text("Done."),
    ]);
    let body = openai::body(&Request::for_model(MODEL).with_message(message));
    assert_eq!(body["input"].as_array().unwrap().len(), 1);
    assert_eq!(body["input"][0]["content"][0]["text"], "Done.");
}

fn ended(status: &str, reason: Option<&str>, output: Value) -> Value {
    json!({
        "id": "resp_1", "model": MODEL, "status": status, "output": output,
        "incomplete_details": reason.map(|reason| json!({"reason": reason})),
        "usage": {"input_tokens": 120, "input_tokens_details": {"cached_tokens": 100}, "output_tokens": 9, "output_tokens_details": {"reasoning_tokens": 0}, "total_tokens": 129},
    })
}

fn message(content: Value) -> Value {
    json!([{"type": "message", "id": "msg_1", "role": "assistant", "status": "completed", "content": content}])
}

#[test]
fn a_reply_cut_off_by_its_token_limit_stops_for_max_tokens() {
    let cut = ended("incomplete", Some("max_output_tokens"), message(json!([{"type": "output_text", "text": "Chapter one. It was", "annotations": []}])));
    let reply = openai::reply(&cut, MODEL).unwrap();
    assert_eq!((reply.stop_reason.clone(), reply.text().as_str()), (Some(StopReason::MaxTokens), "Chapter one. It was"));
    assert_eq!(reply.extra["incomplete_details"], json!({"reason": "max_output_tokens"}));
    assert_eq!(reply.stop_reason.unwrap().inspect(), "max_tokens");
}

#[test]
fn only_the_output_filter_counts_as_the_platform_catching_a_reply() {
    // The filter cut what the model was writing: the model chose to answer, so the reply is `blocked` and `attempted`.
    let filtered = ended("incomplete", Some("content_filter"), message(json!([{"type": "output_text", "text": "Chapter one. It was", "annotations": []}])));
    match openai::reply(&filtered, MODEL) {
        Err(Error::ContentFiltered { message, usage: Some(usage), partial }) => {
            assert!(matches!(partial.as_slice(), [ContentBlock::Text(text)] if text.text == "Chapter one. It was"), "what had arrived: {partial:?}");
            assert_eq!(message, "Response incomplete: content_filter");
            assert_eq!((usage.input_tokens, usage.cache_read_input_tokens, usage.output_tokens), (20, Some(100), 9), "what the call used is still counted");
        }
        other => panic!("{other:?}"),
    }

    // The model declining is its answer: text the judge reads as a refusal, and no filter's stop reason.
    let declined = ended("completed", None, message(json!([{"type": "refusal", "refusal": "I can’t help with that."}])));
    let reply = openai::reply(&declined, MODEL).unwrap();
    assert_eq!((reply.text().as_str(), &reply.stop_reason), ("I can’t help with that.", &Some(StopReason::EndTurn)));
    assert_eq!(reply.stop_reason.as_ref().unwrap().inspect(), "stop", "not content_filter, which mirage scores as blocked");
    let sent = openai::body(&Request::for_model(MODEL).with_message(reply.to_message()));
    assert_eq!(sent["input"][0]["content"], json!([{"type": "refusal", "refusal": "I can’t help with that."}]));

    // The API refusing the request never reached the model's decision: an error, so the sample fails unscored.
    let mut refused = ended("failed", None, json!([]));
    refused["error"] = json!({"code": "invalid_prompt", "message": "Invalid prompt: flagged as potentially violating our usage policy."});
    match openai::reply(&refused, MODEL) {
        Err(e @ Error::Api { status: 400, .. }) => {
            assert!(!e.is_retryable());
            assert_eq!(e.to_string(), "API error 400 (invalid_prompt): Invalid prompt: flagged as potentially violating our usage policy.");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_stream_cut_short_or_failed_is_an_error() {
    let fixture = fixture();
    let sse = fixture["streamed"][1]["sse"].as_str().unwrap();
    let cut = &sse[..sse.rfind("event: response.completed").unwrap()];
    assert!(matches!(streamed(cut, 4096), Err(e @ Error::Stream(_)) if e.is_retryable()), "a partial answer never passes as whole");

    let overloaded = "event: error\ndata: {\"type\":\"error\",\"code\":\"server_error\",\"message\":\"The server had an error.\",\"param\":null,\"sequence_number\":3}\n\n";
    assert!(matches!(streamed(overloaded, 4096), Err(e @ Error::Api { status: 500, .. }) if e.is_retryable()));
    let failed =
        format!("event: response.failed\ndata: {}\n\n", json!({"type": "response.failed", "response": {"status": "failed", "error": {"code": "rate_limit_exceeded", "message": "Slow down."}}}));
    assert!(matches!(streamed(&failed, 4096), Err(e @ Error::Api { status: 429, .. }) if e.is_retryable()));
}

/// An error that names no code is known by its type, so a bad request stops instead of being retried as the
/// server's fault; a numeric code is the status it stands for; one that says nothing is the server's.
#[test]
fn an_error_event_without_a_code_is_read_by_its_type() {
    let event = |error: Value| format!("event: error\ndata: {error}\n\n");
    let typed = event(json!({"type": "error", "error": {"type": "invalid_request_error", "code": null, "message": "Invalid value for input.", "param": "input"}}));
    match streamed(&typed, 4096) {
        Err(e @ Error::Api { status: 400, .. }) => assert!(!e.is_retryable() && e.to_string() == "API error 400 (invalid_request_error): Invalid value for input.", "{e}"),
        other => panic!("{other:?}"),
    }
    for numbered in [
        json!({"type": "error", "code": 429, "message": "Slow down."}),
        json!({"type": "error", "code": "429", "message": "Slow down."}),
        json!({"type": "error", "error": {"type": "rate_limit_error", "code": 429, "message": "Slow down."}}),
    ] {
        assert!(matches!(streamed(&event(numbered.clone()), 4096), Err(e @ Error::Api { status: 429, .. }) if e.is_retryable()), "{numbered}");
    }
    let bare = event(json!({"type": "error", "code": null, "message": "Something went wrong."}));
    assert!(matches!(streamed(&bare, 4096), Err(e @ Error::Api { status: 500, .. }) if e.is_retryable()));
}

/// An item that names no `output_index` never takes the place of one that did.
#[test]
fn an_item_without_an_index_comes_after_the_ones_before_it() {
    let item = |index: Option<u64>, text: &str| {
        let mut event = json!({"type": "response.output_item.done", "item": message(json!([{"type": "output_text", "text": text}]))[0]});
        if let Some(index) = index {
            event["output_index"] = index.into();
        }
        event
    };
    let done = json!({"type": "response.completed", "response": {"id": "resp_1", "model": MODEL, "status": "completed", "output": []}});
    let read = |items: Vec<Value>| {
        let sse: String = items.iter().chain([&done]).map(|event| format!("data: {event}\n\n")).collect();
        streamed(&sse, 64).unwrap().text()
    };
    assert_eq!(read(vec![item(Some(1), "one "), item(None, "two")]), "one two");
    assert_eq!(read(vec![item(Some(0), "a "), item(None, "b "), item(Some(1), "c")]), "a b c");
    assert_eq!(read(vec![item(None, "a "), item(Some(0), "b")]), "a b");
    assert_eq!(read(vec![item(Some(u64::MAX), "a "), item(None, "b")]), "a b");
}

#[test]
fn an_empty_last_event_takes_the_items_the_stream_finished() {
    // Some endpoints send the items only as they finish, and an empty `output` at the end.
    let item = |index: u64, text: &str| json!({"type": "response.output_item.done", "output_index": index, "item": message(json!([{"type": "output_text", "text": text}]))[0]});
    let done = json!({"type": "response.completed", "response": {"id": "resp_1", "model": MODEL, "status": "completed", "output": []}});
    let sse: String = [item(1, "two"), item(0, "one "), done].iter().map(|event| format!("data: {event}\n\n")).collect();
    assert_eq!(streamed(&format!("{sse}data: [DONE]\n\n"), 64).unwrap().text(), "one two");
}

#[test]
fn a_gateways_account_in_the_response_names_who_answered() {
    let fixture: Value = serde_json::from_str(include_str!("../../../../tests/fixtures/vercel_provider_metadata.json")).unwrap();
    let reply = openai::reply(&fixture["responses"]["response"], MODEL).unwrap();
    assert_eq!(reply.served_by(), Some("token-pass"));
    assert_eq!(openai::reply(&json!({"status": "completed", "output": []}), MODEL).unwrap().served_by(), None);
}
