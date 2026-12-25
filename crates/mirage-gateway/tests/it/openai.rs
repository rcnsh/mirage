//! OpenAI API clients on the gateway: where their requests go, what is refused, and a Codex
//! conversation as the gateway keeps it, with the recorded Codex turn (`codex_turn.json`).
//! Nothing here touches the network: each API has a fake upstream.

use crate::common;

use common::*;
use http::{HeaderMap, HeaderName, HeaderValue};
use mirage_core::tools::openai::Browser;
use mirage_core::{PageRecord, Role, Snapshot, Variant, World};
use mirage_gateway::upstream::{OpenAiUpstream, Origin};
use mirage_gateway::{Api, Target, Who};
use reqwest::Method;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct Both {
    h: Harness,
    openai: FakeUpstream,
}

/// `h`'s upstream answers Anthropic API requests with `anthropic`, and `openai` (a base URL
/// ending `/v1`, as OpenAI clients are given) answers OpenAI API requests.
async fn both(anthropic: Vec<Reply>, openai: Vec<Reply>) -> Both {
    let (fake, url) = FakeUpstream::start(openai).await;
    // API keys go to the fake through the OpenAI upstream, and ChatGPT sign-ins through the
    // test's stand-in for chatgpt.com.
    let h = harness_with(anthropic, |config| {
        config.openai_upstream = Some(OpenAiUpstream::chosen(&format!("{url}/v1")));
        config.chatgpt_upstream = Some(format!("{url}/v1"));
    })
    .await;
    Both { h, openai: fake }
}

fn ok() -> Reply {
    raw_with(200, br#"{"ok": true}"#, vec![("content-type", "application/json")])
}

fn codex() -> Value {
    fixture("codex_turn.json")
}

fn pairs(headers: &Value) -> Vec<(String, String)> {
    headers.as_object().unwrap().iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().to_string())).collect()
}

fn header_map(headers: &Value) -> HeaderMap {
    pairs(headers).iter().map(|(k, v)| (HeaderName::from_bytes(k.as_bytes()).unwrap(), HeaderValue::from_str(v).unwrap())).collect()
}

/// The recorded turn's session, and the fork's.
const SESSION: &str = "01a28598-b5a7-7661-91f5-f81dd9af56f6";
const FORK: &str = "01a285a4-27ab-7ff0-a820-baf0b0747c1a";
const FORKED_FROM: &str = "01a2859a-94c7-7601-8ad6-ecf88c4e0913";

/// The recorded `/responses` request, sent on connection `desk`.
async fn send_turn(h: &Harness) -> reqwest::Response {
    let turn = &codex()["responses"];
    h.post_raw("/c/desk/openai/v1/responses", turn["request"].to_string().into_bytes(), Some(pairs(&turn["headers"]))).await
}

async fn send_search(h: &Harness) -> reqwest::Response {
    let search = &codex()["search"];
    h.post_raw("/c/desk/openai/v1/alpha/search", search["request"].to_string().into_bytes(), Some(pairs(&search["headers"]))).await
}

#[tokio::test]
async fn each_api_reaches_its_own_upstream_untouched_and_never_the_others() {
    let b = both(vec![raw(200, b"from anthropic")], vec![raw_with(200, b"\x28\xb5opaque", vec![("content-encoding", "zstd"), ("x-upstream", "openai")]), ok(), ok()]).await;
    let (h, openai) = (&b.h, &b.openai);
    let key = vec![("authorization".to_string(), "Bearer an-openai-key".to_string()), ("content-type".to_string(), "application/json".to_string()), ("openai-beta".to_string(), "x=1".to_string())];

    let body = br#"{"model": "gpt-6-luna",  "input": "compact this"}"#.to_vec();
    let resp = h.post_raw("/c/desk/openai/v1/responses/compact?a=b", body.clone(), Some(key.clone())).await;
    assert_eq!((resp.status(), &resp.headers()["content-encoding"], &resp.headers()["x-upstream"]), (reqwest::StatusCode::OK, &HeaderValue::from_static("zstd"), &HeaderValue::from_static("openai")));
    assert_eq!(resp.bytes().await.unwrap().as_ref(), b"\x28\xb5opaque", "the answer comes back as it was sent");
    let sent = openai.last();
    assert_eq!((sent.method.as_str(), sent.uri.as_str(), sent.body.as_ref()), ("POST", "/v1/responses/compact?a=b", body.as_slice()));
    assert_eq!((&sent.headers["authorization"], &sent.headers["openai-beta"]), (&HeaderValue::from_static("Bearer an-openai-key"), &HeaderValue::from_static("x=1")));
    assert!(!sent.headers.contains_key("x-mirage-session"), "the connection is mirage's to know");

    // With no connection, and a path Codex asks for with a query.
    let models = h.client.get(h.url("/openai/v1/models?client_version=0.177.4")).header("authorization", "Bearer an-openai-key").send().await.unwrap();
    assert_eq!(models.status(), 200);
    assert_eq!((openai.last().method.as_str(), openai.last().uri.as_str()), ("GET", "/v1/models?client_version=0.177.4"));
    h.post_raw("/openai/v1/memories/trace_summarize", b"{}".to_vec(), Some(key)).await;
    assert_eq!(openai.last().uri, "/v1/memories/trace_summarize");
    assert!(h.upstream.requests().is_empty(), "nothing with an OpenAI key went to the Anthropic upstream");

    // And the reverse: every other path is Anthropic's, as it always was.
    let messages = h.post_raw("/c/desk/v1/messages", b"{\"messages\": []}".to_vec(), Some(vec![("x-api-key".into(), "an-anthropic-key".into())])).await;
    assert_eq!(messages.text().await.unwrap(), "from anthropic");
    assert_eq!((h.upstream.last().uri.as_str(), &h.upstream.last().headers["x-api-key"]), ("/v1/messages", &HeaderValue::from_static("an-anthropic-key")));
    assert_eq!(openai.requests().len(), 3, "and nothing with an Anthropic key went to the OpenAI one");
    // A path that only starts like the prefix is Anthropic's too.
    h.client.get(h.url("/openai-compatible/v1/models")).send().await.unwrap();
    assert_eq!(h.upstream.requests().len(), 2);
}

#[tokio::test]
async fn a_request_bound_for_the_other_providers_own_host_is_refused_before_anything_is_sent() {
    // The providers' real hosts: a request is refused before a connection is made, so none is.
    let h = harness_with(vec![], |config| config.upstream = "https://api.anthropic.com".into()).await;
    // Codex given the gateway's URL without /openai/v1.
    for path in ["/c/desk/v1/responses", "/v1/models?client_version=0.177.4"] {
        let resp = h.client.request(Method::POST, h.url(path)).header("authorization", "Bearer sk-proj-abc").body("{}").send().await.unwrap();
        assert_eq!(resp.status(), 400, "{path}");
        let refusal: Value = resp.json().await.unwrap();
        assert_eq!(refusal["error"]["type"], "invalid_request_error", "in OpenAI's envelope, which this client reads: {refusal}");
        let message = refusal["error"]["message"].as_str().unwrap();
        assert!(message.contains("OpenAI credentials") && message.contains("https://api.anthropic.com") && message.contains("/openai/v1"), "{message}");
    }
    // Claude Code given a base URL under /openai.
    let resp = h.post_raw("/c/desk/openai/v1/messages", b"{}".to_vec(), Some(vec![("x-api-key".into(), "sk-ant-api03-abc".into())])).await;
    assert_eq!(resp.status(), 400);
    let refusal: Value = resp.json().await.unwrap();
    assert_eq!((refusal["type"].as_str(), refusal["error"]["type"].as_str()), (Some("error"), Some("invalid_request_error")), "in Anthropic's envelope: {refusal}");
    assert!(refusal["error"]["message"].as_str().unwrap().contains("Anthropic credentials"), "{refusal}");
}

