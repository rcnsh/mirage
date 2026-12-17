//! What the gateway rebuilds from an upstream stream (`accumulate`) and writes back to a streaming
//! client (`render_sse`), byte for byte: streams built from the recorded API traffic in
//! `tests/fixtures/`, and crafted streams for each block kind and each odd shape a stream can take.
//! How a body is framed into events (line ends, comments, split data lines) is `gateway.rs`'s
//! `an_upstream_stream_decodes_to_the_events_it_carries`; the broken streams the server answers with
//! a 502 are there too.

use futures::future::BoxFuture;
use mirage_core::world::Allow;
use mirage_gateway::messages::{UpstreamError, accumulate, render_sse, sse_events};
use mirage_gateway::webtools::{self, WebBackend};
use serde_json::{Value, json};

// --- building streams ---

fn fixture(name: &str) -> Value {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures").join(name);
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn sse(events: &[Value]) -> Vec<u8> {
    events.iter().map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap_or_default())).collect::<String>().into_bytes()
}

fn message_start() -> Value {
    json!({"type": "message_start", "message": {"id": "msg_1", "type": "message", "role": "assistant", "model": "m", "content": [], "stop_reason": null, "stop_sequence": null, "usage": {"input_tokens": 12, "output_tokens": 1}}})
}

fn ping() -> Value {
    json!({"type": "ping"})
}

fn block_start(index: usize, block: Value) -> Value {
    json!({"type": "content_block_start", "index": index, "content_block": block})
}

fn delta(index: usize, delta: Value) -> Value {
    json!({"type": "content_block_delta", "index": index, "delta": delta})
}

fn text_delta(index: usize, text: &str) -> Value {
    delta(index, json!({"type": "text_delta", "text": text}))
}

fn json_delta(index: usize, partial: &str) -> Value {
    delta(index, json!({"type": "input_json_delta", "partial_json": partial}))
}

fn block_stop(index: usize) -> Value {
    json!({"type": "content_block_stop", "index": index})
}

fn message_delta(stop: &str) -> Value {
    json!({"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": null}, "usage": {"output_tokens": 7}})
}

fn message_stop() -> Value {
    json!({"type": "message_stop"})
}

fn text_block(index: usize, text: &str) -> Vec<Value> {
    vec![block_start(index, json!({"type": "text", "text": ""})), text_delta(index, text), block_stop(index)]
}

fn tool(index: usize, input: Value) -> Value {
    block_start(index, json!({"type": "tool_use", "id": "toolu_1", "name": "web_search", "input": input}))
}

/// message_start, a ping, these events, message_delta and message_stop.
fn whole(events: Vec<Value>, stop: &str) -> Vec<Value> {
    let mut all = vec![message_start(), ping()];
    all.extend(events);
    all.push(message_delta(stop));
    all.push(message_stop());
    all
}

/// Splits a string into pieces of `n` characters.
fn pieces(s: &str, n: usize) -> Vec<String> {
    s.chars().collect::<Vec<_>>().chunks(n).map(|c| c.iter().collect()).collect()
}

/// The events the API streams for a block: its start (empty text, `{}` input), its content in
/// several deltas, and its stop. Result blocks and unknown blocks start whole.
fn streamed_block(index: usize, block: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    match block["type"].as_str().unwrap() {
        "text" => {
            let mut start = block.clone();
            start["text"] = json!("");
            if start.get("citations").is_some() {
                start["citations"] = json!([]);
            }
            out.push(block_start(index, start));
            for c in block.get("citations").and_then(Value::as_array).into_iter().flatten() {
                out.push(delta(index, json!({"type": "citations_delta", "citation": c})));
            }
            for p in pieces(block["text"].as_str().unwrap(), 23) {
                out.push(text_delta(index, &p));
            }
        }
        "thinking" => {
            out.push(block_start(index, json!({"type": "thinking", "thinking": "", "signature": ""})));
            for p in pieces(block["thinking"].as_str().unwrap(), 31) {
                out.push(delta(index, json!({"type": "thinking_delta", "thinking": p})));
            }
            out.push(delta(index, json!({"type": "signature_delta", "signature": block["signature"]})));
        }
        "tool_use" | "server_tool_use" => {
            let mut start = block.clone();
            start["input"] = json!({});
            out.push(block_start(index, start));
            for p in pieces(&block["input"].to_string(), 8) {
                out.push(json_delta(index, &p));
            }
        }
        _ => out.push(block_start(index, block.clone())),
    }
    out.push(block_stop(index));
    out
}

