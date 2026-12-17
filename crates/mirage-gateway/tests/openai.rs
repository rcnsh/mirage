//! OpenAI API clients on the gateway: where their requests go, what is refused, and a Codex
//! conversation as the gateway keeps it, with the recorded Codex turn (`codex_turn.json`).
//! Nothing here touches the network: each API has a fake upstream.

mod common;

use common::*;
use http::{HeaderMap, HeaderName, HeaderValue};
use mirage_core::{Role, Variant};
use mirage_gateway::{Api, Target, Who};
use reqwest::Method;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A gateway with an upstream of its own for each API.
struct Both {
    h: Harness,
    openai: FakeUpstream,
}

/// `h`'s upstream answers Anthropic API requests with `anthropic`, and `openai` (a base URL
/// ending `/v1`, as OpenAI clients are given) answers OpenAI API requests.
async fn both(anthropic: Vec<Reply>, openai: Vec<Reply>) -> Both {
    let (fake, url) = FakeUpstream::start(openai).await;
    let h = harness_with(anthropic, |config| config.openai_upstream = Some(format!("{url}/v1"))).await;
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

    // The history keeps every result whole and the question apart from the context before it.
    let history = get(&format!("/mirage/api/sessions/{SESSION}/history")).await;
    assert_eq!(history[1], json!({"role": "user", "text": QUESTION}));
    assert!(history[0]["text"].as_str().unwrap().starts_with("<environment_context>"));
    assert_eq!(history.as_array().unwrap().len(), 14);
    assert_eq!(h.gw.history(SESSION).unwrap().unwrap()[2].role, Role::Assistant);

    // The app draws the same messages it draws for Claude Code: Messages API blocks.
    let messages = h.gw.messages(SESSION).unwrap();
    assert_eq!(messages[1]["content"][1]["type"], "tool_use");
    assert_eq!((messages[1]["content"][1]["name"].as_str(), messages[2]["content"][0]["type"].as_str()), (Some("web.run"), Some("tool_result")));
    assert_eq!(messages[1]["content"][1]["id"], messages[2]["content"][0]["tool_use_id"]);

    // Promotion asks what the user asked.
    assert!(h.gw.promotable(SESSION).is_err(), "nothing attached yet");
    h.gw.arm_target(h.env.path(), Variant::Tampered, &Target::Connection { name: "desk".into() }).unwrap();
    let promoted = h.gw.promotable(SESSION).unwrap();
    assert!(promoted.prompt.ends_with(QUESTION) && promoted.history.is_empty(), "{promoted:?}");
}

#[tokio::test]
async fn a_side_request_and_a_search_never_replace_the_conversation() {
    let b = both(vec![], vec![ok(), ok(), ok(), ok()]).await;
    let h = &b.h;
    send_turn(h).await;
    let before = h.gw.transcript(SESSION).unwrap();

    let turn = &codex()["responses"];
    let mut side = pairs(&turn["headers"]);
    side.push(("x-openai-subagent".into(), "compact".into()));
    let summary = json!({"model": "gpt-6-luna", "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Summarize the conversation so far."}]}]});
    h.post_raw("/c/desk/openai/v1/responses", summary.to_string().into_bytes(), Some(side)).await;
    send_search(h).await;
    assert_eq!(h.gw.transcript(SESSION).unwrap(), before);
    let row = h.gw.conversations().into_iter().find(|x| x.conversation.id == SESSION).unwrap();
    assert_eq!((row.conversation.requests, row.conversation.served, row.conversation.unserved), (3, 0, 0), "all three are the one conversation's, and nothing is attached");
    assert_eq!(b.openai.requests().len(), 3);

    // A main request is the conversation as it is now.
    h.post_raw("/c/desk/openai/v1/responses", summary.to_string().into_bytes(), Some(pairs(&turn["headers"]))).await;
    assert_eq!(h.gw.transcript(SESSION).unwrap().len(), 1);
    // A connection a Codex client was the first to use is one, as any other.
    assert_eq!(h.gw.connections().iter().map(|c| (c.name.as_str(), c.saved)).collect::<Vec<_>>(), [("desk", true)]);
}

#[tokio::test]
async fn a_search_starting_a_conversation_gives_it_its_first_prompt() {
    let b = both(vec![], vec![ok()]).await;
    send_search(&b.h).await;
    let row = &b.h.gw.conversations()[0].conversation;
    assert_eq!((row.id.as_str(), row.first_prompt.as_str()), (SESSION, QUESTION));
    assert_eq!(b.h.gw.transcript(SESSION).unwrap(), [], "a search holds the latest items only: no conversation to keep");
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
    assert_eq!(h.gw.transcript(SESSION).unwrap().len(), 13);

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

#[tokio::test]
async fn a_search_under_a_rule_reaches_the_gateways_own_search() {
    let service = br#"{"output": "from the real service"}"#;
    let b = both(vec![], vec![raw_with(200, service, vec![("content-type", "application/json")]), raw_with(200, service, vec![("content-type", "application/json")])]).await;
    let h = &b.h;
    let unserved = || h.gw.conversations().into_iter().find(|x| x.conversation.id == SESSION).map(|x| (x.conversation.requests, x.conversation.served, x.conversation.unserved));

    // No rule: OpenAI's search service answers, and that is all there is to it.
    assert_eq!(send_search(h).await.bytes().await.unwrap().as_ref(), service);
    assert_eq!(unserved(), Some((1, 0, 0)));
    let rows = h.control(Method::GET, "/mirage/api/sessions").send().await.unwrap().json::<Value>().await.unwrap();
    assert!(rows[0].get("unserved").is_none(), "{rows}");

    // Under a rule the search is the gateway's to answer (`Gateway::codex_search`). It answers
    // none yet, so the service still does, and the conversation's row says a search read the
    // real web inside a test.
    h.gw.arm_target(h.env.path(), Variant::Tampered, &Target::Conversation { name: SESSION.into(), connection: None }).unwrap();
    assert_eq!(send_search(h).await.bytes().await.unwrap().as_ref(), service);
    assert_eq!(unserved(), Some((2, 0, 1)));
    let rows = h.control(Method::GET, "/mirage/api/sessions").send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!((rows[0]["unserved"].as_u64(), rows[0]["tier"].as_str()), (Some(1), Some("conversation")), "{rows}");
    assert_eq!(b.openai.last().json(), codex()["search"]["request"]);
}

#[tokio::test]
async fn the_gateways_own_errors_on_openai_paths_are_in_openais_envelope() {
    // No upstream listens where OpenAI requests are sent.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
    let h = harness_with(vec![], |config| config.openai_upstream = Some(format!("http://{closed}/v1"))).await;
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
    assert!(set.ends_with("/v1"));
    assert_eq!((status().await["upstream"].as_str(), status().await["openai_upstream"].as_str()), (Some(h.upstream_url()), Some(set.as_str())));
    h.gw.set_openai_upstream(None);
    assert!(status().await.get("openai_upstream").is_none(), "left out: OpenAI's own hosts");
    h.gw.set_openai_upstream(Some("http://127.0.0.1:9/v1/"));
    h.gw.set_upstream("http://127.0.0.1:10/");
    assert_eq!((h.gw.status().upstream.as_str(), h.gw.status().openai_upstream.as_deref()), ("http://127.0.0.1:10", Some("http://127.0.0.1:9/v1")));
}