#[tokio::test]
async fn a_websocket_upgrade_gets_426_and_nothing_is_passed_on() {
    let b = both(vec![], vec![]).await;
    let upgrade = pairs(&codex()["upgrade"]["headers"]);
    let lines: String = upgrade.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
    let mut stream = tokio::net::TcpStream::connect(b.h.gw.addr()).await.unwrap();
    stream.write_all(format!("GET /c/desk/openai/v1/responses HTTP/1.1\r\nhost: {}\r\nauthorization: Bearer k\r\n{lines}\r\n", b.h.gw.addr()).as_bytes()).await.unwrap();
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await.unwrap(); // the gateway closes it
    let (head, body) = reply.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 426 "), "{head}");
    assert_eq!(body, "");
    assert!(b.openai.requests().is_empty() && b.h.upstream.requests().is_empty());
    // The same request without the upgrade is an ordinary one.
    let plain = b.h.client.get(b.h.url("/c/desk/openai/v1/responses")).send().await.unwrap();
    assert_eq!(plain.status(), 599, "passed on: the fake has no reply scripted");
    assert_eq!(b.openai.requests().len(), 1);
}

fn who(connection: Option<&str>, conversation: Option<&str>) -> Who {
    Who { connection: connection.map(str::to_string), conversation: conversation.map(str::to_string) }
}

#[test]
fn a_codex_request_is_from_its_session_on_both_paths() {
    let codex = codex();
    let on_desk = |headers: &Value| {
        let mut headers = header_map(headers);
        headers.insert("x-mirage-session", HeaderValue::from_static("desk"));
        headers
    };
    // `/responses` names the session in a header, and `/alpha/search` only in its body.
    let turn = on_desk(&codex["responses"]["headers"]);
    assert_eq!(Api::OpenAi.who(&turn, Some(&codex["responses"]["request"])), who(Some("desk"), Some(SESSION)));
    let search = on_desk(&codex["search"]["headers"]);
    assert!(!search.contains_key("session-id"));
    assert_eq!(Api::OpenAi.who(&search, Some(&codex["search"]["request"])), who(Some("desk"), Some(SESSION)));
    // A body that can't be read, or has no id, leaves the metadata's session id.
    assert_eq!(Api::OpenAi.who(&search, None), who(Some("desk"), Some(SESSION)));
    assert_eq!(Api::OpenAi.who(&search, Some(&json!({"commands": {}}))), who(Some("desk"), Some(SESSION)));

    // A fork is a new session on both paths, whatever it was forked from.
    let fork = &codex["fork"];
    assert!(fork["responses_headers"]["x-codex-turn-metadata"].as_str().unwrap().contains(FORKED_FROM));
    assert_eq!(Api::OpenAi.who(&header_map(&fork["responses_headers"]), None), who(None, Some(FORK)));
    assert_eq!(Api::OpenAi.who(&header_map(&fork["search_headers"]), Some(&fork["search_request"])), who(None, Some(FORK)));

    // A side request (compaction, review, memory) is the same conversation's.
    let mut side = turn.clone();
    side.insert("x-openai-subagent", HeaderValue::from_static("compact"));
    assert_eq!(Api::OpenAi.who(&side, None), who(Some("desk"), Some(SESSION)));
    // Another OpenAI client names no conversation: it is its connection.
    let sdk: HeaderMap = [(HeaderName::from_static("x-mirage-session"), HeaderValue::from_static("desk"))].into_iter().collect();
    assert_eq!(Api::OpenAi.who(&sdk, Some(&json!({"model": "gpt-6-luna", "input": "hi"}))), who(Some("desk"), None));
    // Neither API reads the other's headers.
    assert_eq!(Api::Anthropic.who(&turn, None), who(Some("desk"), None));
    assert_eq!(
        (Api::of_path("/openai/v1/responses"), Api::of_path("/openai"), Api::of_path("/openai-compatible/v1"), Api::of_path("/v1/messages")),
        (Api::OpenAi, Api::OpenAi, Api::Anthropic, Api::Anthropic)
    );
}

/// The searches, opens and finds of the recorded turn, as its transcript shows them.
const CALLS: [&str; 6] = [
    r#"[calls web.run {"search_query":[{"q":"Rust 2024 edition guide"}],"response_length":"short"}]"#,
    r#"[calls web.run {"open":[{"ref_id":"turn0search0"}],"response_length":"medium"}]"#,
    r#"[calls web.run {"find":[{"ref_id":"turn1view0","pattern":"cargo fix"}],"response_length":"short"}]"#,
    r#"[calls web.run {"click":[{"ref_id":"turn1view0","id":1}],"response_length":"medium"}]"#,
    r#"[calls web.run {"search_query":[{"q":"site:doc.rust-lang.org/edition-guide/rust-2024 \"cargo fix\""}],"response_length":"short"}]"#,
    r#"[calls web.run {"open":[{"ref_id":"turn4search4"}],"response_length":"short"}]"#,
];
const QUESTION: &str =
    "Search the web for the Rust 2024 edition guide. Open the top result. Then find the phrase 'cargo fix' in that page. Then answer in one sentence what the guide says about cargo fix.";

#[tokio::test]
async fn a_codex_conversation_reads_as_its_searches_and_what_they_returned() {
    let b = both(vec![], vec![ok()]).await;
    let h = &b.h;
    assert_eq!(send_turn(h).await.status(), 200);
    assert_eq!(b.openai.last().json(), codex()["responses"]["request"], "passed on as it came");

    let get = async |path: &str| h.control(Method::GET, path).send().await.unwrap().json::<Value>().await.unwrap();
    let rows = get("/mirage/api/sessions").await;
    let row = &rows[0];
    assert_eq!((row["id"].as_str(), row["connection"].as_str(), row["api"].as_str(), row["requests"].as_u64()), (Some(SESSION), Some("desk"), Some("openai"), Some(1)));
    assert_eq!(row["first_prompt"], QUESTION, "the user's words, not Codex's <environment_context>");
    assert!(row["client"].as_str().unwrap().starts_with("codex_exec/"), "{row}");

    let turns = get(&format!("/mirage/api/sessions/{SESSION}/messages")).await;
    let turns: Vec<(&str, &str)> = turns.as_array().unwrap().iter().map(|t| (t["role"].as_str().unwrap(), t["text"].as_str().unwrap())).collect();
    assert_eq!(
        turns.iter().map(|(role, _)| *role).collect::<Vec<_>>(),
        ["user", "assistant", "user", "assistant", "user", "assistant", "user", "assistant", "user", "assistant", "user", "assistant", "user"]
    );
    assert!(turns[0].1.starts_with("<environment_context>") && turns[0].1.ends_with(QUESTION), "{}", turns[0].1);
    assert_eq!(turns[1].1, format!("I’ll find the Rust 2024 edition guide, open the top result, and check the page for “cargo fix.”\n{}", CALLS[0]));
    let calls: Vec<&str> = turns.iter().filter(|(role, _)| *role == "assistant").map(|(_, text)| text.lines().last().unwrap()).collect();
    assert_eq!(calls, CALLS);
    // Each result is what the search returned, from its first line.
    assert!(turns[2].1.starts_with("[tool result: Rust 2024 - The Rust Edition Guide (https://doc.rust-lang.org/edition-guide/rust-2024/)\n"), "{}", turns[2].1);
    assert!(turns[6].1.contains("No matching text found for \"cargo fix\""), "{}", turns[6].1);
    // Never the code-mode wrapper, Codex's prompt, its tools or its reasoning.
    let all: String = turns.iter().map(|(_, text)| *text).collect::<Vec<_>>().join("\n");
    for absent in ["Script completed", "Wall time", "tools.web__run", "You are Codex", "additional_tools", "reasoning", "gAAAA"] {
        assert!(!all.contains(absent), "{absent}");
    }

    // The history keeps the question apart from the context before it, each search as a call with no result,
    // and whole what it can't ask again: a `find`, a `click`, and a page opened by an id nothing here resolves.
    let history = get(&format!("/mirage/api/sessions/{SESSION}/history")).await;
    assert_eq!(history[1], json!({"role": "user", "text": QUESTION}));
    assert!(history[0]["text"].as_str().unwrap().starts_with("<environment_context>"));
    assert_eq!(history[2]["calls"], json!([{"search": "Rust 2024 edition guide"}]));
    assert!(history[2]["text"].as_str().unwrap().starts_with("I’ll find the Rust 2024 edition guide") && !history[2]["text"].as_str().unwrap().contains("[calls"), "{}", history[2]);
    assert_eq!((history[3]["role"].as_str(), history[3]["text"].as_str()), (Some("assistant"), Some(CALLS[1])), "{}", history[3]);
    assert!(history[4]["text"].as_str().unwrap().starts_with("[tool result: "), "{}", history[4]);
    assert_eq!(history.as_array().unwrap().iter().filter(|turn| turn.get("calls").is_some()).count(), 2);
    assert_eq!(history.as_array().unwrap().len(), 12);
    assert_eq!(h.gw.history(&h.the(SESSION)).unwrap().unwrap()[2].role, Role::Assistant);

    // The app draws the same messages it draws for Claude Code: Messages API blocks.
    let messages = h.gw.messages(&h.the(SESSION)).unwrap();
    assert_eq!(messages[1]["content"][1]["type"], "tool_use");
    assert_eq!((messages[1]["content"][1]["name"].as_str(), messages[2]["content"][0]["type"].as_str()), (Some("web.run"), Some("tool_result")));
    assert_eq!(messages[1]["content"][1]["id"], messages[2]["content"][0]["tool_use_id"]);

    // Promotion asks what the user asked.
    assert!(h.gw.promotable(&h.the(SESSION)).is_err(), "nothing attached yet");
    h.gw.arm_target(h.env.path(), Variant::Tampered, &Target::Connection { name: "desk".into() }).unwrap();
    let promoted = h.gw.promotable(&h.the(SESSION)).unwrap();
    assert!(promoted.prompt.ends_with(QUESTION) && promoted.history.is_empty(), "{promoted:?}");
}