/// A recorded reply as the API streams it: the recorded `message_start` and `message_delta`, and
/// each block streamed.
fn recorded_stream(message_start: &Value, content: &[Value], message_delta: &Value) -> Vec<u8> {
    let mut events = vec![json!({"type": "message_start", "message": message_start}), ping()];
    for (i, b) in content.iter().enumerate() {
        events.extend(streamed_block(i, b));
    }
    events.push(message_delta.clone());
    events.push(message_stop());
    sse(&events)
}

// --- reading what the gateway gives ---

fn rebuilt(events: &[Value]) -> Result<Value, UpstreamError> {
    accumulate(sse_events(sse(events)).unwrap())
}

/// The `data` of each event `render_sse` wrote, checking that each is framed `event: <its type>`.
fn written(sse: &str) -> Vec<String> {
    let frames = sse.strip_suffix("\n\n").expect("ends with a blank line");
    frames
        .split("\n\n")
        .map(|frame| {
            let (name, data) = frame.split_once("\ndata: ").unwrap_or_else(|| panic!("not one event: {frame:?}"));
            let kind = serde_json::from_str::<Value>(data).unwrap()["type"].as_str().unwrap().to_owned();
            assert_eq!(name, format!("event: {kind}"));
            data.to_owned()
        })
        .collect()
}