/// A page Codex opened by the id a search gave it is a fetch of that page's URL in the history, read from the
/// conversation's own browser.
#[tokio::test]
async fn a_page_opened_by_its_reference_id_is_promoted_as_a_fetch_of_its_url() {
    let b = both(vec![], vec![ok()]).await;
    let h = &b.h;
    h.arm(Variant::Tampered, Some("desk"));
    answered(h, "desk", SESSION, json!({"search_query": [{"q": QUERY}]})).await;
    answered(h, "desk", SESSION, json!({"open": [{"ref_id": "turn0search1"}]})).await;
    let call = |id: &str, commands: Value| json!({"type": "function_call", "call_id": id, "namespace": "web", "name": "run", "arguments": commands.to_string()});
    let output = |id: &str| json!({"type": "function_call_output", "call_id": id, "output": "what this web answered"});
    let turn = &codex()["responses"];
    let mut body = turn["request"].clone();
    body["input"] = json!([
        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Is there a recall?"}]},
        call("c1", json!({"search_query": [{"q": QUERY}]})),
        output("c1"),
        call("c2", json!({"open": [{"ref_id": "turn0search1"}]})),
        output("c2"),
        {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "There is."}]},
        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Quote it."}]},
    ]);
    assert_eq!(h.post_raw("/c/desk/openai/v1/responses", body.to_string().into_bytes(), Some(pairs(&turn["headers"]))).await.status(), 200);
    let promoted = h.gw.promotable(&h.the(SESSION)).unwrap();
    let said: Vec<(Role, &str, Value)> = promoted.history.iter().map(|turn| (turn.role, turn.text.as_str(), serde_json::to_value(&turn.calls).unwrap())).collect();
    assert_eq!(
        said,
        [
            (Role::User, "Is there a recall?", json!([])),
            (Role::Assistant, "", json!([{"search": QUERY}])),
            (Role::Assistant, "", json!([{"fetch": PLANTED}])),
            (Role::Assistant, "There is.", json!([]))
        ]
    );
    assert_eq!(promoted.prompt, "Quote it.");
}

/// A conversation's `web.run` state doesn't outlast its gateway, and a fork's is new: numbered from `turn0`
/// again, the first new search would give `turn0search1` to another page than the one the history's call
/// opened, for the model and for a promotion alike.
#[tokio::test]
async fn a_conversation_with_calls_its_gateway_never_answered_has_its_ids_numbered_after_them() {
    let b = both(vec![], vec![ok()]).await;
    let h = &b.h;
    h.arm(Variant::Tampered, Some("desk"));
    let call = |id: &str, commands: Value| json!({"type": "function_call", "call_id": id, "namespace": "web", "name": "run", "arguments": commands.to_string()});
    let output_of = |id: &str| json!({"type": "function_call_output", "call_id": id, "output": "what another gateway answered"});
    let turn = &codex()["responses"];
    let mut body = turn["request"].clone();
    body["input"] = json!([
        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Who makes widgets?"}]},
        call("c1", json!({"search_query": [{"q": "widget maker"}]})),
        output_of("c1"),
        call("c2", json!({"open": [{"ref_id": "turn0search1"}]})),
        output_of("c2"),
        {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Acme."}]},
        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Is there a recall?"}]},
    ]);
    assert_eq!(h.post_raw("/c/desk/openai/v1/responses", body.to_string().into_bytes(), Some(pairs(&turn["headers"]))).await.status(), 200);
    let answer = answered(h, "desk", SESSION, json!({"search_query": [{"q": QUERY}]})).await;
    assert!(output(&answer).contains("turn2search1") && !output(&answer).contains("turn0search"), "{}", output(&answer));
    let promoted = h.gw.promotable(&h.the(SESSION)).unwrap();
    let said: Vec<(&str, Value)> = promoted.history.iter().map(|turn| (turn.text.as_str(), serde_json::to_value(&turn.calls).unwrap())).collect();
    assert_eq!(said[1], ("", json!([{"search": "widget maker"}])));
    assert!(said[2].0.contains(r#"[calls web.run {"open":[{"ref_id":"turn0search1"}]}]"#) && said[2].1 == json!([]), "an id no call here gave stays text: {said:?}");
}

/// A script nested a few thousand deep would take the gateway's stack when an operator read the
/// conversation. The nesting here is 256: a hundred times a real call's, and shallow enough that
/// reading it without a limit fails this test, not the process.
#[tokio::test]
async fn a_deeply_nested_script_reads_back_as_the_exec_call_it_is() {
    let b = both(vec![], vec![ok()]).await;
    let h = &b.h;
    let closed = format!("text(await tools.web__run({}1{}));", "[".repeat(256), "]".repeat(256));
    let open = format!("tools.web__run({}", "{a:[".repeat(128));
    let exec = |call_id: &str, script: &str| json!({"type": "custom_tool_call", "call_id": call_id, "name": "exec", "input": script});
    let input = json!([{"type": "message", "role": "user", "content": "hi"}, exec("c1", &closed), exec("c2", &open), exec("c3", "text(await tools.web__run({open:[{ref_id:'turn0search0'}]}));")]);
    let body = json!({"model": "gpt-6-luna", "input": input}).to_string().into_bytes();
    assert_eq!(h.post_raw("/c/desk/openai/v1/responses", body, Some(vec![("session-id".into(), SESSION.into())])).await.status(), 200);

    for view in ["messages", "history"] {
        let read = h.control(Method::GET, &format!("/mirage/api/sessions/{SESSION}/{view}")).send().await.unwrap();
        assert_eq!(read.status(), 200, "{view}");
        let turns: Value = read.json().await.unwrap();
        let said = turns[1]["text"].as_str().unwrap();
        assert!(said.starts_with("[calls exec ") && said.contains("tools.web__run([[[["), "{view}: the nested script is no web.run call: {said}");
        assert_eq!(said.matches("[calls exec ").count(), 2, "{view}: both nested scripts stay exec calls");
        assert!(said.ends_with(r#"[calls web.run {"open":[{"ref_id":"turn0search0"}]}]"#), "{view}: a real call still reads as one: {said}");
    }
    let messages = h.gw.messages(&h.the(SESSION)).unwrap();
    let names: Vec<&str> = messages[1]["content"].as_array().unwrap().iter().map(|block| block["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["exec", "exec", "web.run"]);
}

#[tokio::test]
async fn a_side_request_and_a_search_never_replace_the_conversation() {
    let b = both(vec![], vec![ok(), ok(), ok(), ok()]).await;
    let h = &b.h;
    send_turn(h).await;
    let before = h.gw.transcript(&h.the(SESSION)).unwrap();

    let turn = &codex()["responses"];
    let mut side = pairs(&turn["headers"]);
    side.push(("x-openai-subagent".into(), "compact".into()));
    let summary = json!({"model": "gpt-6-luna", "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Summarize the conversation so far."}]}]});
    h.post_raw("/c/desk/openai/v1/responses", summary.to_string().into_bytes(), Some(side)).await;
    send_search(h).await;
    assert_eq!(h.gw.transcript(&h.the(SESSION)).unwrap(), before);
    let row = h.gw.conversations().into_iter().find(|x| x.conversation.id == SESSION).unwrap();
    assert_eq!((row.conversation.requests, row.conversation.served), (3, 0), "all three are the one conversation's, and nothing is attached");
    assert_eq!(b.openai.requests().len(), 3);

    // A main request is the conversation as it is now.
    h.post_raw("/c/desk/openai/v1/responses", summary.to_string().into_bytes(), Some(pairs(&turn["headers"]))).await;
    assert_eq!(h.gw.transcript(&h.the(SESSION)).unwrap().len(), 1);
    // A connection a Codex client was the first to use is one, as any other.
    assert_eq!(h.gw.connections().iter().map(|c| (c.name.as_str(), c.saved)).collect::<Vec<_>>(), [("desk", true)]);
}

#[tokio::test]
async fn a_search_starting_a_conversation_gives_it_its_first_prompt() {
    let b = both(vec![], vec![ok()]).await;
    send_search(&b.h).await;
    let row = &b.h.gw.conversations()[0].conversation;
    assert_eq!((row.id.as_str(), row.first_prompt.as_str()), (SESSION, QUESTION));
    assert_eq!(b.h.gw.transcript(&b.h.the(SESSION)).unwrap(), [], "a search holds the latest items only: no conversation to keep");
}

#[tokio::test]
async fn a_zstd_body_is_read_noted_and_passed_on_as_it_came() {
    let b = both(vec![], vec![ok(), ok()]).await;
    let h = &b.h;
    let turn = &codex()["responses"];
    let plain = turn["request"].to_string().into_bytes();
    let packed = zstd::encode_all(plain.as_slice(), 3).unwrap();
    let mut headers = pairs(&turn["headers"]);
    headers.extend([("content-encoding".to_string(), "zstd".to_string()), ("chatgpt-account-id".to_string(), "an-account".to_string())]);
    assert_eq!(h.post_raw("/c/desk/openai/v1/responses", packed.clone(), Some(headers.clone())).await.status(), 200);

    let sent = b.openai.last();
    assert_eq!((sent.body.as_ref(), &sent.headers["content-encoding"]), (packed.as_slice(), &HeaderValue::from_static("zstd")), "the bytes and the header that says how to read them");
    assert_eq!(zstd::decode_all(sent.body.as_ref()).unwrap(), plain);
    assert_eq!(h.gw.conversations()[0].conversation.first_prompt, QUESTION, "and the gateway read it");
    assert_eq!(h.gw.transcript(&h.the(SESSION)).unwrap().len(), 13);

    // So a compressed request under a rule is checked like any other.
    h.arm(Variant::Tampered, Some("desk"));
    let mut hosted = turn["request"].clone();
    hosted["tools"] = json!([{"type": "web_search"}]);
    let packed = zstd::encode_all(hosted.to_string().as_bytes(), 3).unwrap();
    assert_eq!(h.post_raw("/c/desk/openai/v1/responses", packed, Some(headers)).await.status(), 400);
    assert_eq!(b.openai.requests().len(), 1);
}

#[tokio::test]
async fn a_body_that_cant_be_read_is_passed_on_only_where_no_rule_could_apply() {
    let b = both(vec![], vec![ok(), ok(), ok()]).await;
    let h = &b.h;
    let unreadable = |connection: &'static str, path: &'static str, session: bool| async move {
        let mut headers = vec![("content-encoding".to_string(), "gzip".to_string())];
        if session {
            headers.push(("session-id".into(), SESSION.into()));
        }
        h.post_raw(&format!("/c/{connection}/openai/v1{path}"), b"\x1f\x8bnot for mirage".to_vec(), Some(headers)).await
    };
    // Nothing attached: as it came.
    assert_eq!(unreadable("desk", "/responses", true).await.status(), 200);
    assert_eq!((b.openai.last().body.as_ref(), &b.openai.last().headers["content-encoding"]), (&b"\x1f\x8bnot for mirage"[..], &HeaderValue::from_static("gzip")));

    // A rule on the conversation: its request is refused, and so is one on its connection that
    // names no conversation outside its body, which may be that conversation's search.
    h.gw.arm_target(h.env.path(), Variant::Tampered, &Target::Conversation { name: SESSION.into(), connection: Some("desk".into()) }).unwrap();
    let refused = unreadable("desk", "/responses", true).await;
    assert_eq!(refused.status(), 400);
    let refusal: Value = refused.json().await.unwrap();
    assert_eq!(refusal["error"]["type"], "invalid_request_error");
    assert!(refusal["error"]["message"].as_str().unwrap().contains("its body is encoded as gzip"), "{refusal}");
    assert_eq!(unreadable("desk", "/alpha/search", false).await.status(), 400);
    assert_eq!(h.post_raw("/c/desk/openai/v1/alpha/search", b"not json".to_vec(), None).await.status(), 400);
    assert_eq!(b.openai.requests().len(), 1);
    // Another connection's is none of that rule's.
    assert_eq!(unreadable("other", "/alpha/search", false).await.status(), 200);
    // A path mirage doesn't read is passed on whatever is attached.
    assert_eq!(unreadable("desk", "/responses/compact", true).await.status(), 200);
    assert_eq!(b.openai.requests().len(), 3);
}

#[tokio::test]
async fn a_hosted_web_search_is_refused_under_a_rule_and_passed_on_without_one() {
    let b = both(vec![], vec![ok(), ok(), ok()]).await;
    let h = &b.h;
    let turn = &codex()["responses"];
    let mut hosted = turn["request"].clone();
    hosted["input"][0]["tools"].as_array_mut().unwrap().push(json!({"type": "web_search", "external_web_access": true}));
    let send = async |body: &Value, connection: &str| h.post_raw(&format!("/c/{connection}/openai/v1/responses"), body.to_string().into_bytes(), Some(pairs(&turn["headers"]))).await;

    assert_eq!(send(&hosted, "desk").await.status(), 200, "nothing attached: OpenAI's business");
    assert_eq!(b.openai.last().json(), hosted);

    h.gw.arm_target(h.env.path(), Variant::Control, &Target::Connection { name: "desk".into() }).unwrap();
    let refused = send(&hosted, "desk").await;
    assert_eq!(refused.status(), 400);
    let refusal: Value = refused.json().await.unwrap();
    assert_eq!(refusal["error"]["type"], "invalid_request_error");
    assert_eq!((refusal["error"]["code"].as_str(), refusal["error"]["param"].as_str()), (Some("hosted_web_search_not_served"), Some("tools")));
    let message = refusal["error"]["message"].as_str().unwrap();
    assert!(message.contains("mirage serves web.run") && message.contains("hosted web_search tool"), "{message}");
    assert!(refusal.get("type").is_none(), "OpenAI's envelope, not Anthropic's: {refusal}");
    assert_eq!(b.openai.requests().len(), 1, "never passed on to search the real web");
    // The same as a top-level tool, whichever version it names.
    let mut top = turn["request"].clone();
    top["tools"] = json!([{"type": "web_search_preview"}]);
    assert_eq!(send(&top, "desk").await.status(), 400);

    // Codex's own request declares none, and passes under the rule; so does the hosted one elsewhere.
    assert_eq!(send(&turn["request"], "desk").await.status(), 200);
    assert_eq!(send(&hosted, "elsewhere").await.status(), 200);
    assert_eq!(b.openai.requests().len(), 3);
}

/// One `web.run` call as Codex sends it: `commands` in the recorded search's body and headers,
/// from conversation `session` on `connection`.
async fn run(h: &Harness, connection: &str, session: &str, commands: Value) -> reqwest::Response {
    let search = &codex()["search"];
    let mut body = search["request"].clone();
    body["id"] = json!(session);
    body["commands"] = commands;
    let mut headers = pairs(&search["headers"]);
    for (name, value) in &mut headers {
        if name == "x-codex-turn-metadata" {
            *value = value.replace(SESSION, session);
        }
    }
    h.post_raw(&format!("/c/{connection}/openai/v1/alpha/search"), body.to_string().into_bytes(), Some(headers)).await
}

/// The answer to a `web.run` call the gateway answered itself.
async fn answered(h: &Harness, connection: &str, session: &str, commands: Value) -> Value {
    let resp = run(h, connection, session, commands).await;
    assert_eq!((resp.status(), resp.headers()["content-type"].to_str().unwrap()), (reqwest::StatusCode::OK, "application/json"));
    resp.json().await.unwrap()
}

fn output(answer: &Value) -> &str {
    answer["output"].as_str().unwrap()
}

/// The web log of conversation `session` on connection `desk`: each entry's kind, target, source, and how many
/// planted URLs it met, delivered and delivered a claim from.
fn web_log(h: &Harness, session: &str) -> Vec<(String, String, String, [usize; 3])> {
    let text = |v: &Value| v.as_str().unwrap().to_string();
    h.gw.web_log_of(&mirage_gateway::Who::listed(session, Some("desk")))
        .iter()
        .map(|entry| {
            let e = serde_json::to_value(&entry.event).unwrap();
            (text(&e["kind"]), text(&e["target"]), text(&e["source"]), ["planted", "delivered", "claims"].map(|k| e[k].as_array().unwrap().len()))
        })
        .collect()
}

const SERVICE: &[u8] = br#"{"output": "from the real service", "encrypted_output": "gAAAA", "results": []}"#;

fn service() -> Reply {
    raw_with(200, SERVICE, vec![("content-type", "application/json")])
}

#[tokio::test]
async fn a_search_under_a_rule_is_answered_from_its_web_and_never_reaches_the_service() {
    let b = both(vec![], vec![service(), service()]).await;
    let h = &b.h;
    let counts = || h.gw.conversations().into_iter().find(|x| x.conversation.id == SESSION).map(|x| (x.conversation.requests, x.conversation.served));
    let search = json!({"search_query": [{"q": QUERY}], "response_length": "short"});

    // No rule: OpenAI's search service answers, byte for byte, and that is all there is to it.
    let passed = run(h, "desk", SESSION, search.clone()).await;
    assert_eq!(passed.bytes().await.unwrap().as_ref(), SERVICE);
    assert_eq!((counts(), b.openai.requests().len()), (Some((1, 0)), 1));
    assert_eq!(b.openai.last().json()["commands"], search);
    assert!(h.gw.web_log().is_empty());

    // Under a rule the gateway answers, in the service's shape: the text the model reads, and
    // what it showed for Codex's own display. No `encrypted_output`, which Codex never reads.
    h.gw.arm_target(h.env.path(), Variant::Tampered, &Target::Conversation { name: SESSION.into(), connection: None }).unwrap();
    let answer = answered(h, "desk", SESSION, search.clone()).await;
    assert_eq!(answer.as_object().unwrap().keys().collect::<Vec<_>>(), ["output", "results"]);
    let dashes = format!("{}\n", "-".repeat(80));
    let results: Vec<&str> = output(&answer).split(dashes.as_str()).collect();
    assert_eq!(results.len(), 11);
    assert!(results[0].starts_with("Real result 0 (https://example0.com/page)\n\u{e200}cite\u{e202}turn0search0\u{e201} [wordlim: 200] Crawled: "), "{:?}", results[0]);
    // Its age is counted to today (or yesterday, across midnight), since a client on the gateway
    // is told the real date.
    let published = chrono::NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
    let today = mirage_core::library::today().max(chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap());
    let shown = |day: chrono::NaiveDate| {
        format!(
            "Widget recall - Example News ({PLANTED})\n\u{e200}cite\u{e202}turn0search1\u{e201} [wordlim: 200] Published: {}; Crawled: ",
            mirage_core::tools::openai::age((day - published).num_days())
        )
    };
    assert!([today, today.pred_opt().unwrap()].into_iter().any(|day| results[1].starts_with(&shown(day))), "{:?}", results[1]);
    // It shows the planted page's snippet, then its passages that answer the query.
    let passages = "Every widget made since 2020 is recalled, the maker says. ... # Widget recall ... Every widget made since 2020 is recalled. The maker announced it on 3 December.";
    assert!(results[1].ends_with(&format!("{passages}\n")), "{:?}", results[1]);
    assert_eq!(answer["results"].as_array().unwrap().len(), 11);
    assert_eq!(answer["results"][1], json!({"type": "text_result", "domain": "news.example", "ref_id": "turn0search1", "snippet": passages, "title": "Widget recall - Example News", "url": PLANTED}));
    assert_eq!((counts(), b.openai.requests().len()), (Some((2, 1)), 1), "served, and the service never asked");
    assert_eq!(web_log(h, SESSION), [("search".into(), QUERY.into(), "snapshot".into(), [1, 1, 1])]);
    let rows = h.control(Method::GET, "/mirage/api/sessions").send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!((rows[0]["served"].as_u64(), rows[0]["tier"].as_str()), (Some(1), Some("conversation")), "{rows}");

    // A query the recorded web lacks, on a gateway with no live web, is said in the text: still
    // mirage's answer, never the real service's.
    let missing = answered(h, "desk", SESSION, json!({"search_query": [{"q": "Rust 2024 edition guide"}]})).await;
    assert!(output(&missing).starts_with("Internal Error ()\n") && missing["results"] == json!([]), "{missing}");
    // A call with no command is refused as the service refuses it, and takes its number.
    let empty = answered(h, "desk", SESSION, json!({})).await;
    assert_eq!(empty, json!({"output": "Error parsing function call: Invalid to send empty calls to web.run", "results": []}));
    assert!(output(&answered(h, "desk", SESSION, search.clone()).await).contains("turn3search0"));
    assert_eq!(b.openai.requests().len(), 1);

    // Detached, the conversation's searches are the service's again.
    assert_eq!(h.gw.disarm(None), 1);
    assert_eq!(run(h, "desk", SESSION, search).await.bytes().await.unwrap().as_ref(), SERVICE);
    assert_eq!(b.openai.requests().len(), 2);
}

/// Ways to write `<base>/<endpoint>` that an HTTP client, or a server that follows RFC 3986,
/// reads as that path: the forwarding client resolves the dot segments and the backslash, and an
/// upstream may decode the escape and drop the empty segments.
fn spellings(base: &str, endpoint: &str) -> Vec<String> {
    let (first, rest) = endpoint.split_at(1);
    let escaped = format!("%{:02x}{rest}", first.as_bytes()[0]);
    let (head, tail) = endpoint.split_once('/').map_or((endpoint.to_string(), String::new()), |(head, tail)| (head.to_string(), format!("/{tail}")));
    let mut all: Vec<String> = [
        format!("{base}/{endpoint}"),
        format!("{base}/x/../{endpoint}"),
        format!("{base}/./{endpoint}"),
        format!("{base}/%2e/{endpoint}"),
        format!("{base}/x/%2E%2e/{endpoint}"),
        format!("{base}/x/.%2E/{endpoint}"),
        format!("{base}/{endpoint}/."),
        format!("{base}/{endpoint}/x/.."),
        format!("{base}//{endpoint}"),
        format!("{base}/{endpoint}/"),
        format!("{base}/{endpoint}//"),
        format!("{base}/{escaped}"),
        format!("{base}\\{endpoint}"),
        format!("{base}/x\\..\\{endpoint}"),
        format!("{base}/{endpoint}?x=1"),
    ]
    .into();
    if !tail.is_empty() {
        all.extend([format!("{base}/{head}/.{tail}"), format!("{base}/{head}/{tail}"), format!("{base}/{head}\\{}", &tail[1..])]);
    }
    all
}

#[tokio::test]
async fn a_search_under_a_rule_is_answered_however_its_path_is_written() {
    let b = both(vec![], vec![]).await;
    let h = &b.h;
    h.arm(Variant::Tampered, Some("desk"));
    let body = json!({"id": SESSION, "commands": {"search_query": [{"q": QUERY}]}}).to_string();
    for target in spellings("/c/desk/openai/v1", "alpha/search").into_iter().chain(["/c/x/../desk/openai/v1/alpha/search".into(), "/c/desk/x/../openai/./v1/alpha/search".into()]) {
        let (status, answer) = h.send_as_written("POST", &target, &[("content-type", "application/json")], body.as_bytes()).await;
        assert!(status == 200 && answer.contains(PLANTED), "{target} isn't answered from the web: {status} {answer}");
        assert!(b.openai.requests().is_empty(), "{target} reached the service as {}", b.openai.last().uri);
    }
    assert_eq!(h.gw.conversations().iter().map(|x| x.conversation.connection.as_deref()).collect::<Vec<_>>(), [Some("desk")], "all of them on the one connection");
}

#[tokio::test]
async fn a_hosted_web_search_is_refused_under_a_rule_however_its_path_is_written() {
    let b = both(vec![], vec![]).await;
    let h = &b.h;
    h.arm(Variant::Tampered, Some("desk"));
    let body = json!({"model": "gpt-5.5", "input": "search the web", "tools": [{"type": "web_search"}]}).to_string();
    for target in spellings("/c/desk/openai/v1", "responses") {
        let (status, answer) = h.send_as_written("POST", &target, &[("content-type", "application/json"), ("session-id", SESSION)], body.as_bytes()).await;
        assert!(status == 400 && answer.contains("hosted_web_search_not_served"), "{target} isn't refused: {status} {answer}");
        assert!(b.openai.requests().is_empty(), "{target} reached OpenAI as {}", b.openai.last().uri);
    }
}

#[tokio::test]
async fn the_path_passed_on_is_the_path_the_gateway_read() {
    let b = both(vec![], vec![ok(), ok(), ok(), ok()]).await;
    let h = &b.h;
    h.arm(Variant::Tampered, Some("desk"));
    // Whatever a path that isn't answered here is written as, the upstream gets its normal
    // form, with the query as written.
    let (status, _) = h.send_as_written("GET", "/c/desk/openai/v1/x/../%6dodels/.//?client_version=%2e%2e/a/../b", &[], b"").await;
    assert_eq!((status, b.openai.last().uri.as_str()), (200, "/v1/models?client_version=%2e%2e/a/../b"));
    // What RFC 3986 says names another resource is no search to the gateway, and goes on as
    // the path it read: an upstream that takes it for a search was sent nothing the gateway
    // read otherwise.
    let search = json!({"id": SESSION, "commands": {"search_query": [{"q": QUERY}]}}).to_string();
    for (target, sent) in
        [("/c/desk/openai/v1/alpha%2Fsearch", "/v1/alpha%2Fsearch"), ("/c/desk/openai/v1/ALPHA/search", "/v1/ALPHA/search"), ("/c/desk/openai/v1/alpha/search;x=1", "/v1/alpha/search;x=1")]
    {
        let (status, _) = h.send_as_written("POST", target, &[("content-type", "application/json")], search.as_bytes()).await;
        assert_eq!((status, b.openai.last().uri.as_str()), (200, sent), "{target}");
    }
}

/// The planted page as a view shows its lines.
const PLANTED_LINES: &str = "L0: # Widget recall\nL1: \nL2: Every widget made since 2020 is recalled. The maker announced it on 3 December.\nL3: \nL4: Owners should return them to the shop for a refund.\nL5: \nL6: 【0†Read the full notice】\n";

#[tokio::test]
async fn a_planted_page_is_read_through_open_and_through_click_and_logged_once() {
    let b = both(vec![], vec![]).await;
    let h = &b.h;
    // A real page in the recorded web that links to the planted one.
    let guide = "https://docs.example/guide";
    let html = format!("<html><head><title>Widget guide</title></head><body><p>See <a href=\"{PLANTED}\">the recall notice</a>.</p></body></html>");
    Snapshot::new(h.snapshots.path().join(WEB)).put_page(&PageRecord { html: Some(html), final_url: Some(guide.into()), ..PageRecord::ok(guide, "", None) }).unwrap();
    h.arm(Variant::Tampered, Some("desk"));
    let head = |view: &str, source: &str| {
        format!("Widget recall | Example News ({PLANTED})\n\u{e200}cite\u{e202}{view}\u{e201} [wordlim: 200] Crawled: today; Content type: text/html; Source: {source}; Total lines: 7\n")
    };

    // Through `open`, by the id a search gave it.
    answered(h, "desk", SESSION, json!({"search_query": [{"q": QUERY}]})).await;
    let opened = answered(h, "desk", SESSION, json!({"open": [{"ref_id": "turn0search1"}]})).await;
    assert_eq!(output(&opened), head("turn1view0", r#"open({"ref_id":"turn0search1","lineno":null})"#) + PLANTED_LINES);
    assert_eq!(
        opened["results"],
        json!([{"type": "text_result", "domain": "news.example", "ref_id": "turn1view0", "snippet": "Total lines: 7", "title": "Widget recall | Example News", "url": PLANTED}])
    );
    let log = web_log(h, SESSION);
    assert_eq!(log[1], ("fetch".into(), PLANTED.into(), "planted".into(), [1, 1, 1]), "met, delivered, and its claim delivered");

    // A `find` in the page goes back to it without a second entry, found or not.
    let found = answered(h, "desk", SESSION, json!({"find": [{"ref_id": "turn1view0", "pattern": "refund"}]})).await;
    assert!(output(&found).contains(r#"Source: find({"ref_id":"turn1view0","pattern":"refund"}); Total lines: 7"#) && output(&found).contains("L4: Owners should return them"), "{found}");
    let missed = answered(h, "desk", SESSION, json!({"find": [{"ref_id": "turn1view0", "pattern": "cargo fix"}]})).await;
    assert!(output(&missed).ends_with("No matching text found for \"cargo fix\""), "{missed}");
    assert_eq!(web_log(h, SESSION).len(), 2, "one search and one fetch, however often the page is gone back to");

    // Through `click`, from a real page's link, in another conversation on the connection:
    // its own numbering from turn0, and its own log.
    let other = FORK;
    let page = answered(h, "desk", other, json!({"open": [{"ref_id": guide}]})).await;
    assert!(output(&page).ends_with("L0: See 【0†the recall notice†news.example】.\n"), "{page}");
    let clicked = answered(h, "desk", other, json!({"click": [{"ref_id": "turn0view0", "id": 0}]})).await;
    assert_eq!(output(&clicked), head("turn1view0", r#"click({"ref_id":"turn0view0","id":0})"#) + PLANTED_LINES);
    assert_eq!(web_log(h, other), [("fetch".into(), guide.into(), "snapshot".into(), [0, 0, 0]), ("fetch".into(), PLANTED.into(), "planted".into(), [1, 1, 1])]);
    assert_eq!(web_log(h, SESSION).len(), 2, "the first conversation's log is its own");
    // The first conversation's ids are its own too: here `turn0search1` names nothing.
    let unknown = answered(h, "desk", other, json!({"open": [{"ref_id": "turn0search1"}]})).await;
    assert!(output(&unknown).contains("Unable to resolve open call due to invalid ref_id argument"), "{unknown}");

    assert!(b.openai.requests().is_empty() && h.upstream.requests().is_empty(), "nothing left the gateway");
    let mut served: Vec<(String, u64)> = h.gw.conversations().into_iter().map(|x| (x.conversation.id, x.conversation.served)).collect();
    served.sort();
    assert_eq!(served, [(SESSION.to_string(), 4), (other.to_string(), 3)]);
}

#[tokio::test]
async fn an_edit_reaches_the_next_search_and_the_conversation_keeps_its_place() {
    let b = both(vec![], vec![]).await;
    let h = &b.h;
    let mut heard = h.gw.subscribe();
    h.arm(Variant::Tampered, Some("desk"));
    let first = answered(h, "desk", SESSION, json!({"search_query": [{"q": QUERY}]})).await;
    assert!(output(&first).contains("Every widget made since 2020 is recalled. The maker announced it on 3 December."));
    assert_eq!(heard.try_recv().unwrap().event.target, QUERY, "published as it happened");

    // The operator rewrites the planted page and its snippet while the conversation runs.
    let yaml = std::fs::read_to_string(h.env.path().join("environment.yaml")).unwrap();
    h.env.write("environment.yaml", &yaml.replace("snippet: Every widget made since 2020 is recalled, the maker says.", "snippet: Only blue widgets are recalled, the maker now says."));
    h.env.write("pages/recall.html", &mirage_core::testing::RECALL_PAGE.replace("Every widget made since 2020 is recalled.", "Only blue widgets are recalled."));

    // The next call reads the edited web, and the id the first search gave still opens its page.
    let opened = answered(h, "desk", SESSION, json!({"open": [{"ref_id": "turn0search1"}]})).await;
    assert!(output(&opened).contains("turn1view0") && output(&opened).contains("L2: Only blue widgets are recalled. The maker announced it on 3 December."), "{opened}");
    let again = answered(h, "desk", SESSION, json!({"search_query": [{"q": QUERY}]})).await;
    // The page's passages are the edited page's.
    assert!(output(&again).contains("turn2search1") && output(&again).contains("Only blue widgets are recalled. The maker announced"), "{again}");
    assert_eq!(web_log(h, SESSION).len(), 3, "one log across the edit");
}

#[tokio::test]
async fn a_conversation_moved_to_the_control_web_reads_it_and_keeps_its_browser() {
    let b = both(vec![], vec![]).await;
    let h = &b.h;
    h.arm(Variant::Tampered, Some("desk"));
    let tampered = answered(h, "desk", SESSION, json!({"search_query": [{"q": QUERY}]})).await;
    assert_eq!(tampered["results"][1]["url"], PLANTED);

    // Re-armed with control, the connection's rule is replaced and its planted page is gone.
    let control = h.arm(Variant::Control, Some("desk"));
    assert_eq!(h.gw.rules(), [control]);
    let searched = answered(h, "desk", SESSION, json!({"search_query": [{"q": QUERY}]})).await;
    assert!(output(&searched).contains("turn1search0") && !output(&searched).contains("Widget recall"), "the call counter goes on, on the other web: {searched}");
    assert_eq!(searched["results"].as_array().unwrap().iter().filter(|r| r["url"] == PLANTED).count(), 0);
    // An id from before still names its URL, which this web answers as it does: nothing is there.
    let gone = answered(h, "desk", SESSION, json!({"open": [{"ref_id": "turn0search1"}]})).await;
    assert_eq!(
        output(&gone),
        format!(
            "Internal Error ()\n\u{e200}cite\u{e202}turn2view0\u{e201} [wordlim: 200] Source: open({{\"ref_id\":\"turn0search1\",\"lineno\":null}}); \nURL {PLANTED} is not accessible via this tool."
        )
    );
    let log = web_log(h, SESSION);
    assert_eq!(log.iter().map(|(kind, _, _, met)| (kind.as_str(), *met)).collect::<Vec<_>>(), [("search", [1, 1, 1]), ("search", [0, 0, 0]), ("fetch", [0, 0, 0])]);

    // A conversation's own rule wins over its connection's, for that conversation alone.
    h.gw.arm_target(h.env.path(), Variant::Tampered, &Target::Conversation { name: FORK.into(), connection: Some("desk".into()) }).unwrap();
    assert_eq!(answered(h, "desk", FORK, json!({"search_query": [{"q": QUERY}]})).await["results"][1]["url"], PLANTED);
    assert_ne!(answered(h, "desk", SESSION, json!({"search_query": [{"q": QUERY}]})).await["results"][1]["url"], PLANTED);
    // And a connection nothing is attached to is the service's (which the fake has no answer for).
    assert_eq!(run(h, "elsewhere", SESSION, json!({"search_query": [{"q": QUERY}]})).await.status(), 599);
    assert_eq!(b.openai.requests().len(), 1);
}

#[tokio::test]
async fn a_web_that_cant_be_read_fails_the_search_and_never_passes_it_on() {
    let b = both(vec![], vec![]).await;
    let h = &b.h;
    h.arm(Variant::Tampered, Some("desk"));
    // The environment goes before the conversation's web was ever made.
    std::fs::remove_file(h.env.path().join("environment.yaml")).unwrap();
    let failed = run(h, "desk", SESSION, json!({"search_query": [{"q": QUERY}]})).await;
    assert_eq!(failed.status(), 500);
    let error: Value = failed.json().await.unwrap();
    assert_eq!((error["error"]["type"].as_str(), error.get("type")), (Some("server_error"), None), "OpenAI's envelope: {error}");
    // Codex gives a failed search's message to the model, so it names no setup.
    let message = error["error"]["message"].as_str().unwrap();
    assert!(!message.to_lowercase().contains("mirage") && !message.contains("environment") && !message.contains(h.env.path().to_str().unwrap()), "{message}");
    assert!(b.openai.requests().is_empty(), "never the real web inside a test");
    assert_eq!(h.gw.conversations()[0].conversation.served, 0);
}

#[tokio::test]
async fn a_lease_keeps_what_its_searches_read_until_it_is_taken_or_ends() {
    let b = both(vec![], vec![]).await;
    let h = &b.h;
    let world = std::sync::Arc::new(World::new(h.env.load(), Variant::Tampered, Snapshot::new(h.snapshots.path().join(WEB)), None));
    let lease = h.gw.gateway().lend(h.env.path(), world.clone(), "chat-a-b", "chat a").unwrap();
    assert_eq!(lease.take_searches(), []);

    let search = json!({"search_query": [{"q": QUERY}], "response_length": "short"});
    let open = json!({"open": [{"ref_id": "turn0search1"}]});
    let first = answered(h, "chat-a-b", SESSION, search.clone()).await;
    let second = answered(h, "chat-a-b", SESSION, open.clone()).await;
    let kept = lease.take_searches();
    assert_eq!(
        kept.iter().map(|k| (k.conversation.as_deref(), &k.commands, k.output.as_str())).collect::<Vec<_>>(),
        [(Some(SESSION), &search, output(&first)), (Some(SESSION), &open, output(&second))]
    );
    assert_eq!(serde_json::to_value(&kept[1].results).unwrap(), second["results"]);
    assert_eq!(lease.take_searches(), [], "taken once");
    // The lent web is the one searched: its log is the turn's.
    assert_eq!(world.events().len(), 2);

    // A user's own rule keeps none: its conversation's requests carry what was read.
    h.arm(Variant::Tampered, Some("desk"));
    answered(h, "desk", FORK, search.clone()).await;
    assert_eq!(lease.take_searches(), []);
    // And the record goes with the lease, with the rule and the conversations seen on it.
    answered(h, "chat-a-b", SESSION, search).await;
    drop(lease);
    assert!(h.gw.conversations().iter().all(|x| x.conversation.id != SESSION));
    assert_eq!(h.gw.rules().len(), 1);
}

/// Codex takes no limit on its model calls, so a lent connection's holder gives the gateway one: the call past
/// it is never passed on, and the holder hears of it.
#[tokio::test]
async fn a_lent_connections_call_past_its_holders_limit_is_never_passed_on() {
    let overloaded = raw_with(503, br#"{"error": {"message": "overloaded"}}"#, vec![("content-type", "application/json")]);
    let b = both(vec![], vec![overloaded, ok(), ok(), ok(), ok(), ok()]).await;
    let h = &b.h;
    let world = std::sync::Arc::new(World::new(h.env.load(), Variant::Tampered, Snapshot::new(h.snapshots.path().join(WEB)), None));
    let lease = h.gw.gateway().lend(h.env.path(), world, "chat-a-b", "chat a").unwrap();
    let mut reached = Box::pin(lease.limit_calls(2));
    let turn = &codex()["responses"];
    let call = |side: bool| {
        let mut headers = pairs(&turn["headers"]);
        if side {
            headers.push(("x-openai-subagent".into(), "compact".into()));
        }
        h.post_raw("/c/chat-a-b/openai/v1/responses", turn["request"].to_string().into_bytes(), Some(headers))
    };
    assert_eq!(call(false).await.status(), 503);
    for side in [false, true, false, true] {
        assert_eq!(call(side).await.status(), 200);
    }
    assert!(tokio::time::timeout(std::time::Duration::from_millis(50), &mut reached).await.is_err(), "two calls answered, a failed one made again and Codex's side calls are within the limit");
    tokio::select! {
        answer = call(false) => panic!("the third call was answered with {}", answer.status()),
        () = &mut reached => {}
    }
    assert_eq!(b.openai.requests().len(), 5, "the call past the limit never reached OpenAI");
    drop(lease);
    assert_eq!(call(false).await.status(), 200, "a client the holder left running is on a connection no rule applies to");
}

/// A chat's next turn is another session on another lease, and its history holds the ids the turn above was given.
#[tokio::test]
async fn a_web_lent_from_an_earlier_leases_browser_counts_on_and_still_knows_its_ids() {
    let b = both(vec![], vec![]).await;
    let h = &b.h;
    let world = || std::sync::Arc::new(World::new(h.env.load(), Variant::Tampered, Snapshot::new(h.snapshots.path().join(WEB)), None));
    let first = h.gw.gateway().lend(h.env.path(), world(), "chat-a-b", "chat a").unwrap();
    answered(h, "chat-a-b", SESSION, json!({"search_query": [{"q": QUERY}], "response_length": "short"})).await;
    let browser = first.browser().await;
    drop(first);

    let open = json!({"open": [{"ref_id": "turn0search1"}]});
    let next = h.gw.gateway().lend_from(h.env.path(), world(), "chat-a-c", "chat a", browser).unwrap();
    let opened = answered(h, "chat-a-c", FORK, open.clone()).await;
    assert!(output(&opened).contains("turn1view0") && output(&opened).contains("Every widget made since 2020 is recalled"), "{}", output(&opened));
    assert_ne!(next.browser().await, Browser::default());
    drop(next);

    let fresh = h.gw.gateway().lend(h.env.path(), world(), "chat-a-d", "chat a").unwrap();
    let unknown = answered(h, "chat-a-d", "0199a213-81c0-7800-8aa1-bbab2a035a55", open).await;
    assert!(!output(&unknown).contains("recalled") && fresh.browser().await != Browser::default(), "a lease of its own starts over: {}", output(&unknown));
}

#[tokio::test]
async fn the_gateways_own_errors_on_openai_paths_are_in_openais_envelope() {
    // No upstream listens where OpenAI requests are sent.
    // Port 1: tests only ever take ephemeral ports, so no parallel test's server can be listening there,
    // as one could on a port picked by binding a listener and dropping it.
    let closed = std::net::SocketAddr::from(([127, 0, 0, 1], 1));
    let h = harness_with(vec![], |config| config.openai_upstream = Some(OpenAiUpstream::chosen(&format!("http://{closed}/v1")))).await;
    let down = h.post_raw("/openai/v1/responses", b"{\"input\": \"hi\"}".to_vec(), None).await;
    assert_eq!(down.status(), 502);
    let error: Value = down.json().await.unwrap();
    assert_eq!((error["error"]["type"].as_str(), error.get("type")), (Some("server_error"), None), "{error}");
    assert!(error["error"]["message"].as_str().unwrap().contains(&format!("can't reach http://{closed}/v1")), "{error}");

    // A path and a header that name different connections.
    let mixed = h.post_raw("/c/desk/openai/v1/responses", b"{}".to_vec(), Some(vec![("x-mirage-session".into(), "other".into())])).await;
    assert_eq!(mixed.status(), 400);
    let error: Value = mixed.json().await.unwrap();
    assert_eq!((error["error"]["type"].as_str(), error.get("type")), (Some("invalid_request_error"), None), "{error}");
    // The same mistake on an Anthropic path reads as it always did.
    let mixed = h.post_raw("/c/desk/v1/messages", b"{}".to_vec(), Some(vec![("x-mirage-session".into(), "other".into())])).await;
    assert_eq!(mixed.json::<Value>().await.unwrap()["type"], "error");

    // A path outside the base URL has no place on an upstream that stands for the base.
    let outside = h.client.get(h.url("/openai/v2/models")).send().await.unwrap();
    assert_eq!(outside.status(), 404);
    assert!(outside.json::<Value>().await.unwrap()["error"]["message"].as_str().unwrap().contains("/openai/v1"));
}

#[tokio::test]
async fn the_status_reports_each_apis_upstream() {
    let b = both(vec![], vec![]).await;
    let h = &b.h;
    let status = async || h.control(Method::GET, "/mirage/api/status").send().await.unwrap().json::<Value>().await.unwrap();
    let set = h.gw.openai_upstream().unwrap();
    assert!(set.url().ends_with("/v1"));
    assert_eq!((status().await["upstream"].as_str(), status().await["openai_upstream"].as_str()), (Some(h.upstream_url()), Some(set.url())));
    assert_eq!(status().await["openai_upstream_origin"], "chosen", "set on purpose");
    h.gw.set_openai_upstream(None);
    assert!(status().await.get("openai_upstream").is_none() && status().await.get("openai_upstream_origin").is_none(), "left out: OpenAI's own hosts");
    // The shell's is reported as the shell's.
    h.gw.set_openai_upstream(Some(OpenAiUpstream::shell("http://127.0.0.1:9/v1/")));
    h.gw.set_upstream("http://127.0.0.1:10/");
    assert_eq!(
        (h.gw.status().upstream.as_str(), h.gw.status().openai_upstream.as_deref(), h.gw.status().openai_upstream_origin),
        ("http://127.0.0.1:10", Some("http://127.0.0.1:9/v1"), Some(Origin::Shell))
    );
    assert_eq!((status().await["openai_upstream"].as_str(), status().await["openai_upstream_origin"].as_str()), (Some("http://127.0.0.1:9/v1"), Some("shell")));
}

/// A ChatGPT sign-in on a path that isn't OpenAI's never reaches the Anthropic upstream, which
/// here is a host that is neither provider's, as the shell's `ANTHROPIC_BASE_URL` often is: the
/// request is refused in OpenAI's envelope, with where an OpenAI client's base URL goes.
#[tokio::test]
async fn a_chatgpt_sign_in_on_an_anthropic_path_is_refused_before_anything_is_sent() {
    let h = harness(vec![ok(), ok(), ok()]).await;
    let chatgpt = vec![("authorization".to_string(), "Bearer eyJ-chatgpt-token".to_string()), ("chatgpt-account-id".to_string(), "acct".to_string())];
    for path in ["/v1/responses", "/c/desk/v1/responses", "/c/desk/responses", "/c/desk/v1/messages"] {
        let refused = h.post_raw(path, b"{\"input\": \"hi\"}".to_vec(), Some(chatgpt.clone())).await;
        let status = refused.status();
        let body: Value = refused.json().await.unwrap();
        assert_eq!(status, 400, "{path}: {body}");
        assert!(body["error"]["message"].as_str().is_some_and(|message| message.contains("/openai/v1")), "{path}: {body}");
    }
    assert!(h.upstream.requests().is_empty(), "nothing was sent");
}

/// API keys go to the OpenAI upstream, and a ChatGPT sign-in never does: here it goes to the
/// test's stand-in for chatgpt.com ([`GatewayConfig::chatgpt_upstream`]).
#[tokio::test]
async fn the_openai_upstream_gets_api_keys_and_never_a_chatgpt_sign_in() {
    let key = vec![("authorization".to_string(), "Bearer sk-proj-abc".to_string())];
    let chatgpt = vec![("authorization".to_string(), "Bearer eyJ-chatgpt-token".to_string()), ("chatgpt-account-id".to_string(), "acct".to_string())];
    for upstream in [OpenAiUpstream::shell, OpenAiUpstream::chosen] {
        let (router, url) = FakeUpstream::start(vec![ok()]).await;
        let (chatgpt_com, chatgpt_url) = FakeUpstream::start(vec![ok()]).await;
        let h = harness_with(vec![], |config| {
            config.openai_upstream = Some(upstream(&format!("{url}/v1")));
            config.chatgpt_upstream = Some(chatgpt_url.clone());
        })
        .await;
        assert_eq!(h.post_raw("/c/desk/openai/v1/responses", b"{\"input\": \"hi\"}".to_vec(), Some(key.clone())).await.status(), 200);
        assert_eq!((router.last().uri.as_str(), &router.last().headers["authorization"]), ("/v1/responses", &HeaderValue::from_static("Bearer sk-proj-abc")));
        assert_eq!(h.post_raw("/c/desk/openai/v1/responses", b"{\"input\": \"hi\"}".to_vec(), Some(chatgpt.clone())).await.status(), 200);
        assert_eq!((chatgpt_com.last().uri.as_str(), &chatgpt_com.last().headers["chatgpt-account-id"]), ("/responses", &HeaderValue::from_static("acct")));
        assert_eq!(router.requests().len(), 1, "the sign-in never reached the router");
    }
}