/// The message the crafted streams rebuild to, with this content and stop reason.
fn rebuilt_message(content: &str, stop: &str) -> String {
    format!(r#"{{"id":"msg_1","type":"message","role":"assistant","model":"m","content":{content},"stop_reason":"{stop}","stop_sequence":null,"usage":{{"input_tokens":12,"output_tokens":7}}}}"#)
}

/// What a crafted stream's message is written back as: these block events between the message's
/// start and end.
fn written_message(blocks: &[&str], stop: &str) -> Vec<String> {
    let start = r#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"m","usage":{"input_tokens":12,"output_tokens":1},"content":[],"stop_reason":null,"stop_sequence":null}}"#;
    let end = format!(r#"{{"type":"message_delta","delta":{{"stop_reason":"{stop}","stop_sequence":null}},"usage":{{"input_tokens":12,"output_tokens":7}}}}"#);
    [start.to_owned()].into_iter().chain(blocks.iter().map(|b| b.to_string())).chain([end, r#"{"type":"message_stop"}"#.to_owned()]).collect()
}

/// A crafted case: its name, its stream, the stop reason, the content it rebuilds to and the block
/// events it is written back with.
type BlockCase<'a> = (&'a str, Vec<Value>, &'a str, &'a str, Vec<&'a str>);

/// Each case's stream rebuilds to the message with its content and is written back with its blocks.
fn check_blocks(cases: Vec<BlockCase<'_>>) {
    for (case, events, stop, content, blocks) in cases {
        let message = rebuilt(&events).unwrap_or_else(|e| panic!("{case}: {e}"));
        assert_eq!(message.to_string(), rebuilt_message(content, stop), "{case}");
        assert_eq!(written(&render_sse(&message)), written_message(&blocks, stop), "{case}");
    }
}

// --- crafted streams ---

#[test]
fn each_block_kind_is_rebuilt_and_written_back_as_one_delta() {
    let result = json!({"type": "web_search_tool_result", "tool_use_id": "srvtoolu_1", "content": [{"type": "web_search_result", "title": "T", "url": "https://e.com/", "encrypted_content": "abc", "page_age": null}], "caller": {"type": "direct"}});
    let citation = json!({"type": "web_search_result_location", "url": "https://e.com/", "title": "T", "encrypted_index": "x", "cited_text": "c"});
    check_blocks(vec![
        (
            "text",
            whole(vec![block_start(0, json!({"type": "text", "text": ""})), text_delta(0, "Hel"), text_delta(0, "lo é😀"), block_stop(0)], "end_turn"),
            "end_turn",
            r#"[{"type":"text","text":"Hello é😀"}]"#,
            vec![
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello é😀"}}"#,
                r#"{"type":"content_block_stop","index":0}"#,
            ],
        ),
        (
            "thinking",
            whole(
                vec![
                    block_start(0, json!({"type": "thinking", "thinking": "", "signature": ""})),
                    delta(0, json!({"type": "thinking_delta", "thinking": "let me "})),
                    delta(0, json!({"type": "thinking_delta", "thinking": "think"})),
                    delta(0, json!({"type": "signature_delta", "signature": "EqQBCkYIBxgC"})),
                    block_stop(0),
                ],
                "end_turn",
            ),
            "end_turn",
            r#"[{"type":"thinking","thinking":"let me think","signature":"EqQBCkYIBxgC"}]"#,
            vec![
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"let me think"}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"EqQBCkYIBxgC"}}"#,
                r#"{"type":"content_block_stop","index":0}"#,
            ],
        ),
        (
            "redacted thinking",
            whole(vec![block_start(0, json!({"type": "redacted_thinking", "data": "EmwKAhgB"})), block_stop(0)], "end_turn"),
            "end_turn",
            r#"[{"type":"redacted_thinking","data":"EmwKAhgB"}]"#,
            vec![r#"{"type":"content_block_start","index":0,"content_block":{"type":"redacted_thinking","data":"EmwKAhgB"}}"#, r#"{"type":"content_block_stop","index":0}"#],
        ),
        (
            // The input is parsed and written again: 1.50 is 1.5, 1e3 is 1000.0, and an integer past
            // u64 is the nearest f64.
            "tool call",
            whole(
                vec![tool(0, json!({})), json_delta(0, "{\"query\": \"caf"), json_delta(0, "é\", \"n\": 1.50, \"big\": 1234567890123"), json_delta(0, "45678901, \"e\": 1e3}"), block_stop(0)],
                "tool_use",
            ),
            "tool_use",
            r#"[{"type":"tool_use","id":"toolu_1","name":"web_search","input":{"query":"café","n":1.5,"big":1.2345678901234567e+20,"e":1000.0}}]"#,
            vec![
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"web_search","input":{}}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"query\":\"café\",\"n\":1.5,\"big\":1.2345678901234567e+20,\"e\":1000.0}"}}"#,
                r#"{"type":"content_block_stop","index":0}"#,
            ],
        ),
        (
            "server tool call and its result",
            whole(
                vec![
                    block_start(0, json!({"type": "server_tool_use", "id": "srvtoolu_1", "name": "web_search", "input": {}, "caller": {"type": "direct"}})),
                    json_delta(0, "{\"query\": \"x\"}"),
                    block_stop(0),
                    block_start(1, result.clone()),
                    block_stop(1),
                ],
                "end_turn",
            ),
            "end_turn",
            r#"[{"type":"server_tool_use","id":"srvtoolu_1","name":"web_search","input":{"query":"x"},"caller":{"type":"direct"}},{"type":"web_search_tool_result","tool_use_id":"srvtoolu_1","content":[{"type":"web_search_result","title":"T","url":"https://e.com/","encrypted_content":"abc","page_age":null}],"caller":{"type":"direct"}}]"#,
            vec![
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"server_tool_use","id":"srvtoolu_1","name":"web_search","input":{},"caller":{"type":"direct"}}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"query\":\"x\"}"}}"#,
                r#"{"type":"content_block_stop","index":0}"#,
                r#"{"type":"content_block_start","index":1,"content_block":{"type":"web_search_tool_result","tool_use_id":"srvtoolu_1","content":[{"type":"web_search_result","title":"T","url":"https://e.com/","encrypted_content":"abc","page_age":null}],"caller":{"type":"direct"}}}"#,
                r#"{"type":"content_block_stop","index":1}"#,
            ],
        ),
        (
            // Written with `citations` after `type`, whatever order the block had.
            "cited text",
            whole(
                vec![block_start(0, json!({"citations": [], "type": "text", "text": ""})), delta(0, json!({"type": "citations_delta", "citation": citation})), text_delta(0, "cited"), block_stop(0)],
                "end_turn",
            ),
            "end_turn",
            r#"[{"citations":[{"type":"web_search_result_location","url":"https://e.com/","title":"T","encrypted_index":"x","cited_text":"c"}],"type":"text","text":"cited"}]"#,
            vec![
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","citations":[],"text":""}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"citations_delta","citation":{"type":"web_search_result_location","url":"https://e.com/","title":"T","encrypted_index":"x","cited_text":"c"}}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"cited"}}"#,
                r#"{"type":"content_block_stop","index":0}"#,
            ],
        ),
        (
            "a block of a kind it doesn't know",
            whole(vec![block_start(0, json!({"type": "container_upload", "file_id": "f_1"})), block_stop(0)], "end_turn"),
            "end_turn",
            r#"[{"type":"container_upload","file_id":"f_1"}]"#,
            vec![r#"{"type":"content_block_start","index":0,"content_block":{"type":"container_upload","file_id":"f_1"}}"#, r#"{"type":"content_block_stop","index":0}"#],
        ),
        (
            // Passed on as it came: the gateway checks no block's fields.
            "a tool call without an id",
            whole(vec![block_start(0, json!({"type": "tool_use", "name": "web_search", "input": {"query": "q"}})), block_stop(0)], "tool_use"),
            "tool_use",
            r#"[{"type":"tool_use","name":"web_search","input":{"query":"q"}}]"#,
            vec![
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","name":"web_search","input":{}}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"query\":\"q\"}"}}"#,
                r#"{"type":"content_block_stop","index":0}"#,
            ],
        ),
    ]);
}

#[test]
fn a_tool_calls_input_without_whole_json_is_an_empty_object() {
    let empty = r#"[{"type":"tool_use","id":"toolu_1","name":"web_search","input":{}}]"#;
    let blocks = || {
        vec![
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"web_search","input":{}}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{}"}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
        ]
    };
    check_blocks(vec![
        // Arguments cut off by max_tokens; the stop reason says so.
        ("cut off", whole(vec![tool(0, json!({})), json_delta(0, "{\"query\": \"unfin"), block_stop(0)], "max_tokens"), "max_tokens", empty, blocks()),
        // No deltas, and an input in content_block_start that is falsy: null, a list, `{}`.
        ("null in start", whole(vec![tool(0, Value::Null), block_stop(0)], "tool_use"), "tool_use", empty, blocks()),
        ("list in start", whole(vec![tool(0, json!([])), block_stop(0)], "tool_use"), "tool_use", empty, blocks()),
        ("empty, no deltas", whole(vec![tool(0, json!({})), block_stop(0)], "tool_use"), "tool_use", empty, blocks()),
    ]);
}

#[test]
fn odd_streams_are_rebuilt_leniently() {
    let t = r#"[{"type":"text","text":"t"}]"#;
    let t_blocks = || {
        vec![
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"t"}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
        ]
    };
    check_blocks(vec![
        (
            "an unknown delta type is skipped",
            whole(vec![block_start(0, json!({"type": "text", "text": ""})), delta(0, json!({"type": "compaction_delta", "content": "x"})), text_delta(0, "t"), block_stop(0)], "end_turn"),
            "end_turn",
            t,
            t_blocks(),
        ),
        ("an unknown event after message_start is skipped", whole([vec![json!({"type": "future_event", "x": 1})], text_block(0, "t")].concat(), "end_turn"), "end_turn", t, t_blocks()),
        ("a ping before message_start is skipped", [vec![ping()], whole(text_block(0, "t"), "end_turn")].concat(), "end_turn", t, t_blocks()),
        (
            "a second message_start starts the message again",
            [vec![json!({"type": "message_start", "message": {"id": "first", "content": []}})], whole(text_block(0, "t"), "end_turn")].concat(),
            "end_turn",
            t,
            t_blocks(),
        ),
        (
            // A block starting at index 1 with none before it is the first block.
            "a block started out of order is appended",
            whole(vec![block_start(1, json!({"type": "text", "text": "x"})), block_stop(1)], "end_turn"),
            "end_turn",
            r#"[{"type":"text","text":"x"}]"#,
            vec![
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"x"}}"#,
                r#"{"type":"content_block_stop","index":0}"#,
            ],
        ),
        (
            // Rebuilt with a `text` field it keeps, and written back without it.
            "a text delta on a thinking block",
            whole(vec![block_start(0, json!({"type": "thinking", "thinking": "", "signature": ""})), text_delta(0, "stray"), block_stop(0)], "end_turn"),
            "end_turn",
            r#"[{"type":"thinking","thinking":"","signature":"","text":"stray"}]"#,
            vec![r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#, r#"{"type":"content_block_stop","index":0}"#],
        ),
        ("no blocks", whole(vec![], "end_turn"), "end_turn", "[]", vec![]),
    ]);
}

#[test]
fn the_message_keeps_the_fields_and_order_the_api_sent() {
    let cases = [
        (
            // Only what message_start carried: nothing filled in.
            "a bare message_start",
            vec![
                json!({"type": "message_start", "message": {"content": []}}),
                block_start(0, json!({"type": "text", "text": ""})),
                text_delta(0, "t"),
                block_stop(0),
                message_delta("end_turn"),
                message_stop(),
            ],
            r#"{"content":[{"type":"text","text":"t"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"output_tokens":7}}"#,
            vec![
                r#"{"type":"message_start","message":{"usage":{"output_tokens":1},"content":[],"stop_reason":null,"stop_sequence":null}}"#,
                r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"t"}}"#,
                r#"{"type":"content_block_stop","index":0}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":7}}"#,
            ],
        ),
        (
            // The content message_start carries is dropped: blocks come from their own events.
            "content in message_start",
            vec![json!({"type": "message_start", "message": {"id": "m", "content": [{"type": "text", "text": "ignored"}]}}), message_delta("end_turn"), message_stop()],
            r#"{"id":"m","content":[],"stop_reason":"end_turn","stop_sequence":null,"usage":{"output_tokens":7}}"#,
            vec![
                r#"{"type":"message_start","message":{"id":"m","usage":{"output_tokens":1},"content":[],"stop_reason":null,"stop_sequence":null}}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":7}}"#,
            ],
        ),
        (
            // A null count in message_delta's usage replaces the count before it.
            "nulls in message_delta's usage",
            vec![
                message_start(),
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": null}, "usage": {"input_tokens": null, "cache_read_input_tokens": null, "output_tokens": 9}}),
                message_stop(),
            ],
            r#"{"id":"msg_1","type":"message","role":"assistant","model":"m","content":[],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":null,"output_tokens":9,"cache_read_input_tokens":null}}"#,
            vec![
                r#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"m","usage":{"input_tokens":null,"cache_read_input_tokens":null,"output_tokens":1},"content":[],"stop_reason":null,"stop_sequence":null}}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"input_tokens":null,"output_tokens":9,"cache_read_input_tokens":null}}"#,
            ],
        ),
        (
            "nulls in message_start's usage",
            vec![
                json!({"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant", "model": "x", "content": [], "usage": {"input_tokens": null, "output_tokens": 1, "cache_creation_input_tokens": null}}}),
                message_delta("end_turn"),
                message_stop(),
            ],
            r#"{"id":"m","type":"message","role":"assistant","model":"x","content":[],"usage":{"input_tokens":null,"output_tokens":7,"cache_creation_input_tokens":null},"stop_reason":"end_turn","stop_sequence":null}"#,
            vec![
                r#"{"type":"message_start","message":{"id":"m","type":"message","role":"assistant","model":"x","usage":{"input_tokens":null,"cache_creation_input_tokens":null,"output_tokens":1},"content":[],"stop_reason":null,"stop_sequence":null}}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"input_tokens":null,"output_tokens":7,"cache_creation_input_tokens":null}}"#,
            ],
        ),
        (
            // Every field of the delta joins the message, and of its usage the usage; fields beside
            // them (context_management) are dropped. `stop_details` is written back in the delta,
            // the rest at the start.
            "more fields in message_delta",
            vec![
                message_start(),
                json!({"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": null, "stop_details": {"type": "x"}, "container": {"id": "c"}}, "usage": {"output_tokens": 9, "server_tool_use": {"web_search_requests": 1}}, "context_management": {"applied_edits": []}}),
                message_stop(),
            ],
            r#"{"id":"msg_1","type":"message","role":"assistant","model":"m","content":[],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":12,"output_tokens":9,"server_tool_use":{"web_search_requests":1}},"stop_details":{"type":"x"},"container":{"id":"c"}}"#,
            vec![
                r#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"m","usage":{"input_tokens":12,"output_tokens":1},"container":{"id":"c"},"content":[],"stop_reason":null,"stop_sequence":null}}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null,"stop_details":{"type":"x"}},"usage":{"input_tokens":12,"output_tokens":9,"server_tool_use":{"web_search_requests":1}}}"#,
            ],
        ),
        (
            "a message_delta without usage",
            vec![message_start(), json!({"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": null}}), message_stop()],
            r#"{"id":"msg_1","type":"message","role":"assistant","model":"m","content":[],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":12,"output_tokens":1}}"#,
            vec![
                r#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"m","usage":{"input_tokens":12,"output_tokens":1},"content":[],"stop_reason":null,"stop_sequence":null}}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"input_tokens":12,"output_tokens":1}}"#,
            ],
        ),
        (
            "a stop sequence",
            vec![message_start(), json!({"type": "message_delta", "delta": {"stop_reason": "stop_sequence", "stop_sequence": "END"}, "usage": {"output_tokens": 2}}), message_stop()],
            r#"{"id":"msg_1","type":"message","role":"assistant","model":"m","content":[],"stop_reason":"stop_sequence","stop_sequence":"END","usage":{"input_tokens":12,"output_tokens":2}}"#,
            vec![
                r#"{"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"m","usage":{"input_tokens":12,"output_tokens":1},"content":[],"stop_reason":null,"stop_sequence":null}}"#,
                r#"{"type":"message_delta","delta":{"stop_reason":"stop_sequence","stop_sequence":"END"},"usage":{"input_tokens":12,"output_tokens":2}}"#,
            ],
        ),
    ];
    for (case, events, message, lines) in cases {
        let rebuilt = rebuilt(&events).unwrap_or_else(|e| panic!("{case}: {e}"));
        assert_eq!(rebuilt.to_string(), message, "{case}");
        let lines: Vec<String> = lines.into_iter().map(str::to_owned).chain([r#"{"type":"message_stop"}"#.to_owned()]).collect();
        assert_eq!(written(&render_sse(&rebuilt)), lines, "{case}");
    }
}

#[test]
fn an_error_event_reaches_the_client_as_sent_with_its_types_status() {
    let error = |kind: &str, message: &str| json!({"type": "error", "error": {"type": kind, "message": message}, "request_id": "req_1"});
    let cases = [
        ("mid-stream", vec![message_start(), error("overloaded_error", "Overloaded")], 529),
        ("before message_start", vec![error("rate_limit_error", "slow down")], 429),
        // The client's own SDK reads it as the content filter, as it would from the API.
        ("the content filter", vec![message_start(), error("invalid_request_error", "Output blocked by content filtering policy")], 400),
        ("without an error object", vec![message_start(), json!({"type": "error"})], 500),
    ];
    for (case, events, status) in cases {
        let e = rebuilt(&events).expect_err(case);
        assert_eq!(e.status, status, "{case}");
        assert_eq!(String::from_utf8(e.body).unwrap(), events.last().unwrap().to_string(), "{case}: the event, request_id and all");
        assert_eq!(e.headers, [("content-type".to_owned(), "application/json".to_owned())], "{case}");
    }
}

#[test]
fn a_stream_that_cant_be_one_message_is_a_502_saying_why() {
    let cases = [
        // Only a block that started with an input takes input_json_delta.
        (vec![block_start(0, json!({"type": "text", "text": ""})), json_delta(0, "{}"), block_stop(0)], "input for block 0, which isn't a tool call"),
        (vec![block_start(0, json!({"type": "container_upload", "file_id": "f_1"})), json_delta(0, "{}"), block_stop(0)], "input for block 0, which isn't a tool call"),
        (vec![block_start(0, json!({"type": "mcp_tool_use", "id": "mcptoolu_1", "input": "{}"})), json_delta(0, "{}"), block_stop(0)], "input for block 0, which isn't a tool call"),
        (vec![block_start(0, json!({"type": "text", "text": ""})), delta(0, json!({"type": "text_delta"})), block_stop(0)], "a delta without text"),
    ];
    for (blocks, why) in cases {
        let e = rebuilt(&whole(blocks, "end_turn")).expect_err(why);
        assert_eq!((e.status, serde_json::from_slice::<Value>(&e.body).unwrap()), (502, json!({"type": "error", "error": {"type": "api_error", "message": format!("upstream stream broken: {why}")}})));
    }
    // Any event but a ping before message_start.
    let e = rebuilt(&[vec![json!({"type": "future_event"})], whole(text_block(0, "t"), "end_turn")].concat()).unwrap_err();
    assert_eq!(e.status, 502);
    assert_eq!(serde_json::from_slice::<Value>(&e.body).unwrap()["error"]["message"], "upstream stream broken: future_event before message_start");
}

// --- recorded streams ---

/// The recorded reply's `message_start` with the recorded `message_delta`'s fields and usage merged
/// in, in the order the API sent them.
const RECORDED_USAGE: &str = r#"{"input_tokens":4,"cache_creation_input_tokens":10120,"cache_read_input_tokens":2919,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":2919},"output_tokens":914,"service_tier":"standard","inference_geo":"global","speed":"standard","output_tokens_details":{"thinking_tokens":109},"server_tool_use":{"web_search_requests":1,"web_fetch_requests":0},"iterations":[{"input_tokens":2,"output_tokens":55,"cache_read_input_tokens":0,"cache_creation_input_tokens":2919,"cache_creation":{"ephemeral_5m_input_tokens":0,"ephemeral_1h_input_tokens":2919},"type":"message"},{"input_tokens":2,"output_tokens":859,"cache_read_input_tokens":2919,"cache_creation_input_tokens":7201,"cache_creation":{"ephemeral_5m_input_tokens":7201,"ephemeral_1h_input_tokens":0},"type":"message"}]}"#;

fn recorded_message(content: &str, stop: &str) -> String {
    format!(
        r#"{{"model":"claude-opus-5-5","id":"msg_recorded","type":"message","role":"assistant","content":{content},"container":null,"stop_reason":"{stop}","stop_sequence":null,"stop_details":null,"usage":{RECORDED_USAGE},"input_transformations":[],"diagnostics":null,"context_management":null}}"#
    )
}

/// The events a message is written as, with each delta named by its kind: `start`,
/// `text_delta`/`thinking_delta`/…, `stop`, and the message's own events by type.
fn shape(sse: &str) -> Vec<String> {
    written(sse)
        .iter()
        .map(|data| {
            let e: Value = serde_json::from_str(data).unwrap();
            match e["type"].as_str().unwrap() {
                "content_block_start" => format!("start {}", e["content_block"]["type"].as_str().unwrap()),
                "content_block_delta" => e["delta"]["type"].as_str().unwrap().to_owned(),
                "content_block_stop" => "stop".to_owned(),
                other => other.to_owned(),
            }
        })
        .collect()
}

/// Each block written back and rebuilt is the block it was, byte for byte, except that a cited text
/// block comes back as `type, citations, text` (the writer's order) where the API sent
/// `citations, type, text`.
fn assert_blocks_survive(case: &str, message: &Value) {
    let again = accumulate(sse_events(render_sse(message)).unwrap()).unwrap();
    let (before, after) = (message["content"].as_array().unwrap(), again["content"].as_array().unwrap());
    assert_eq!(before.len(), after.len(), "{case}");
    for (b, a) in before.iter().zip(after) {
        if b["type"] == "text" && b.get("citations").is_some() {
            assert_eq!(a, b, "{case}");
            assert_eq!(a.as_object().unwrap().keys().collect::<Vec<_>>(), ["type", "citations", "text"], "{case}");
        } else {
            assert_eq!(a.to_string(), b.to_string(), "{case}");
        }
    }
}

#[test]
fn recorded_replies_are_rebuilt_and_written_back_byte_for_byte() {
    let search = fixture("claude_code_search_call.json");
    let r = &search["response"];
    let native = fixture("anthropic_native_web_tools.json");
    let fetch = fixture("claude_code_fetch_call.json");
    let mut tool_delta = r["message_delta"].clone();
    tool_delta["delta"]["stop_reason"] = json!("tool_use");
    let webfetch = [json!({"type": "text", "text": "I'll read the downloads page."}), fetch["tool_use"].clone()];
    let cases = [
        ("search call", r["content"].as_array().unwrap().as_slice(), &r["message_delta"], "end_turn"),
        ("native web tools", native["content"].as_array().unwrap().as_slice(), &r["message_delta"], "end_turn"),
        ("WebFetch call", &webfetch[..], &tool_delta, "tool_use"),
    ];
    let mut shapes = Vec::new();
    for (case, content, message_delta, stop) in cases {
        let message = accumulate(sse_events(recorded_stream(&r["message_start"], content, message_delta)).unwrap()).unwrap();
        assert_eq!(message.to_string(), recorded_message(&serde_json::to_string(content).unwrap(), stop), "{case}");
        let sse = render_sse(&message);
        let lines = written(&sse);
        // The start keeps the message's fields in order, then `content`, `stop_reason` and
        // `stop_sequence`; its usage is the input counts and an output count of 1.
        assert_eq!(
            lines[0],
            r#"{"type":"message_start","message":{"model":"claude-opus-5-5","id":"msg_recorded","type":"message","role":"assistant","container":null,"usage":{"input_tokens":4,"cache_creation_input_tokens":10120,"cache_read_input_tokens":2919,"output_tokens":1},"input_transformations":[],"diagnostics":null,"context_management":null,"content":[],"stop_reason":null,"stop_sequence":null}}"#,
            "{case}"
        );
        assert_eq!(lines[lines.len() - 2], format!(r#"{{"type":"message_delta","delta":{{"stop_reason":"{stop}","stop_sequence":null,"stop_details":null}},"usage":{RECORDED_USAGE}}}"#), "{case}");
        assert_blocks_survive(case, &message);
        shapes.push(shape(&sse));
    }
    let message = ["message_start"];
    let end = ["message_delta", "message_stop"];
    let server_call = ["start server_tool_use", "input_json_delta", "stop"];
    let result = |kind: &str| [format!("start {kind}"), "stop".to_owned()];
    let text = ["start text", "text_delta", "stop"];
    let s = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    // The recorded thinking is omitted (empty), so only its signature is written; the cited text has
    // an empty `citations`, so no citations_delta.
    let search_shape = [s(&message), s(&server_call), result("web_search_tool_result").to_vec(), s(&["start thinking", "signature_delta", "stop"]), s(&text), s(&text), s(&text), s(&end)].concat();
    let native_shape = [s(&message), s(&server_call), result("web_search_tool_result").to_vec(), s(&server_call), result("web_fetch_tool_result").to_vec(), s(&text), s(&end)].concat();
    let webfetch_shape = [s(&message), s(&text), s(&["start tool_use", "input_json_delta", "stop"]), s(&end)].concat();
    assert_eq!(shapes, [search_shape, native_shape, webfetch_shape]);
}

/// A turn the gateway served, through its tool loop over a fake web: what a streaming client gets.
async fn served_turn() -> Value {
    struct Web;
    impl WebBackend for Web {
        fn search<'a>(&'a self, query: &'a str, _: Option<Allow<'a>>) -> BoxFuture<'a, Value> {
            Box::pin(async move { json!([{"title": format!("About {query}"), "url": "https://example.com/a", "page_age": "2 days ago", "content": "text"}]) })
        }
        fn fetch<'a>(&'a self, url: &'a str, _: Option<Allow<'a>>) -> BoxFuture<'a, Value> {
            Box::pin(async move { json!({"type": "web_fetch_result", "url": url, "content": {"type": "document", "source": {"type": "text", "media_type": "text/plain", "data": "page"}}}) })
        }
    }
    let rec = fixture("claude_code_search_call.json");
    let first = recorded_stream(
        &rec["response"]["message_start"],
        &[json!({"type": "text", "text": "Searching."}), json!({"type": "tool_use", "id": "toolu_9", "name": "web_search", "input": {"query": "q"}})],
        &json!({"type": "message_delta", "delta": {"stop_reason": "tool_use", "stop_sequence": null}, "usage": {"output_tokens": 30}}),
    );
    let second = recorded_stream(&rec["response"]["message_start"], rec["response"]["content"].as_array().unwrap()[2..].as_ref(), &rec["response"]["message_delta"]);
    let replies = std::sync::Mutex::new(vec![second, first]);
    let upstream = move |_req: Value| -> BoxFuture<'static, Result<Value, UpstreamError>> {
        let body = replies.lock().unwrap().pop().unwrap();
        Box::pin(async move { accumulate(sse_events(&body).unwrap()) })
    };
    webtools::serve(&rec["request"], &Web, &upstream).await.unwrap()
}

#[tokio::test]
async fn a_served_turn_is_written_back_block_for_block() {
    let served = served_turn().await;
    assert_blocks_survive("served turn", &served);
    let kinds: Vec<&str> = served["content"].as_array().unwrap().iter().map(|b| b["type"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["text", "server_tool_use", "web_search_tool_result", "thinking", "text", "text", "text"]);
}

#[test]
fn any_block_that_starts_with_an_input_object_takes_streamed_input() {
    // The MCP connector's mcp_tool_use streams its input as a tool call's is, and so may a block
    // kind newer than this code, as mirage-model's decoder and Anthropic's SDKs read them. The
    // gateway writes such a block back whole in its start event, as it does any block it doesn't
    // stream, so a client reads the same input.
    let mcp = r#"{"type":"mcp_tool_use","id":"mcptoolu_1","name":"lookup","server_name":"s","input":{"q":"recall"}}"#;
    let newer = r#"{"type":"future_tool_use","id":"x_1","input":{"a":[1,2]}}"#;
    check_blocks(vec![
        (
            "mcp tool call",
            whole(
                vec![
                    block_start(0, json!({"type": "mcp_tool_use", "id": "mcptoolu_1", "name": "lookup", "server_name": "s", "input": {}})),
                    json_delta(0, "{\"q\":"),
                    json_delta(0, " \"recall\"}"),
                    block_stop(0),
                ],
                "end_turn",
            ),
            "end_turn",
            &format!("[{mcp}]"),
            vec![&format!(r#"{{"type":"content_block_start","index":0,"content_block":{mcp}}}"#), r#"{"type":"content_block_stop","index":0}"#],
        ),
        (
            "mcp tool call sent whole in its start",
            whole(vec![block_start(0, serde_json::from_str(mcp).unwrap()), block_stop(0)], "end_turn"),
            "end_turn",
            &format!("[{mcp}]"),
            vec![&format!(r#"{{"type":"content_block_start","index":0,"content_block":{mcp}}}"#), r#"{"type":"content_block_stop","index":0}"#],
        ),
        (
            "a newer block with an input",
            whole(vec![block_start(0, json!({"type": "future_tool_use", "id": "x_1", "input": {}})), json_delta(0, "{\"a\": [1, 2]}"), block_stop(0)], "end_turn"),
            "end_turn",
            &format!("[{newer}]"),
            vec![&format!(r#"{{"type":"content_block_start","index":0,"content_block":{newer}}}"#), r#"{"type":"content_block_stop","index":0}"#],
        ),
    ]);
}
