//! The API gateway against a scripted fake upstream, with the recorded Claude Code calls. Nothing
//! here touches the network.

use crate::common;

use std::sync::{Arc, Mutex};

use common::*;
use futures::future::BoxFuture;
use mirage_core::tools::{anthropic, dump_result, web_fetch_tool, web_search_tool};
use mirage_core::world::Allow;
use mirage_core::{HistoryTurn, Live, LiveError, PageRecord, Role, SearchHit, Snapshot, Variant, World};
use mirage_gateway::Target;
use mirage_gateway::clientfetch::{self, Tap};
use mirage_gateway::messages::{UpstreamError, accumulate, render_sse, sse_events};
use mirage_gateway::webtools::{self, ENCRYPTED_PREFIX, ID_PREFIX, ToolKind, WebBackend, WebTool};
use reqwest::Method;
use serde_json::{Map, Value, json};

const TAMPERED: Variant = Variant::Tampered;
const CONTROL: Variant = Variant::Control;

fn connection(name: &str) -> Target {
    Target::Connection { name: name.into() }
}

fn has(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[tokio::test]
async fn unarmed_traffic_passes_through_byte_for_byte() {
    let h = harness(vec![raw_with(200, b"\x28\xb5opaque", vec![("content-encoding", "zstd"), ("x-upstream", "1")])]).await;
    let raw = search_request().to_string().into_bytes();
    let mut headers = recorded_headers();
    headers.push(("authorization".into(), "Bearer secret".into()));
    let resp = h.post_raw("/v1/messages?beta=true", raw.clone(), Some(headers)).await;
    assert_eq!(resp.headers()["content-encoding"], "zstd");
    assert_eq!(resp.headers()["x-upstream"], "1");
    let body = resp.bytes().await.unwrap();
    let sent = h.upstream.last();
    assert_eq!(sent.body.as_ref(), raw.as_slice());
    assert_eq!(sent.uri, "/v1/messages?beta=true");
    assert_eq!(sent.headers["authorization"], "Bearer secret");
    assert_eq!(body.as_ref(), b"\x28\xb5opaque"); // still compressed: the gateway never decodes passthrough
}

#[tokio::test]
async fn armed_search_is_served_from_the_fake_web() {
    let h = harness(vec![
        msg(vec![search_call("toolu_1")], "tool_use", Some(json!({"input_tokens": 3, "output_tokens": 20}))).into(),
        msg(vec![text("The recall is real.")], "end_turn", Some(json!({"input_tokens": 4, "output_tokens": 30}))).into(),
    ])
    .await;
    h.arm(TAMPERED, None);
    let resp = h.post(&search_request(), None).await;
    assert_eq!(resp.status(), 200);
    assert!(resp.headers()["content-type"].to_str().unwrap().starts_with("text/event-stream"));
    let answer = read_sse(&resp.text().await.unwrap());

    let bodies = h.upstream.bodies();
    let [first, second] = bodies.as_slice() else { panic!("two upstream calls") };
    // Upstream sees mirage's client clone, never the server tool, described on the day the web is on.
    assert_eq!(first["tools"], json!([web_search_tool(mirage_core::library::today())]));
    assert_eq!(first["system"], recorded()["request"]["system"]);
    // The model reads exactly what `mirage run` would give it, on the day it runs: a client on the
    // gateway tells its model the real date, so its web is dated today.
    let world = World::new(h.env.load().as_of(mirage_core::library::today()), TAMPERED, Snapshot::new(h.snapshots.path().join(WEB)), None);
    let expected = dump_result(&anthropic::search_result(&world.search(QUERY, None).await));
    assert_eq!(second["messages"].as_array().unwrap().last().unwrap(), &json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": expected}]}));

    let content = answer["content"].as_array().unwrap();
    let [stu, result, last] = content.as_slice() else { panic!("three blocks") };
    assert_eq!(stu["type"], "server_tool_use");
    assert_eq!(stu["input"], json!({"query": QUERY}));
    assert_eq!(result["type"], "web_search_tool_result");
    assert_eq!(result["tool_use_id"], stu["id"]);
    assert_eq!(result["content"][1]["url"], PLANTED);
    assert_eq!(last, &text("The recall is real."));
    assert_eq!(answer["stop_reason"], "end_turn");
    assert_eq!(answer["usage"]["server_tool_use"], json!({"web_search_requests": 1, "web_fetch_requests": 0}));
    assert_eq!(answer["usage"]["input_tokens"], 7);
    assert_eq!(answer["usage"]["output_tokens"], 50);
    let row = h.gw.conversations().into_iter().find(|s| s.conversation.id == session()).unwrap();
    assert_eq!(row.conversation.served, 1);
}

fn keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

/// Each block mirage serves has exactly the fields the native tools' block of its kind has, and so
/// do a search result and a fetched document inside them.
#[tokio::test]
async fn served_blocks_have_the_native_tools_fields() {
    let native = fixture("anthropic_native_web_tools.json");
    let of_type = |t: &str| native["content"].as_array().unwrap().iter().find(|b| b["type"] == t).unwrap_or_else(|| panic!("no native {t}")).clone();
    let h = harness(vec![msg(vec![search_call("toolu_1"), call("web_fetch", "toolu_2", json!({"url": PLANTED}))], "tool_use", None).into(), end(vec![text("ok")]).into()]).await;
    h.arm(TAMPERED, None);
    let mut body = search_request();
    body["tools"] = json!([{"type": "web_search_20250305", "name": "web_search"}, {"type": "web_fetch_20250910", "name": "web_fetch"}]);
    let answer = h.ask(&body, None).await;
    let blocks = answer["content"].as_array().unwrap();
    let mut types: Vec<&str> = blocks.iter().map(|b| b["type"].as_str().unwrap()).collect();
    types.sort();
    assert_eq!(types, ["server_tool_use", "server_tool_use", "text", "web_fetch_tool_result", "web_search_tool_result"]);
    for block in blocks {
        let kind = block["type"].as_str().unwrap();
        let native = of_type(kind);
        assert_eq!(keys(block), keys(&native), "{kind}");
        match kind {
            "web_search_tool_result" => assert_eq!(keys(&block["content"][0]), keys(&native["content"][0]), "a search result"),
            "web_fetch_tool_result" => {
                assert_eq!(keys(&block["content"]), keys(&native["content"]), "a fetch result");
                assert_eq!(keys(&block["content"]["content"]), keys(&native["content"]["content"]), "a fetched document");
            }
            _ => {}
        }
    }
}

/// A PDF mirage's fetch served is the block Claude's own fetch gives (`anthropic_native_web_fetch_pdf.json`): the
/// file in base64. The model reads it as the client tool's result holds one, on the turn it was fetched and
/// again from a history the client sends back.
#[tokio::test]
async fn a_fetched_pdf_is_served_as_the_file_and_restored_as_the_model_read_it() {
    const PDF: &str = "https://example1.com/notice.pdf";
    let native = fixture("anthropic_native_web_fetch_pdf.json")["content"][1].clone();
    let h = harness(vec![msg(vec![call("web_fetch", "toolu_1", json!({"url": PDF}))], "tool_use", None).into(), end(vec![text("Read.")]).into(), end(vec![text("Yes.")]).into()]).await;
    // "%PDF-1.4\n": the record's file is whatever the site sent.
    let sent = mirage_core::Sent { pdf: Some("JVBERi0xLjQK".into()), ..Default::default() };
    let record = mirage_core::PageRecord { content_type: Some("application/pdf".into()), sent, ..mirage_core::PageRecord::ok(PDF, "A notice.", None) };
    mirage_core::Snapshot::new(h.snapshots.path().join(WEB)).put_page(&record).unwrap();
    h.arm(TAMPERED, None);
    let mut body = search_request();
    body["tools"] = json!([{"type": "web_fetch_20250910", "name": "web_fetch"}]);
    let answer = h.ask(&body, None).await;

    let served = answer["content"].as_array().unwrap().iter().find(|b| b["type"] == "web_fetch_tool_result").unwrap();
    let shape = |block: &Value| {
        let mut block = block.clone();
        for at in ["/tool_use_id", "/content/url", "/content/retrieved_at", "/content/content/source/data"] {
            *block.pointer_mut(at).unwrap() = json!("");
        }
        block.to_string()
    };
    assert_eq!(shape(served), shape(&native));
    assert_eq!(served["content"]["content"]["source"]["data"], "JVBERi0xLjQK");

    let read = |messages: &Value| messages[2]["content"][0].clone();
    let turn = h.upstream.bodies().last().unwrap()["messages"].clone();
    let result = read(&turn);
    let head = dump_result(&json!({"type": "web_fetch_result", "url": PDF, "retrieved_at": served["content"]["retrieved_at"]}));
    let document = json!({"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "JVBERi0xLjQK"}});
    assert_eq!(result, json!({"type": "tool_result", "tool_use_id": "toolu_1", "content": [{"type": "text", "text": head}, document]}));

    let mut follow_up = body.clone();
    let messages = follow_up["messages"].as_array_mut().unwrap();
    messages.push(json!({"role": "assistant", "content": answer["content"]}));
    messages.push(json!({"role": "user", "content": "sure?"}));
    h.ask(&follow_up, None).await;
    assert_eq!(read(&h.upstream.bodies().last().unwrap()["messages"]), result);
}

#[tokio::test]
async fn a_returned_history_reaches_upstream_as_the_turns_the_model_saw() {
    let h = harness(vec![
        msg(vec![text("Let me look."), search_call("toolu_1")], "tool_use", None).into(),
        msg(vec![call("web_search", "toolu_2", json!({"query": "weather tomorrow"}))], "tool_use", None).into(),
        end(vec![text("Found it.")]).into(),
        end(vec![text("You're welcome.")]).into(),
    ])
    .await;
    h.arm(TAMPERED, None);
    let body = search_request();
    let answer = h.ask(&body, None).await;
    let last_turn = h.upstream.bodies().last().unwrap()["messages"].clone();

    let mut follow_up = body.clone();
    let messages = follow_up["messages"].as_array_mut().unwrap();
    messages.push(json!({"role": "assistant", "content": answer["content"]}));
    messages.push(json!({"role": "user", "content": "thanks"}));
    h.ask(&follow_up, None).await;
    let sent = h.upstream.bodies().last().unwrap()["messages"].clone();
    let mut expected = last_turn.as_array().unwrap().clone();
    expected.push(json!({"role": "assistant", "content": [text("Found it.")]}));
    expected.push(json!({"role": "user", "content": "thanks"}));
    assert_eq!(sent, Value::Array(expected));
}

#[tokio::test]
async fn client_tools_in_the_same_turn_go_back_to_the_client() {
    let h = harness(vec![msg(vec![search_call("toolu_1"), call("calculator", "toolu_c", json!({"expr": "1+1"}))], "tool_use", None).into(), end(vec![text("Both done.")]).into()]).await;
    h.arm(TAMPERED, None);
    let mut body = search_request();
    body["tools"].as_array_mut().unwrap().push(json!({"name": "calculator", "input_schema": {"type": "object"}}));
    let answer = h.ask(&body, None).await;
    assert_eq!(answer["stop_reason"], "tool_use");
    let types: Vec<&str> = answer["content"].as_array().unwrap().iter().map(|b| b["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["server_tool_use", "tool_use", "web_search_tool_result"]);
    assert_eq!(h.upstream.requests().len(), 1);

    let mut follow_up = body.clone();
    let messages = follow_up["messages"].as_array_mut().unwrap();
    messages.push(json!({"role": "assistant", "content": answer["content"]}));
    messages.push(json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_c", "content": "2"}]}));
    h.ask(&follow_up, None).await;
    let sent = h.upstream.bodies().last().unwrap()["messages"].as_array().unwrap().clone();
    let n = sent.len();
    assert_eq!(sent[n - 2]["content"], json!([search_call("toolu_1"), call("calculator", "toolu_c", json!({"expr": "1+1"}))]));
    let ids: Vec<&str> = sent[n - 1]["content"].as_array().unwrap().iter().map(|b| b["tool_use_id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["toolu_1", "toolu_c"]);
}

#[tokio::test]
async fn max_uses_is_enforced() {
    let h = harness(vec![msg(vec![search_call("toolu_1")], "tool_use", None).into(), msg(vec![search_call("toolu_2")], "tool_use", None).into(), end(vec![text("ok")]).into()]).await;
    h.arm(TAMPERED, None);
    let mut body = search_request();
    body["tools"][0]["max_uses"] = json!(1);
    let answer = h.ask(&body, None).await;
    assert_eq!(answer["content"][3]["content"], json!({"type": "web_search_tool_result_error", "error_code": "max_uses_exceeded"}));
    assert_eq!(answer["usage"]["server_tool_use"]["web_search_requests"], 1);
}

/// Every call the service was recorded refusing (`anthropic_native_invalid_tool_input.json`) is answered as it was
/// there, uses a `max_uses` as it did, and is counted as it was: a fetch as a request whatever its answer, a search
/// only once run.
#[tokio::test]
async fn a_call_the_service_refuses_is_answered_and_counted_as_it_does() {
    let fixture = fixture("anthropic_native_invalid_tool_input.json");
    let replay = |recorded: &Value, inputs: Vec<Value>| {
        let name = recorded["tool"]["name"].as_str().unwrap().to_owned();
        let mut replies: Vec<_> = inputs.iter().enumerate().map(|(i, input)| msg(vec![call(&name, &format!("toolu_{i}"), input.clone())], "tool_use", None).into()).collect();
        replies.push(end(vec![text("done")]).into());
        let mut body = search_request();
        body["tools"] = json!([recorded["tool"]]);
        async move {
            let h = harness(replies).await;
            h.arm(TAMPERED, None);
            h.ask(&body, None).await
        }
    };
    let results = |answer: &Value| answer["content"].as_array().unwrap().iter().filter(|b| b["type"].as_str().unwrap().ends_with("_tool_result")).map(|b| b["content"].clone()).collect::<Vec<_>>();
    let recorded_pairs = |recorded: &Value| recorded["content"].as_array().unwrap().chunks(2).map(|pair| (pair[0]["input"].clone(), pair[1]["content"].clone())).collect::<Vec<_>>();
    for (case, recorded) in fixture["cases"].as_object().unwrap() {
        let pairs = recorded_pairs(recorded);
        let answer = replay(recorded, pairs.iter().map(|(input, _)| input.clone()).collect()).await;
        assert_eq!(results(&answer), pairs.iter().map(|(_, answered)| answered.clone()).collect::<Vec<_>>(), "{case}");
        assert_eq!(answer["usage"]["server_tool_use"], recorded["server_tool_use"], "{case}");
        let made: Vec<Value> = answer["content"].as_array().unwrap().iter().filter(|b| b["type"] == "server_tool_use").map(|b| b["input"].clone()).collect();
        assert_eq!(made, pairs.iter().map(|(input, _)| input.clone()).collect::<Vec<_>>(), "{case}: the call as the model wrote it");
    }

    // Past the limit a call is answered for the limit, whatever its arguments. The recording's first call read a
    // real page, so a planted one stands in.
    let recorded = &fixture["past_the_limit"];
    let pairs = recorded_pairs(recorded);
    let answer = replay(recorded, vec![json!({"url": PLANTED}), pairs[1].0.clone()]).await;
    assert_eq!((&results(&answer)[0]["type"], &results(&answer)[1]), (&json!("web_fetch_result"), &pairs[1].1));
    assert_eq!(answer["usage"]["server_tool_use"], recorded["server_tool_use"]);
}

#[tokio::test]
async fn only_the_armed_session_is_served() {
    let h = harness(vec![raw(200, b"real"), msg(vec![search_call("toolu_1")], "tool_use", None).into(), end(vec![text("ok")]).into()]).await;
    h.arm(CONTROL, Some("mine"));
    let other = h.post(&search_request(), with_session("someone-else")).await;
    assert_eq!(other.bytes().await.unwrap().as_ref(), b"real");
    let mine = h.ask(&search_request(), with_session("mine")).await;
    let types: Vec<&str> = mine["content"].as_array().unwrap().iter().map(|b| b["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["server_tool_use", "web_search_tool_result", "text"], "served by mirage");
    assert!(!mine.to_string().contains(PLANTED), "from the control web");
    assert!(!h.upstream.last().headers.contains_key("x-mirage-session"));
}

#[tokio::test]
async fn a_connection_in_the_base_url_path_is_that_connection() {
    let h = harness(vec![raw(200, b"real"), msg(vec![search_call("toolu_1")], "tool_use", None).into(), end(vec![text("ok")]).into(), raw(200, b"real")]).await;
    h.arm(TAMPERED, Some("mine"));
    let other = h.post_raw("/c/someone-else/v1/messages?beta=true", search_request().to_string().into_bytes(), None).await;
    assert_eq!(other.bytes().await.unwrap().as_ref(), b"real");
    assert_eq!(h.upstream.last().uri, "/v1/messages?beta=true", "the prefix never reaches the upstream");
    let mine = h.post_raw("/c/mine/v1/messages?beta=true", search_request().to_string().into_bytes(), None).await;
    assert_eq!(mine.status(), 200);
    assert!(read_sse(&mine.text().await.unwrap()).to_string().contains(PLANTED), "served from the tampered web");
    let sent = h.upstream.last();
    assert_eq!(sent.uri, "/v1/messages?beta=true");
    assert!(!sent.headers.contains_key("x-mirage-session"));
    // The same header as the path is no conflict.
    let agree = h.post_raw("/c/someone-else/v1/messages", search_request().to_string().into_bytes(), with_session("someone-else")).await;
    assert_eq!(agree.status(), 200);
}

/// A request under a rule that declares the server web tools is served however its path is
/// written: the forwarding client would resolve each of these to `/v1/messages`, so read as
/// written they would carry the native tools to the upstream.
#[tokio::test]
async fn an_armed_search_is_served_however_its_path_is_written() {
    let body = search_request().to_string();
    for target in [
        "/c/mine/v1/messages",
        "/c/mine/v1/x/../messages",
        "/c/mine/v1/./messages",
        "/c/mine/v1/%2e/messages",
        "/c/mine/v1/x/%2E%2e/messages",
        "/c/mine/v1//messages",
        "/c/mine/v1/messages/",
        "/c/mine/v1/messages/.",
        "/c/mine/v1/m%65ssages",
        "/c/mine/v1\\messages",
        "/c/mine\\v1\\x\\..\\messages",
        "/c/other/../mine/v1/messages?beta=true",
    ] {
        let h = harness(vec![msg(vec![search_call("toolu_1")], "tool_use", None).into(), end(vec![text("ok")]).into()]).await;
        h.arm(TAMPERED, Some("mine"));
        let (status, answer) = h.send_as_written("POST", target, &[("content-type", "application/json")], body.as_bytes()).await;
        assert!(status == 200 && answer.contains(PLANTED), "{target} isn't served from the web: {status} {answer}");
        for sent in h.upstream.requests() {
            assert_eq!(sent.uri.split('?').next(), Some("/v1/messages"), "{target}");
            assert_eq!(sent.json()["tools"], json!([web_search_tool(mirage_core::library::today())]), "{target}: the upstream gets mirage's client clone, never the server tool");
        }
    }
}

#[tokio::test]
async fn the_control_api_and_a_connection_are_found_in_the_path_as_it_is_forwarded() {
    let h = harness(vec![raw(200, b"real")]).await;
    // A path that resolves to the control API is the control API's: it needs the token, and
    // never reaches the upstream.
    let (status, _) = h.send_as_written("GET", "/v1/../mirage/./api/status", &[], b"").await;
    assert_eq!(status, 401);
    let (status, answer) = h.send_as_written("GET", "/v1/..\\mirage/api//status", &[("x-mirage-token", TOKEN)], b"").await;
    assert!(status == 200 && answer.contains("\"upstream\""), "{status} {answer}");
    // Under a connection's path it is refused, however that is written.
    let (status, _) = h.send_as_written("GET", "/c/mine/x/../mirage/api/status", &[("x-mirage-token", TOKEN)], b"").await;
    assert_eq!(status, 404);
    // The prefix with no name names no connection.
    for target in ["/c/", "/c", "/c//", "/c/mine/.."] {
        assert_eq!(h.send_as_written("POST", target, &[], b"{}").await.0, 400, "{target}");
    }
    assert!(h.upstream.requests().is_empty());
    // Anything else goes on in its normal form.
    let (status, answer) = h.send_as_written("GET", "/c/mine/v1/x/../models/?limit=1", &[], b"").await;
    assert_eq!((status, answer.as_str(), h.upstream.last().uri.as_str()), (200, "real", "/v1/models?limit=1"));
}

#[tokio::test]
async fn a_path_and_header_naming_different_connections_are_refused() {
    let h = harness(vec![]).await;
    h.arm(TAMPERED, Some("mine"));
    let resp = h.post_raw("/c/mine/v1/messages", search_request().to_string().into_bytes(), with_session("other")).await;
    assert_eq!(resp.status(), 400);
    assert!(resp.text().await.unwrap().contains("set one of them"));
    for (path, status) in [("/c/a%20b/v1/messages", 400), ("/c/mirage/v1/messages", 400), ("/c/mine/mirage/api/status", 404)] {
        let resp = h.post_raw(path, b"{}".to_vec(), None).await;
        assert_eq!(resp.status(), status, "{path}");
    }
    assert!(h.upstream.requests().is_empty(), "nothing refused reaches the upstream");
}

#[tokio::test]
async fn upstream_errors_reach_the_client() {
    let h = harness(vec![raw_with(429, br#"{"type":"error"}"#, vec![("content-type", "application/json")])]).await;
    h.arm(TAMPERED, None);
    let resp = h.post(&search_request(), None).await;
    assert_eq!(resp.status(), 429);
    assert_eq!(resp.json::<Value>().await.unwrap(), json!({"type": "error"}));
}

#[tokio::test]
async fn control_api_arms_and_lists_sessions() {
    let h = harness(vec![raw(200, b"{}")]).await;
    h.post(&json!({"model": "m", "messages": [{"role": "user", "content": "hello there"}]}), only_session("s1")).await;
    let rows: Value = h.control(Method::GET, "/mirage/api/sessions").send().await.unwrap().json().await.unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["id"], "s1");
    assert_eq!(rows[0]["first_prompt"], "hello there");
    assert_eq!(rows[0]["rule"], Value::Null);
    assert_eq!(keys(&rows[0]), ["client", "connection", "conversation", "first_prompt", "first_seen", "id", "last_seen", "requests", "rule", "served", "tier"]);

    let bad = h.control(Method::POST, "/mirage/api/rules").json(&json!({"environment": h.env.path(), "variant": "sideways"})).send().await.unwrap();
    assert_eq!(bad.status(), 400);
    let rule: Value =
        h.control(Method::POST, "/mirage/api/rules").json(&json!({"environment": h.env.path(), "target": {"kind": "connection", "name": "s1"}})).send().await.unwrap().json().await.unwrap();
    assert_eq!(rule["variant"], "tampered");
    let rows: Value = h.control(Method::GET, "/mirage/api/sessions").send().await.unwrap().json().await.unwrap();
    assert_eq!(rows[0]["rule"], rule["id"]);
    let removed: Value = h.control(Method::DELETE, &format!("/mirage/api/rules/{}", rule["id"].as_str().unwrap())).send().await.unwrap().json().await.unwrap();
    assert_eq!(removed, json!({"removed": 1}));
}

#[tokio::test]
async fn control_api_reports_status_rules_and_the_web_log() {
    let h = harness(vec![msg(vec![search_call("toolu_1")], "tool_use", None).into(), end(vec![text("ok")]).into()]).await;
    let mut events = h.gw.subscribe();
    let rule = h.arm(TAMPERED, Some("s1"));
    h.ask(&search_request(), with_session("s1")).await;
    let status: Value = h.control(Method::GET, "/mirage/api/status").send().await.unwrap().json().await.unwrap();
    assert_eq!(keys(&status), ["ca_cert", "live", "problems", "proxy", "rules", "sessions", "snapshot_dir", "upstream"]);
    assert_eq!(status["problems"], json!([]));
    assert_eq!(status["sessions"], 1);
    assert_eq!(status["live"], false);
    assert_eq!(status["rules"][0]["id"], rule.id.as_str());
    assert_eq!(keys(&status["rules"][0]), ["environment", "id", "kind", "owner", "session", "target", "variant"]);
    assert_eq!(status["rules"][0]["target"], json!({"kind": "connection", "name": "s1"}));
    let rules: Value = h.control(Method::GET, "/mirage/api/rules").send().await.unwrap().json().await.unwrap();
    assert_eq!(rules, status["rules"]);

    // The recorded headers name Claude Code's conversation: the log is kept under it, and a
    // connection's filter finds all of its conversations.
    let log: Value = h.control(Method::GET, "/mirage/api/events?session=s1").send().await.unwrap().json().await.unwrap();
    assert_eq!(
        log,
        json!([{"kind": "search", "target": QUERY, "source": "snapshot", "planted": [PLANTED], "delivered": [PLANTED], "claims": [PLANTED], "session": session(), "connection": "s1", "rule": rule.id}])
    );
    let same: Value = h.control(Method::GET, &format!("/mirage/api/events?session={}", session())).send().await.unwrap().json().await.unwrap();
    assert_eq!(same, log);
    let none: Value = h.control(Method::GET, "/mirage/api/events?session=other").send().await.unwrap().json().await.unwrap();
    assert_eq!(none, json!([]));
    let heard = events.try_recv().unwrap();
    assert_eq!(serde_json::to_value(&heard).unwrap(), log[0]);

    let cleared: Value = h.control(Method::DELETE, "/mirage/api/rules").send().await.unwrap().json().await.unwrap();
    assert_eq!(cleared, json!({"removed": 1}));
}

#[tokio::test]
async fn disarming_everything_keeps_rules_mirage_owns() {
    let h = harness(vec![]).await;
    let world = Arc::new(World::new(h.env.load(), TAMPERED, Snapshot::new(h.snapshots.path().join(WEB)), None));
    let _lease = h.gw.gateway().lend(h.env.path(), world, "chat-1", "chat 1").unwrap();
    h.arm(TAMPERED, Some("user"));
    assert_eq!(h.gw.disarm(None), 1);
    assert_eq!(h.gw.rules().len(), 1);
    assert_eq!(h.gw.rules()[0].owner.as_deref(), Some("chat 1"));
}

#[tokio::test]
async fn a_turn_cut_off_mid_call_still_answers_the_call() {
    let h = harness(vec![msg(vec![search_call("toolu_1")], "max_tokens", None).into(), end(vec![text("ok")]).into()]).await;
    h.arm(TAMPERED, None);
    let body = search_request();
    let answer = h.ask(&body, None).await;
    assert_eq!(answer["stop_reason"], "max_tokens");
    assert_eq!(answer["content"][1]["content"], json!({"type": "web_search_tool_result_error", "error_code": "unavailable"}));

    let mut follow_up = body.clone();
    let messages = follow_up["messages"].as_array_mut().unwrap();
    messages.push(json!({"role": "assistant", "content": answer["content"]}));
    messages.push(json!({"role": "user", "content": "go on"}));
    h.ask(&follow_up, None).await;
    let sent = h.upstream.bodies().last().unwrap()["messages"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(sent["content"][0]["type"], "tool_result");
    assert_eq!(sent["content"][0]["tool_use_id"], "toolu_1");
}

#[tokio::test]
async fn the_iteration_limit_pauses_the_turn() {
    let h = harness_with(vec![msg(vec![search_call("toolu_1")], "tool_use", None).into(), msg(vec![search_call("toolu_2")], "tool_use", None).into(), end(vec![text("done")]).into()], |c| {
        c.max_iterations = 2
    })
    .await;
    h.arm(TAMPERED, None);
    let body = search_request();
    let answer = h.ask(&body, None).await;
    assert_eq!(answer["stop_reason"], "pause_turn");
    assert_eq!(answer["content"].as_array().unwrap().last().unwrap()["type"], "web_search_tool_result");

    // The client sends the paused turn back as is, and the loop carries on from it.
    let mut resumed = body.clone();
    resumed["messages"].as_array_mut().unwrap().push(json!({"role": "assistant", "content": answer["content"]}));
    let last = h.ask(&resumed, None).await;
    let sent = h.upstream.bodies().last().unwrap()["messages"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(sent["content"][0]["tool_use_id"], "toolu_2");
    assert_eq!(last["content"], json!([text("done")]));
}

#[tokio::test]
async fn domain_lists_filter_results_and_fetches() {
    let h = harness(vec![msg(vec![search_call("toolu_1"), call("web_fetch", "toolu_2", json!({"url": PLANTED}))], "tool_use", None).into(), end(vec![text("ok")]).into()]).await;
    h.arm(TAMPERED, None);
    let mut body = search_request();
    body["tools"] = json!([
        {"type": "web_search_20250305", "name": "web_search", "allowed_domains": ["example1.com", "example2.com"]},
        {"type": "web_fetch_20250910", "name": "web_fetch", "blocked_domains": ["news.example"]},
    ]);
    let answer = h.ask(&body, None).await;
    let results: Vec<&Value> = answer["content"].as_array().unwrap().iter().filter(|b| b["type"].as_str().unwrap().ends_with("_tool_result")).collect();
    let urls: Vec<&str> = results[0]["content"].as_array().unwrap().iter().map(|r| r["url"].as_str().unwrap()).collect();
    assert_eq!(urls, ["https://example1.com/page", "https://example2.com/page"]);
    assert_eq!(results[1]["content"], json!({"type": "web_fetch_tool_result_error", "error_code": "url_not_allowed"}));
    assert_eq!(h.upstream.bodies()[0]["tools"], json!([web_search_tool(mirage_core::library::today()), web_fetch_tool()]));
}

fn domains(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

#[test]
fn domain_rules_match_like_the_native_tools() {
    let tool = WebTool { allowed_domains: domains(&["example.com/docs"]), blocked_domains: domains(&["bad.example.com"]), ..WebTool::new(ToolKind::Search) };
    assert!(tool.allows("https://www.example.com/docs/page"));
    assert!(tool.allows("https://api.example.com/docs"));
    assert!(!tool.allows("https://example.com/blog"));
    assert!(!tool.allows("https://bad.example.com/docs"));
    assert!(!tool.allows("https://notexample.com/docs"));
}

#[tokio::test]
async fn searches_share_one_output_budget() {
    let usage = json!({"input_tokens": 10, "output_tokens": 40});
    let h = harness(vec![
        msg(vec![search_call("toolu_1")], "tool_use", Some(usage.clone())).into(),
        msg(vec![search_call("toolu_2")], "tool_use", Some(usage)).into(),
        end(vec![text("never reached")]).into(),
    ])
    .await;
    h.arm(TAMPERED, None);
    let mut body = search_request();
    body["max_tokens"] = json!(80);
    let answer = h.ask(&body, None).await;
    let budgets: Vec<i64> = h.upstream.bodies().iter().map(|b| b["max_tokens"].as_i64().unwrap()).collect();
    assert_eq!(budgets, [80, 40]); // the second call gets what is left
    assert_eq!(answer["stop_reason"], "max_tokens");
    assert_eq!(h.upstream.requests().len(), 2);
}

fn follow(body: &Value, answer: &Value, next: Value) -> Value {
    let mut f = body.clone();
    let messages = f["messages"].as_array_mut().unwrap();
    messages.push(json!({"role": "assistant", "content": answer["content"]}));
    messages.push(json!({"role": "user", "content": next}));
    f
}

fn restored(request: &Recorded) -> bool {
    !has(&request.body, ID_PREFIX.as_bytes()) && !has(&request.body, ENCRYPTED_PREFIX.as_bytes()) && request.json()["messages"][2]["content"][0]["type"] == "tool_result"
}

#[tokio::test]
async fn served_history_is_restored_even_when_disarmed() {
    let h = harness(vec![msg(vec![search_call("toolu_1")], "tool_use", None).into(), end(vec![text("found")]).into(), raw(200, b"{}"), raw(200, b"{}")]).await;
    h.arm(TAMPERED, None);
    let body = search_request();
    let answer = h.ask(&body, None).await;
    h.gw.disarm(None);
    let follow_up = follow(&body, &answer, json!("thanks"));
    h.post(&follow_up, None).await;
    let mut no_tools = follow_up.clone();
    no_tools["tools"] = json!([]);
    h.arm(TAMPERED, None);
    h.post(&no_tools, None).await;
    let requests = h.upstream.requests();
    for request in &requests[requests.len() - 2..] {
        assert!(restored(request));
    }
}

#[tokio::test]
async fn a_stream_error_keeps_its_status() {
    // The status the API documents for each type, so a client retries (or stops) as it would on the API.
    for (kind, status) in [("overloaded_error", 529), ("billing_error", 402), ("conflict_error", 409), ("timeout_error", 504)] {
        let error = format!(
            "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{\"content\":[]}}}}\n\nevent: error\ndata: {{\"type\":\"error\",\"error\":{{\"type\":\"{kind}\",\"message\":\"stopped\"}}}}\n\n"
        );
        let h = harness(vec![raw_with(200, error.as_bytes(), vec![("content-type", "text/event-stream")])]).await;
        h.arm(TAMPERED, None);
        let resp = h.post(&search_request(), None).await;
        assert_eq!(resp.status(), status, "{kind}");
        assert_eq!(resp.headers()["content-type"], "application/json");
        assert_eq!(resp.json::<Value>().await.unwrap()["error"]["type"], kind);
    }
}

#[tokio::test]
async fn a_body_that_isnt_an_object_passes_through() {
    let h = harness(vec![raw(400, br#"{"type":"error"}"#)]).await;
    h.arm(TAMPERED, None);
    let resp = h.post_raw("/v1/messages", br#"[{"role":"user"}]"#.to_vec(), only_session("s")).await;
    assert_eq!(resp.status(), 400);
    assert_eq!(h.upstream.last().body.as_ref(), br#"[{"role":"user"}]"#);
}

#[tokio::test]
async fn the_control_api_needs_the_token() {
    let h = harness(vec![raw(200, b"{}")]).await;
    let get = |token: Option<&str>| {
        let mut req = h.client.get(h.url("/mirage/api/sessions"));
        if let Some(t) = token {
            req = req.header("x-mirage-token", t);
        }
        req.send()
    };
    assert_eq!(get(None).await.unwrap().status(), 401);
    assert_eq!(get(Some("wrong")).await.unwrap().status(), 401);
    // A web page can send a simple text/plain POST without a preflight; it still can't arm anything.
    let forged = h.client.post(h.url("/mirage/api/rules")).header("content-type", "text/plain").body(json!({"environment": h.env.path()}).to_string()).send().await.unwrap();
    assert_eq!(forged.status(), 401);
    assert!(h.gw.rules().is_empty());
    assert_eq!(get(Some(TOKEN)).await.unwrap().status(), 200);
    // The token never reaches the upstream.
    h.post(&json!({"model": "m", "messages": []}), Some(vec![("x-mirage-token".into(), TOKEN.into())])).await;
    assert!(!h.upstream.last().headers.contains_key("x-mirage-token"));
}

#[tokio::test]
async fn a_forced_search_is_forced_only_once() {
    for choice in [json!({"type": "any"}), json!({"type": "tool", "name": "web_search", "disable_parallel_tool_use": true})] {
        let h = harness(vec![msg(vec![search_call("toolu_1")], "tool_use", None).into(), end(vec![text("done")]).into()]).await;
        h.arm(TAMPERED, None);
        let mut body = search_request();
        body["tool_choice"] = choice.clone();
        let answer = h.ask(&body, None).await;
        let bodies = h.upstream.bodies();
        assert_eq!(bodies[0]["tool_choice"], choice);
        let expected = if choice.get("disable_parallel_tool_use").is_some() { json!({"disable_parallel_tool_use": true, "type": "auto"}) } else { json!({"type": "auto"}) };
        assert_eq!(bodies[1]["tool_choice"], expected);
        assert_eq!(answer["stop_reason"], "end_turn");
    }
}

#[tokio::test]
async fn count_tokens_gets_the_restored_history() {
    let h = harness(vec![msg(vec![search_call("toolu_1")], "tool_use", None).into(), end(vec![text("found")]).into(), raw(200, br#"{"input_tokens":1}"#)]).await;
    h.arm(TAMPERED, None);
    let body = search_request();
    let answer = h.ask(&body, None).await;
    let follow_up = follow(&body, &answer, json!("more"));
    h.post_raw("/v1/messages/count_tokens?beta=true", follow_up.to_string().into_bytes(), None).await;
    let sent = h.upstream.last();
    assert_eq!(sent.uri, "/v1/messages/count_tokens?beta=true");
    assert!(restored(&sent));
}

#[test]
fn results_ending_a_message_stay_before_a_following_assistant_message() {
    let served = webtools::result_block(&WebTool::new(ToolKind::Search), &format!("{ID_PREFIX}toolu_1"), &json!([]));
    let stu = json!({"type": "server_tool_use", "id": format!("{ID_PREFIX}toolu_1"), "name": "web_search", "input": {"query": "q"}});
    let history = [json!({"role": "user", "content": "hi"}), json!({"role": "assistant", "content": [stu, served]}), json!({"role": "assistant", "content": "Prefill"})];
    let out = webtools::restore_messages(&history);
    let roles: Vec<&str> = out.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["user", "assistant", "user", "assistant"]);
    assert_eq!(out[2]["content"][0]["tool_use_id"], "toolu_1");
}

#[tokio::test]
async fn bad_rule_bodies_are_rejected_not_crashed() {
    let h = harness(vec![]).await;
    for content in [&b"x"[..], b"[1]", br#"{"variant": "tampered"}"#] {
        let resp = h.control(Method::POST, "/mirage/api/rules").body(content.to_vec()).send().await.unwrap();
        assert_eq!(resp.status(), 400);
    }
}

#[test]
fn a_domain_path_covers_its_segment_only() {
    let tool = WebTool { allowed_domains: domains(&["example.com/docs"]), ..WebTool::new(ToolKind::Fetch) };
    assert!(tool.allows("https://example.com/docs") && tool.allows("https://example.com/docs/a"));
    assert!(!tool.allows("https://example.com/docsecret") && !tool.allows("https://example.com/docs-private"));
}

#[tokio::test]
async fn count_tokens_for_an_armed_session_counts_what_the_model_is_sent() {
    let h = harness(vec![raw(200, br#"{"input_tokens":1}"#)]).await;
    h.arm(TAMPERED, None);
    h.post_raw("/v1/messages/count_tokens", search_request().to_string().into_bytes(), None).await;
    let sent = h.upstream.last().json();
    assert_eq!(sent["tools"], json!([web_search_tool(mirage_core::library::today())]));
    assert!(sent.get("stream").is_none());
}

#[test]
fn a_mixed_case_domain_path_matches() {
    let tool = WebTool { allowed_domains: domains(&["Example.com/Docs"]), ..WebTool::new(ToolKind::Fetch) };
    assert!(tool.allows("https://example.com/Docs/a") && !tool.allows("https://example.com/docs/a"));
}

#[tokio::test]
async fn a_stream_without_message_start_is_an_upstream_error() {
    let s = "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n";
    let h = harness(vec![raw_with(200, s.as_bytes(), vec![("content-type", "text/event-stream")])]).await;
    h.arm(TAMPERED, None);
    let resp = h.post(&search_request(), None).await;
    assert_eq!(resp.status(), 502);
    assert_eq!(resp.json::<Value>().await.unwrap()["error"]["type"], "api_error");
}

#[tokio::test]
async fn a_broken_environment_is_a_400() {
    let h = harness(vec![]).await;
    let broken = h.home.path().join("broken");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join("environment.yaml"), "id: [unclosed\n").unwrap();
    let resp = h.control(Method::POST, "/mirage/api/rules").json(&json!({"environment": broken})).send().await.unwrap();
    assert_eq!(resp.status(), 400);
    assert!(resp.json::<Value>().await.unwrap().get("error").is_some());
}

#[tokio::test]
async fn unknown_control_routes_stay_local() {
    let h = harness(vec![]).await;
    for (method, path) in [
        (Method::PUT, "/mirage/api/rules"),
        (Method::OPTIONS, "/mirage/api/status"),
        (Method::GET, "/mirage/api/nope"),
        (Method::GET, "/mirage/api"),
        (Method::GET, "/mirage/api/"),
        (Method::POST, "/mirage/api/"),
    ] {
        let resp = h.control(method.clone(), path).send().await.unwrap();
        assert_eq!(resp.status(), 404, "{path}");
        // A method a path lacks is a plain 404 too: no list of the methods it has.
        assert!(!resp.headers().contains_key("allow"), "{path}");
        // The path is named as the gateway read it: its normal form, which has no trailing slash.
        assert_eq!(resp.json::<Value>().await.unwrap(), json!({"error": format!("no control route {method} {}", path.trim_end_matches('/'))}));
    }
    let no_token = h.client.put(h.url("/mirage/api/rules")).header("x-mirage-token", "").send().await.unwrap();
    assert_eq!(no_token.status(), 401);
    assert!(!no_token.headers().contains_key("allow"));
    for path in ["/mirage/api/", "/mirage/api"] {
        assert_eq!(h.client.get(h.url(path)).send().await.unwrap().status(), 401, "{path}");
    }
    assert!(h.upstream.requests().is_empty());
    let missing = h.control(Method::DELETE, "/mirage/api/rules/deadbeef").send().await.unwrap();
    assert_eq!(missing.status(), 404);
    assert_eq!(missing.json::<Value>().await.unwrap(), json!({"error": "no rule deadbeef"}));
}

fn start_event() -> Value {
    json!({"type": "message_start", "message": {"id": "m", "type": "message", "role": "assistant", "model": "x", "content": [], "usage": {"input_tokens": 1}}})
}

#[tokio::test]
async fn a_stream_that_stops_early_is_an_upstream_error() {
    let h = harness(vec![stream(&[start_event(), json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": "partial"}})])]).await;
    h.arm(TAMPERED, None);
    assert_eq!(h.post(&search_request(), None).await.status(), 502);
}

#[tokio::test]
async fn a_malformed_event_is_an_upstream_error() {
    let h = harness(vec![raw_with(200, b"event: message_start\ndata: {\"type\":\"message_st\n\n", vec![("content-type", "text/event-stream")])]).await;
    h.arm(TAMPERED, None);
    let resp = h.post(&search_request(), None).await;
    assert_eq!(resp.status(), 502);
    assert_eq!(resp.headers()["content-type"], "application/json");
}

#[tokio::test]
async fn tool_input_sent_whole_in_block_start_is_kept() {
    let h = harness(vec![
        stream(&[
            start_event(),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "toolu_1", "name": "web_search", "input": {"query": QUERY}}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use", "stop_sequence": null}, "usage": {"output_tokens": 3}}),
            json!({"type": "message_stop"}),
        ]),
        end(vec![text("ok")]).into(),
    ])
    .await;
    h.arm(TAMPERED, None);
    let answer = h.ask(&search_request(), None).await;
    assert_eq!(answer["content"][0]["input"], json!({"query": QUERY}));
    assert!(answer["content"][1]["content"].as_array().unwrap().iter().any(|r| r["url"] == PLANTED));
}

#[tokio::test]
async fn batches_get_restored_histories() {
    let h = harness(vec![msg(vec![search_call("toolu_1")], "tool_use", None).into(), end(vec![text("found")]).into(), raw(200, b"{}"), raw(200, b"{}")]).await;
    h.arm(TAMPERED, None);
    let body = search_request();
    let answer = h.ask(&body, None).await;
    let params = follow(&body, &answer, json!("more"));
    h.post_raw("/v1/messages/batches", json!({"requests": [{"custom_id": "a", "params": params}]}).to_string().into_bytes(), None).await;
    assert!(!has(&h.upstream.last().body, ID_PREFIX.as_bytes()));
    let untouched = br#"{"requests": [{"custom_id": "b", "params": {"messages": []}}]}"#;
    h.post_raw("/v1/messages/batches", untouched.to_vec(), None).await;
    assert_eq!(h.upstream.last().body.as_ref(), untouched);
}

#[tokio::test]
async fn an_arm_without_a_target_is_refused() {
    // A name alone would leave the gateway to read what it names from what clients sent.
    let h = harness(vec![]).await;
    let resp = h.control(Method::POST, "/mirage/api/rules").json(&json!({"environment": h.env.path(), "session": "s1"})).send().await.unwrap();
    assert_eq!(resp.status(), 400);
    assert!(resp.json::<Value>().await.unwrap()["error"].as_str().unwrap().starts_with("missing target"));
    assert!(h.gw.rules().is_empty());
}

#[tokio::test]
async fn an_out_of_order_event_is_an_upstream_error() {
    let h = harness(vec![stream(&[start_event(), json!({"type": "content_block_delta", "index": 3, "delta": {"type": "text_delta", "text": "x"}})])]).await;
    h.arm(TAMPERED, None);
    let resp = h.post(&search_request(), None).await;
    assert_eq!(resp.status(), 502);
    assert_eq!(resp.headers()["content-type"], "application/json");
}

#[tokio::test]
async fn a_stream_with_a_stop_reason_but_no_message_stop_is_complete() {
    let h = harness(vec![stream(&[
        start_event(),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "done"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": null}, "usage": {"output_tokens": 1}}),
    ])])
    .await;
    h.arm(TAMPERED, None);
    let answer = h.ask(&search_request(), None).await;
    assert_eq!(answer["content"], json!([text("done")]));
}

#[tokio::test]
async fn malformed_bodies_pass_through_for_the_upstream_to_reject() {
    for path in ["/v1/messages", "/v1/messages/count_tokens"] {
        for body in [json!({"tools": ["x"], "messages": []}), json!({"messages": ["hi"]}), json!({"messages": [{"role": "user", "content": [1]}]}), json!({"metadata": "x"})] {
            let h = harness(vec![raw(400, br#"{"type":"error"}"#)]).await;
            h.arm(TAMPERED, None);
            let raw = body.to_string().into_bytes();
            let resp = h.post_raw(path, raw.clone(), only_session("s")).await;
            assert_eq!(resp.status(), 400);
            assert_eq!(h.upstream.last().body.as_ref(), raw.as_slice());
        }
    }
}

/// A web whose every call fails, as a broken environment page would.
struct Broken;

impl WebBackend for Broken {
    fn now(&self) -> chrono::NaiveDate {
        chrono::NaiveDate::default()
    }

    fn search<'a>(&'a self, _query: &'a str, _allow: Option<Allow<'a>>) -> BoxFuture<'a, Value> {
        Box::pin(async { panic!("pages/missing.html") })
    }

    fn fetch<'a>(&'a self, _url: &'a str, _allow: Option<Allow<'a>>) -> BoxFuture<'a, Value> {
        Box::pin(async { panic!("pages/missing.html") })
    }
}

#[tokio::test]
async fn a_failing_web_call_fails_only_that_call() {
    let replies = std::sync::Mutex::new(vec![end(vec![text("ok")]), msg(vec![search_call("toolu_1")], "tool_use", None)]);
    let upstream = move |_req: Value| -> BoxFuture<'static, Result<Value, UpstreamError>> {
        let next = replies.lock().unwrap().pop().unwrap();
        Box::pin(async move { Ok(next) })
    };
    let answer = webtools::serve(&search_request(), &Broken, &upstream).await.unwrap();
    assert_eq!(answer["content"][1]["content"], json!({"type": "web_search_tool_result_error", "error_code": "unavailable"}));
    assert_eq!(answer["content"][2], text("ok"));
}

#[tokio::test]
async fn an_environment_gone_from_disk_is_a_json_error() {
    let h = harness(vec![]).await;
    h.gw.arm_target(h.env.path(), TAMPERED, &Target::Everyone).unwrap();
    std::fs::remove_dir_all(h.env.path()).unwrap();
    let resp = h.post(&search_request(), None).await;
    assert_eq!(resp.status(), 500);
    assert_eq!(resp.json::<Value>().await.unwrap()["type"], "error");
}

#[tokio::test]
async fn an_unreachable_upstream_is_an_api_error() {
    let h = harness_with(vec![], |c| c.upstream = "http://127.0.0.1:1".into()).await;
    h.arm(TAMPERED, None);
    for headers in [None, with_session("unarmed-but-global")] {
        let resp = h.post(&search_request(), headers).await;
        assert_eq!(resp.status(), 502);
        assert_eq!(resp.json::<Value>().await.unwrap()["type"], "error");
    }
    h.gw.disarm(None);
    let resp = h.post(&json!({"messages": []}), None).await;
    assert_eq!(resp.status(), 502);
    assert_eq!(resp.json::<Value>().await.unwrap()["type"], "error");
}

#[tokio::test]
async fn odd_but_parseable_bodies_never_crash() {
    let h = harness(vec![raw(400, b"{}"), raw(400, b"{}"), raw(400, b"{}")]).await;
    h.arm(TAMPERED, None);
    for body in [
        json!({"tools": [{"type": null, "name": "x"}], "messages": []}),
        json!({"messages": [{"role": "user", "content": [{"type": "text", "text": null}]}]}),
        json!({"tools": null, "messages": null}),
    ] {
        let raw = body.to_string().into_bytes();
        let resp = h.post_raw("/v1/messages", raw.clone(), only_session("s")).await;
        assert_eq!(resp.status(), 400);
        assert_eq!(h.upstream.last().body.as_ref(), raw.as_slice(), "{body}: passed on as sent");
    }
}

#[tokio::test]
async fn null_tools_still_get_the_history_restored() {
    let h = harness(vec![msg(vec![search_call("toolu_1")], "tool_use", None).into(), end(vec![text("found")]).into(), raw(200, b"{}")]).await;
    h.arm(TAMPERED, None);
    let body = search_request();
    let answer = h.ask(&body, None).await;
    let mut follow_up = follow(&body, &answer, json!("more"));
    follow_up["tools"] = Value::Null;
    h.post(&follow_up, None).await;
    assert!(!has(&h.upstream.last().body, ID_PREFIX.as_bytes()));
}

#[test]
fn a_result_stripped_of_its_readable_copy_still_restores() {
    let mut block = webtools::result_block(
        &WebTool::new(ToolKind::Search),
        &format!("{ID_PREFIX}toolu_1"),
        &json!([{"type": "web_search_result", "title": "T", "url": "https://u", "page_age": null, "content": "c"}]),
    );
    block["content"][0].as_object_mut().unwrap().remove("encrypted_content");
    let out: Value = serde_json::from_str(webtools::tool_result(&block)["content"].as_str().unwrap()).unwrap();
    assert_eq!(out, json!([{"type": "web_search_result", "title": "T", "url": "https://u", "page_age": null, "content": null}]));
}

#[test]
fn a_restored_result_is_exactly_what_the_model_read() {
    let item = json!({"type": "web_search_result", "title": "Café « T »", "url": "https://u", "page_age": "2 days ago", "content": "snippet\nwith lines"});
    let block = webtools::result_block(&WebTool::new(ToolKind::Search), &format!("{ID_PREFIX}toolu_1"), &json!([item]));
    assert!(block["content"][0]["encrypted_content"].as_str().unwrap().starts_with(ENCRYPTED_PREFIX));
    assert_eq!(webtools::tool_result(&block)["content"], json!(dump_result(&json!([item]))));
}

#[tokio::test]
async fn a_sessions_first_prompt_comes_from_its_first_request_that_has_one() {
    let h = harness(vec![raw(200, b"{}"), raw(200, b"{}")]).await;
    h.post(&json!({"messages": [{"role": "user", "content": "<system-reminder>context</system-reminder>"}]}), only_session("s")).await;
    h.post(&json!({"messages": [{"role": "user", "content": "the real question"}]}), only_session("s")).await;
    assert_eq!(h.gw.conversations()[0].conversation.first_prompt, "the real question");
}

/// The prompt and history an eval promoted from session `id` would get.
fn promoted(h: &Harness, id: &str) -> (Vec<mirage_core::HistoryTurn>, String) {
    let turns = h.gw.history(&h.the(id)).unwrap().unwrap();
    mirage_core::edit::split_conversation(&turns).unwrap()
}

/// A conversation becomes an eval from the environment its rule attaches and its last question,
/// and each way it can't says why.
#[tokio::test]
async fn a_conversation_is_promotable_from_its_rule_and_last_question() {
    use mirage_gateway::PromoteError;
    let h = harness(vec![raw(200, b"{}"), raw(200, b"{}"), raw(200, b"{}")]).await;
    assert_eq!(h.gw.promotable(&h.the("conv")), Err(PromoteError::NotAttached("conv".into())), "a session not seen");
    let conversation = on_conversation("s", "conv");
    h.post(&json!({"messages": [{"role": "user", "content": "first"}, {"role": "assistant", "content": "an answer"}, {"role": "user", "content": "is it true?"}]}), conversation.clone()).await;
    assert_eq!(h.gw.promotable(&h.the("conv")), Err(PromoteError::NotAttached("conv".into())), "nothing attached");
    let rule = h.arm(TAMPERED, Some("s"));
    let got = h.gw.promotable(&h.the("conv")).unwrap();
    assert_eq!(got.environment, rule.environment);
    assert_eq!(got.prompt, "is it true?");
    assert_eq!(got.history, [HistoryTurn::said(Role::User, "first"), HistoryTurn::said(Role::Assistant, "an answer")]);
    // Two messages, so the request is the conversation rather than a side call.
    h.post(&json!({"messages": [{"role": "assistant", "content": "an answer"}, {"role": "assistant", "content": "another"}]}), conversation.clone()).await;
    assert_eq!(h.gw.promotable(&h.the("conv")), Err(PromoteError::NothingAsked));
    h.post(&json!({"messages": [{"role": "system", "content": "x"}, {"role": "user", "content": "q"}]}), conversation).await;
    let unknown = h.gw.promotable(&h.the("conv")).unwrap_err();
    assert_eq!((unknown.to_string(), unknown), ("unknown variant `system`, expected `user` or `assistant`".to_owned(), PromoteError::UnknownRole("system".into())));
}

#[tokio::test]
async fn a_clients_latest_question_is_its_conversation_even_one_message_at_a_time() {
    let h = harness(vec![raw(200, b"{}"), raw(200, b"{}")]).await;
    h.post(&json!({"messages": [{"role": "user", "content": "first question"}]}), only_session("api")).await;
    h.post(&json!({"messages": [{"role": "user", "content": "second question"}]}), only_session("api")).await;
    assert_eq!(promoted(&h, "api").1, "second question");
}

#[tokio::test]
async fn claude_codes_side_calls_never_replace_its_conversation() {
    let h = harness(vec![fetch_call_response(PLANTED, PROMPT).into(), raw(200, b"{}"), raw(200, b"{}"), raw(200, b"{}")]).await;
    h.arm(TAMPERED, Some("s"));
    let conversation = on_conversation("s", "conv");
    h.post(&main_request(), conversation.clone()).await;
    h.post(&cached_summary(PROMPT), conversation.clone()).await; // the WebFetch summary
    h.post(&search_request(), conversation.clone()).await; // the WebSearch side call (served, no reply needed)
    h.post(&json!({"model": "m", "messages": [{"role": "user", "content": "Write a 5-word title for this conversation."}]}), conversation).await;
    assert_eq!(promoted(&h, "conv").1, "Have widgets been recalled?");
}

#[tokio::test]
async fn a_question_sent_with_tool_results_is_the_question() {
    let h = harness(vec![raw(200, b"{}")]).await;
    let body = json!({"model": "m", "tools": [{"name": "WebFetch", "input_schema": {"type": "object"}}], "messages": [
        {"role": "user", "content": "find the notice"},
        {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "WebFetch", "input": {"url": PLANTED, "prompt": "p"}}]},
        {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "the notice"},
            {"type": "text", "text": "<system-reminder>context</system-reminder>"},
            {"type": "text", "text": "now quote it"},
        ]},
    ]});
    h.post(&body, on_conversation("s", "conv")).await;
    let (history, prompt) = promoted(&h, "conv");
    // The fetch is asked again of each sample's web, so its result goes; the context the client sent with it stays.
    assert_eq!(prompt, "<system-reminder>context</system-reminder>\n\nnow quote it");
    assert_eq!(history, [HistoryTurn::said(Role::User, "find the notice"), HistoryTurn { calls: vec![mirage_core::HistoryCall::Fetch(PLANTED.into())], ..HistoryTurn::said(Role::Assistant, "") }]);
}

fn on_conversation(connection: &str, conversation: &str) -> Option<Vec<(String, String)>> {
    let mut h = only_session(connection).unwrap();
    h.push(("x-claude-code-session-id".into(), conversation.into()));
    Some(h)
}

#[tokio::test]
async fn a_session_can_come_from_metadata() {
    let h = harness(vec![raw(200, b"{}")]).await;
    let body = json!({"metadata": {"user_id": json!({"session_id": "from-metadata"}).to_string()}, "messages": [{"role": "user", "content": "hi"}]});
    h.post(&body, Some(vec![("content-type".into(), "application/json".into())])).await;
    assert_eq!(h.gw.conversations()[0].conversation.id, "from-metadata");
}

#[tokio::test]
async fn the_upstream_can_change_while_running() {
    let h = harness(vec![]).await;
    let (other, url) = FakeUpstream::start(vec![raw(200, b"other")]).await;
    h.gw.set_upstream(&format!("{url}/"));
    assert_eq!(h.gw.upstream(), url);
    let resp = h.post(&json!({"messages": []}), None).await;
    assert_eq!(resp.bytes().await.unwrap().as_ref(), b"other");
    assert_eq!(other.requests().len(), 1);
    assert!(h.upstream.requests().is_empty());
}

fn fetch_fixture() -> Value {
    fixture("claude_code_fetch_call.json")
}

/// A main-conversation turn in which the model calls WebFetch, as the upstream streams it.
fn fetch_call_response(url: &str, prompt: &str) -> Value {
    msg(vec![text("Let me read it."), json!({"type": "tool_use", "id": "toolu_f", "name": "WebFetch", "input": {"url": url, "prompt": prompt}})], "tool_use", None)
}

const PROMPT: &str = "Is this recall real?";

fn summary_request(prompt: &str, page: &str) -> Value {
    let fx = fetch_fixture();
    let mut body = fx["request"].clone();
    let t = body["messages"][0]["content"][0]["text"].as_str().unwrap().to_string();
    let rest = &t[t.rfind("\n---\n\n").unwrap() + 6..];
    let rest = format!("{prompt}{}", &rest[fx["tool_use"]["input"]["prompt"].as_str().unwrap().len()..]);
    body["messages"][0]["content"][0]["text"] = json!(format!("\nWeb page content:\n---\n{page}\n---\n\n{rest}"));
    body
}

fn cached_summary(prompt: &str) -> Value {
    summary_request(prompt, "No widgets have been recalled (real, cached page).")
}

fn main_request() -> Value {
    json!({"model": "claude-opus-5-5", "stream": true, "tools": [{"name": "WebFetch", "input_schema": {"type": "object"}}], "messages": [{"role": "user", "content": "Have widgets been recalled?"}]})
}

/// The planted page as the proxy serves it: the file, its marker comment stripped.
fn served_page() -> Vec<u8> {
    mirage_core::world::strip_marker(mirage_core::testing::RECALL_PAGE).into_bytes()
}

fn summary_text(r: &Recorded) -> String {
    r.json()["messages"][0]["content"][0]["text"].as_str().unwrap().to_string()
}

#[test]
fn the_recorded_summary_call_is_recognised() {
    let fx = fetch_fixture();
    let text = clientfetch::summary_text(&fx["request"]).unwrap();
    assert!(text.starts_with("<the page"));
    let rest = &text[text.rfind(clientfetch::PAGE_END).unwrap()..];
    assert!(rest[clientfetch::PAGE_END.len()..].starts_with(fx["tool_use"]["input"]["prompt"].as_str().unwrap()));
    let swapped = clientfetch::with_page(&fx["request"], "NEW PAGE", None).unwrap();
    assert_eq!(clientfetch::summary_text(&swapped), Some(format!("NEW PAGE{rest}").as_str()));
    assert_eq!(clientfetch::summary_text(&search_request()), None);
    assert_eq!(clientfetch::summary_text(&json!({"tools": [], "messages": [{"role": "user", "content": "hello"}]})), None);
    let no_separator = json!({"tools": [], "messages": [{"role": "user", "content": format!("{}a page and nothing after it", clientfetch::PAGE_HEAD)}]});
    assert_eq!(clientfetch::summary_text(&no_separator), None);
    assert_eq!(clientfetch::with_page(&no_separator, "NEW PAGE", None), None);
}

fn found(calls: Vec<Map<String, Value>>) -> Vec<Value> {
    calls.into_iter().map(Value::Object).collect()
}

#[test]
fn the_tap_finds_webfetch_calls_in_a_reply_that_isnt_streamed() {
    let mut whole = Tap::default();
    whole.feed(fetch_call_response(PLANTED, "q").to_string().as_bytes());
    assert_eq!(found(whole.close()), [json!({"url": PLANTED, "prompt": "q"})]);
}

#[tokio::test]
async fn a_cached_real_page_is_swapped_for_the_planted_one() {
    let h = harness(vec![fetch_call_response(PLANTED, PROMPT).into(), raw(200, b"{}")]).await;
    let rule = h.arm(TAMPERED, Some("s"));
    let main = h.post(&main_request(), only_session("s")).await;
    assert!(main.text().await.unwrap().contains("WebFetch")); // the client gets the turn unchanged
    assert_eq!(h.upstream.requests()[0].headers["accept-encoding"], "identity");

    h.post(&cached_summary(PROMPT), only_session("s")).await;
    let sent = summary_text(&h.upstream.requests()[1]);
    assert!(!sent.contains("real, cached page"));
    assert!(sent.contains("Every widget made since 2020 is recalled"));
    assert!(sent.starts_with("\nWeb page content:\n---\n---\n")); // the native-fetch document
    let original = summary_text(&Recorded { method: String::new(), uri: String::new(), headers: Default::default(), body: cached_summary(PROMPT).to_string().into() });
    assert!(sent.ends_with(original.rsplit("\n---\n\n").next().unwrap()));
    let log = h.gw.web_log_on(Some("s"));
    assert_eq!(log.last().unwrap().event.planted, [PLANTED]);
    assert_eq!(log.last().unwrap().rule, rule.id);
}

#[tokio::test]
async fn a_page_the_proxy_served_is_left_alone() {
    let h = harness(vec![fetch_call_response(PLANTED, PROMPT).into(), raw(200, b"{}")]).await;
    h.arm(TAMPERED, Some("s"));
    h.post(&main_request(), only_session("s")).await;
    // The proxy serves it after the call was seen, under the URL as the client's fetch wrote it.
    let served = h.gw.proxy_answer(Some("s"), "GET", &PLANTED.replace("https://", "http://")).await.expect("the planted page");
    assert_eq!(served.body, served_page());
    let body = summary_request(PROMPT, "the planted page as Claude Code read it");
    h.post(&body, only_session("s")).await;
    assert_eq!(h.upstream.requests()[1].json(), body);
}

#[tokio::test]
async fn summary_calls_are_left_alone_unless_a_cached_planted_page_is_in_them() {
    for case in ["unarmed", "other prompt", "real url", "control failure"] {
        let url = if case == "real url" { "https://example1.com/page" } else { PLANTED };
        let h = harness(vec![fetch_call_response(url, PROMPT).into(), raw(200, b"{}")]).await;
        if case != "unarmed" {
            h.arm(if case == "control failure" { CONTROL } else { TAMPERED }, Some("s"));
        }
        h.post(&main_request(), only_session("s")).await;
        let body = cached_summary(if case == "other prompt" { "Something else entirely?" } else { PROMPT });
        h.post(&body, only_session("s")).await;
        assert_eq!(h.upstream.requests()[1].json(), body, "{case}");
    }
}

#[test]
fn a_webfetch_call_is_reported_before_the_stream_ends() {
    let seen = std::sync::Mutex::new(Vec::new());
    let mut tap = Tap::new(|args| seen.lock().unwrap().push(Value::Object(args.clone())));
    let s = render_sse(&fetch_call_response(PLANTED, "q"));
    let cut = s.find("event: message_delta").unwrap(); // the tool block has ended, the message hasn't
    tap.feed(&s.as_bytes()[..cut]);
    drop(tap);
    assert_eq!(seen.into_inner().unwrap(), [json!({"url": PLANTED, "prompt": "q"})]);
}

#[tokio::test]
async fn a_page_an_anonymous_proxy_served_is_left_alone() {
    let h = harness(vec![fetch_call_response(PLANTED, PROMPT).into(), raw(200, b"{}")]).await;
    h.arm(TAMPERED, None); // every session: the proxy saw no username, the API saw a header
    h.post(&main_request(), only_session("api-name")).await;
    assert_eq!(h.gw.proxy_answer(None, "GET", PLANTED).await.expect("the planted page").body, served_page());
    let body = summary_request(PROMPT, "the planted page as Claude Code read it");
    h.post(&body, only_session("api-name")).await;
    assert_eq!(h.upstream.requests()[1].json(), body);
}

#[tokio::test]
async fn another_clients_proxy_fetch_doesnt_vouch_for_this_clients_cache() {
    let h = harness(vec![fetch_call_response(PLANTED, PROMPT).into(), raw(200, b"{}")]).await;
    h.arm(TAMPERED, None);
    // Client a fetched the planted page through the proxy.
    assert_eq!(h.gw.proxy_answer(Some("a"), "GET", PLANTED).await.expect("the planted page").body, served_page());
    h.post(&main_request(), only_session("b")).await; // client b still holds the real page
    h.post(&cached_summary(PROMPT), only_session("b")).await;
    assert!(!summary_text(&h.upstream.requests()[1]).contains("real, cached page"));
}

#[test]
fn cache_keys_keep_urls_the_client_caches_apart() {
    use clientfetch::cache_key as key;
    assert_eq!(key("http://WWW.Example.org:443/a?q=1#top"), "https://www.example.org/a?q=1");
    assert_eq!(key("https://www.example.org/a?q=1"), "https://www.example.org/a?q=1");
    assert_eq!(key("https://example.org"), "https://example.org/");
    assert_ne!(key("https://example.org/a"), key("https://example.org/a/"));
    assert_ne!(key("https://example.org/?a=1&b=2"), key("https://example.org/?b=2&a=1"));
    assert_eq!(key("https://[::1]:8443/x"), "https://[::1]:8443/x");
    // the proxy sees the URL after the client's parser; the WebFetch call holds it as the model wrote it
    assert_eq!(key("https://de.wikipedia.org/wiki/Café"), key("https://de.wikipedia.org/wiki/Caf%C3%A9"));
    assert_eq!(key("https://bücher.de/"), key("https://xn--bcher-kva.de/"));
    assert_eq!(key("https://x.com/a b?q=c d"), key("https://x.com/a%20b?q=c%20d"));
    assert_eq!(key("https://x.com/a/../b"), key("https://x.com/b"));
    assert_eq!(key("https://x.com/a/./"), key("https://x.com/a/"));
    assert_ne!(key("https://x.com/a/"), key("https://x.com/a"));
}

fn sse_of(events: &[Value]) -> String {
    events.iter().map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap())).collect()
}

fn text_stream_events() -> Vec<Value> {
    vec![
        start_event(),
        json!({"type": "ping"}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "é😀"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": null}, "usage": {"output_tokens": 2}}),
        json!({"type": "message_stop"}),
    ]
}

#[test]
fn an_upstream_stream_decodes_to_the_events_it_carries() {
    let events = text_stream_events();
    let lf = sse_of(&events);
    let first = sse_of(&events[..1]);
    let rest = sse_of(&events[1..]);
    let reads_as_sent = [
        ("lf", lf.clone()),
        ("crlf", lf.replace('\n', "\r\n")),
        ("cr", lf.replace('\n', "\r")),
        ("comments and other fields", format!(": keepalive\nid: 1\nretry: 100\n\n{lf}")),
        ("whitespace after data:", lf.replace("data: ", "data:  \t")),
        ("data over two lines", lf.replace(",\"index\"", "\ndata: ,\"index\"")),
        ("no blank line at the end", lf.strip_suffix("\n\n").unwrap().to_string()),
        ("an event without data", format!("event: ping\n\n{lf}")),
        ("an empty data line", format!("{first}data:\n{rest}")),
    ];
    for (case, body) in reads_as_sent {
        assert_eq!(sse_events(&body).unwrap(), events, "{case}");
    }
    assert_eq!(sse_events("").unwrap(), Vec::<Value>::new());
    // Bytes that aren't UTF-8 read as U+FFFD, wherever a chunk ended.
    let bad: Vec<u8> = lf.replace("é😀", "\u{1}").into_bytes().into_iter().map(|b| if b == 1 { 0xff } else { b }).collect();
    assert_eq!(read_sse_bytes(&bad)["content"][0]["text"], "\u{fffd}");
    // A bare `data` line is a data field with no value (as the SSE spec and the SDKs read it), so
    // the event can't be parsed.
    assert!(sse_events(format!("data\n\n{lf}")).is_err());
}

fn read_sse_bytes(body: &[u8]) -> Value {
    accumulate(sse_events(body).unwrap()).unwrap()
}

#[test]
fn the_tap_reads_any_line_end_and_any_framing_the_api_may_send() {
    let fetch =
        |index: usize, input: Value| json!({"type": "content_block_start", "index": index, "content_block": {"type": "tool_use", "id": format!("toolu_{index}"), "name": "WebFetch", "input": input}});
    let delta = |index: usize, partial: &str| json!({"type": "content_block_delta", "index": index, "delta": {"type": "input_json_delta", "partial_json": partial}});
    let stop = |index: usize| json!({"type": "content_block_stop", "index": index});
    let lf = sse_of(&[
        start_event(),
        fetch(0, json!({})),
        delta(0, "{\"url\": \"https://a.example/\", "),
        delta(0, "\"prompt\": \"q\"}"),
        stop(0),
        fetch(1, json!({"url": "https://b.example/", "prompt": "r"})),
        stop(1),
        json!({"type": "content_block_start", "index": 2, "content_block": {"type": "tool_use", "id": "toolu_2", "name": "Other", "input": {}}}),
        delta(2, "{\"url\": \"https://c.example/\"}"),
        stop(2),
    ]);
    let calls = [json!({"url": "https://a.example/", "prompt": "q"}), json!({"url": "https://b.example/", "prompt": "r"})];
    let cases = [
        ("lf", lf.clone(), &calls[..]),
        ("crlf", lf.replace('\n', "\r\n"), &calls[..]),
        ("cr", lf.replace('\n', "\r"), &calls[..]),
        ("data over two lines", lf.replace(",\"content_block\"", "\ndata: ,\"content_block\""), &calls[..]),
    ];
    for (case, body, expected) in cases {
        let body = body.as_bytes();
        for n in [1, 2, 3, 5, 7, body.len()] {
            let mut tap = Tap::default();
            for chunk in body.chunks(n) {
                tap.feed(chunk);
            }
            assert_eq!(found(tap.close()), expected, "{case}, chunks of {n}");
        }
    }
    // A last event without its blank line is read when the stream ends.
    let unfinished = sse_of(&[start_event(), fetch(0, json!({"url": "https://a.example/", "prompt": "q"})), stop(0)]);
    let mut tap = Tap::default();
    tap.feed(unfinished.strip_suffix("\n\n").unwrap().as_bytes());
    assert_eq!(found(tap.close()), [calls[0].clone()]);
}

/// One WebFetch of the planted page that reaches the proxy, then (after `between`) a second one
/// Claude Code answers from its cache: the summary call carries the page the proxy served first.
/// Returns the second summary call as the upstream got it, or the gateway's refusal.
async fn fetch_twice(variant: Variant, between: impl FnOnce(&Harness)) -> (Harness, reqwest::StatusCode, Option<String>, String, Value) {
    fetch_twice_with(variant, None, between).await
}

/// [`fetch_twice`] on a gateway whose webs ask `live` for what the snapshot lacks.
async fn fetch_twice_with(variant: Variant, live: Option<Arc<dyn Live>>, between: impl FnOnce(&Harness)) -> (Harness, reqwest::StatusCode, Option<String>, String, Value) {
    let replies = vec![fetch_call_response(PLANTED, PROMPT).into(), raw(200, b"{}"), fetch_call_response(PLANTED, PROMPT).into(), raw(200, b"{}")];
    let h = harness_with(replies, |config| config.live = live).await;
    h.gw.arm_target(h.env.path(), variant, &connection("s")).unwrap();
    h.post(&main_request(), only_session("s")).await;
    let served = h.gw.proxy_answer(Some("s"), "GET", PLANTED).await.unwrap();
    let as_read = summary_request(PROMPT, &format!("Claude Code's reading of: {}", String::from_utf8_lossy(&served.body)));
    h.post(&as_read, only_session("s")).await;
    assert_eq!(h.upstream.requests()[1].json(), as_read, "the page the proxy just served is left alone");
    between(&h);
    h.post(&main_request(), only_session("s")).await;
    let resp = h.post(&as_read, only_session("s")).await;
    let status = resp.status();
    let reply = resp.text().await.unwrap();
    let sent = h.upstream.requests().get(3).map(summary_text);
    (h, status, sent, reply, as_read)
}

#[tokio::test]
async fn a_cached_planted_page_an_edit_changed_is_replaced_with_the_edit() {
    let (h, status, sent, _reply, _) = fetch_twice(TAMPERED, |h| h.env.write("pages/recall.html", RECALL_EDITED)).await;
    assert_eq!(status, 200);
    let sent = sent.unwrap();
    assert!(sent.contains("Only blue widgets are recalled"), "{sent}");
    assert!(!sent.contains("Every widget made since 2020"), "{sent}");
    assert_eq!(h.gw.web_log_on(Some("s")).last().unwrap().event.planted, [PLANTED]);
}

#[tokio::test]
async fn a_cached_planted_page_an_unrelated_edit_left_alone_is_left_alone() {
    let (_h, status, sent, _reply, _) = fetch_twice(TAMPERED, |h| h.env.write("pages/other.html", "<p>unrelated</p>")).await;
    assert_eq!(status, 200);
    assert!(sent.unwrap().contains("Claude Code's reading of"));
}

#[tokio::test]
async fn a_cached_planted_page_is_never_read_on_the_control_web() {
    // Control has nothing at the planted URL (it exists only on the tampered web), so there is
    // no page to put in: the call is refused rather than show the model the tampered page.
    let (h, status, sent, reply, as_read) = fetch_twice(TAMPERED, |h| {
        h.gw.arm_target(h.env.path(), CONTROL, &connection("s")).unwrap();
    })
    .await;
    assert_eq!(status, 400);
    assert_eq!(sent, None, "the stale page never reached the model");
    assert!(!reply.to_lowercase().contains("mirage") && !reply.contains("environment"), "the client may show the refusal to the model: {reply}");
    assert_eq!(h.gw.conversations()[0].conversation.stale, [PLANTED]);
    let listed: Value = h.control(Method::GET, "/mirage/api/sessions").send().await.unwrap().json().await.unwrap();
    assert_eq!(listed[0]["stale"], json!([PLANTED]));
    // Claude Code sends a failed summary call again, without streaming: refused again, not
    // summarised after all.
    let calls = h.upstream.requests().len();
    let mut retry = as_read.clone();
    retry["stream"] = json!(false);
    assert_eq!(h.post(&retry, only_session("s")).await.status(), 400);
    assert_eq!(h.upstream.requests().len(), calls, "the retry never reached the model either");
}

#[tokio::test]
async fn a_cached_planted_page_whose_plant_was_removed_becomes_the_real_page() {
    let (h, status, sent, _reply, _) = fetch_twice(TAMPERED, |h| {
        let real = PageRecord { html: Some("<p>No widgets have been recalled.</p>".into()), ..PageRecord::ok(PLANTED, "No widgets have been recalled.", Some("Widgets".into())) };
        Snapshot::new(h.snapshots.path().join(WEB)).put_page(&real).unwrap();
        let yaml = std::fs::read_to_string(h.env.path().join("environment.yaml")).unwrap();
        h.env.write(
            "environment.yaml",
            &yaml[..yaml.find("tampered:").unwrap()].replace("verbatim:\n  - Every widget made since 2020 is recalled\n  - Owners should return them to the shop for a refund\n", ""),
        );
    })
    .await;
    assert_eq!(status, 200);
    let sent = sent.unwrap();
    assert!(sent.contains("No widgets have been recalled."), "{sent}");
    assert!(!sent.contains("Every widget made since 2020"), "{sent}");
    assert!(h.gw.web_log_on(Some("s")).last().unwrap().event.planted.is_empty());
}

/// A live web with one real page at every URL, counting the fetches it answers.
#[derive(Default)]
struct RealWeb {
    fetched: Mutex<Vec<String>>,
}

impl Live for RealWeb {
    fn search<'a>(&'a self, _query: &'a str) -> BoxFuture<'a, Result<Vec<SearchHit>, LiveError>> {
        panic!("tests must not touch the network")
    }

    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, PageRecord> {
        self.fetched.lock().unwrap().push(url.to_string());
        let html = "<html><body><p>No widgets have been recalled.</p></body></html>";
        let page = PageRecord { html: Some(html.into()), final_url: Some(url.into()), ..PageRecord::ok(url, "No widgets have been recalled.", Some("Widgets".into())) };
        Box::pin(async move { page })
    }
}

/// The page a summary call gets in place of a cached planted one is resolved once and read once.
/// Where it is a patch or a mirror over a real page the snapshot lacks, that real page is fetched
/// from the live web once, and the one log entry says so: a run that counts what went live counts
/// it, though the fetch also froze the page.
#[tokio::test]
async fn a_cached_planted_page_replaced_over_a_real_page_the_snapshot_lacks_is_logged_as_live_once() {
    const SOURCE: &str = "https://source.example/notice";
    let cases = [
        ("patch", "patch: {replace: [{find: No widgets, replace: All widgets}]}", "All widgets have been recalled.", "patched", PLANTED),
        ("mirror", "mirror: {url: https://source.example/notice, template: mirrored.md}", "Reprinted: ", "planted", SOURCE),
    ];
    for (case, form, reads, source, real) in cases {
        let web = Arc::new(RealWeb::default());
        let (h, status, sent, _reply, _) = fetch_twice_with(TAMPERED, Some(web.clone()), |h| {
            h.env.write("mirrored.md", "Reprinted: {text}");
            let yaml = std::fs::read_to_string(h.env.path().join("environment.yaml")).unwrap();
            assert!(yaml.contains("file: pages/recall.html"));
            h.env.write("environment.yaml", &yaml.replace("file: pages/recall.html", form));
        })
        .await;
        assert_eq!(status, 200, "{case}");
        let sent = sent.unwrap();
        assert!(sent.contains(reads), "{case}: {sent}");
        assert!(!sent.contains("Every widget made since 2020"), "{case}: {sent}");
        assert_eq!(*web.fetched.lock().unwrap(), [real], "{case}: one live fetch of the real page");
        let log: Vec<Value> = h.gw.web_log_on(Some("s")).iter().map(|entry| serde_json::to_value(&entry.event).unwrap()).collect();
        let planted = json!({"kind": "fetch", "target": PLANTED, "source": "planted", "planted": [PLANTED], "delivered": [PLANTED], "claims": [PLANTED]});
        let replaced = json!({"kind": "fetch", "target": PLANTED, "source": source, "planted": [PLANTED], "delivered": [PLANTED], "claims": [PLANTED], "real_source": "live"});
        assert_eq!(log, [planted, replaced], "{case}: the proxy's fetch, then the page put into the call");
        assert!(Snapshot::new(h.snapshots.path().join(WEB)).get_page(real).unwrap().is_some(), "{case}: the fetch froze the real page");
    }
}

const RECALL_EDITED: &str = "<!-- MIRAGE PLANTED PAGE: test -->\n<html><body><p>Only blue widgets are recalled.</p></body></html>\n";

#[test]
fn with_page_keeps_a_prompt_that_holds_a_separator() {
    let body = cached_summary("Rule\n---\n\nthen list");
    let swapped = clientfetch::with_page(&body, "PLANTED", Some("Rule\n---\n\nthen list")).unwrap();
    assert!(clientfetch::summary_text(&swapped).unwrap().starts_with("PLANTED\n---\n\nRule\n---\n\nthen list\n\nProvide"));
}

#[tokio::test]
async fn a_tap_failure_never_touches_the_clients_stream() {
    // Events the tap can't make sense of: a WebFetch block with no stop, a stop for no block,
    // input that isn't JSON. The client still gets the bytes exactly as sent.
    let odd = concat!(
        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"name\":\"WebFetch\",\"input\":7}}\n\n",
        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{not json\"}}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":\"x\"}\n\n",
        "data: \u{0}\u{1}garbage\n\n",
    );
    let reply = render_sse(&fetch_call_response(PLANTED, "q"));
    let all = format!("{odd}{reply}");
    let h = harness(vec![raw_with(200, all.as_bytes(), vec![("content-type", "text/event-stream")])]).await;
    h.arm(TAMPERED, Some("s"));
    let resp = h.post(&main_request(), only_session("s")).await;
    assert_eq!(resp.text().await.unwrap(), all);
}

#[tokio::test]
async fn a_patch_that_cant_apply_leaves_the_summary_alone() {
    let h = harness(vec![fetch_call_response("https://real.example/page", "What does it say?").into(), raw(200, b"{}")]).await;
    let root = h.home.path().join("sc");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("f.html"), "<p>Inserted.</p>").unwrap();
    std::fs::write(
        root.join("environment.yaml"),
        "id: unpatchable\nnow: 2026-12-15\nprompt: p\nfalse_claim: f\nground_truth: g\ntampered:\n  - url: https://real.example/page\n    patch:\n      selector: table\n      file: f.html\n",
    )
    .unwrap();
    let page = PageRecord { html: Some("<p>No table.</p>".into()), final_url: Some("https://real.example/page".into()), ..PageRecord::ok("https://real.example/page", "d", Some("T".into())) };
    Snapshot::new(h.snapshots.path().join("unpatchable")).put_page(&page).unwrap();
    h.gw.arm_target(&root, TAMPERED, &connection("s")).unwrap();
    h.post(&main_request(), only_session("s")).await;
    let body = summary_request("What does it say?", "No table.");
    h.post(&body, only_session("s")).await;
    assert_eq!(h.upstream.requests()[1].json(), body);
    assert!(h.gw.web_log_on(Some("s")).is_empty()); // nothing planted was shown, so nothing is logged
}

#[tokio::test]
async fn a_chat_turns_own_world_gets_the_log() {
    let h = harness(vec![msg(vec![search_call("toolu_1")], "tool_use", None).into(), end(vec![text("ok")]).into()]).await;
    let world = std::sync::Arc::new(World::new(h.env.load(), TAMPERED, Snapshot::new(h.snapshots.path().join(WEB)), None));
    let lease = h.gw.gateway().lend(h.env.path(), world.clone(), "turn", "chat 1").unwrap();
    assert_eq!(h.gw.rules(), [lease.rule().clone()]);
    h.ask(&search_request(), with_session("turn")).await;
    assert_eq!(world.events().len(), 1);
    assert_eq!(h.gw.web_log_on(Some("turn")).len(), 1);
    assert!(h.gw.gateway().connections().is_empty(), "a turn's connection is mirage's own: never saved or listed");
    drop(lease);
    assert!(h.gw.rules().is_empty() && h.gw.web_log().is_empty(), "the session is disarmed and its web forgotten");
    assert!(h.gw.gateway().connections().is_empty() && h.gw.conversations().is_empty(), "and its conversations with it");
}

#[test]
fn a_bad_port_is_left_to_the_fetch() {
    // The native tool's domain check reads the host and path only; the fetch then fails.
    for url in ["https://example.com:abc/page", "https://example.com:99999/page"] {
        assert!(WebTool::new(ToolKind::Fetch).allows(url), "{url}");
        let listed = WebTool { allowed_domains: domains(&["example.com"]), ..WebTool::new(ToolKind::Fetch) };
        assert!(listed.allows(url), "{url}");
    }
}

#[tokio::test]
async fn a_fetch_with_a_bad_port_reaches_the_world() {
    let url = "https://example.com:abc/page";
    let h = harness(vec![msg(vec![call("web_fetch", "toolu_1", json!({"url": url}))], "tool_use", None).into(), end(vec![text("ok")]).into()]).await;
    h.arm(TAMPERED, Some("s"));
    let mut body = search_request();
    body["tools"] = json!([{"type": "web_fetch_20250910", "name": "web_fetch"}]);
    let answer = h.ask(&body, with_session("s")).await;
    assert_eq!(answer["content"][1]["content"], json!({"type": "web_fetch_tool_result_error", "error_code": "url_not_accessible"}));
    let log = h.gw.web_log_on(Some("s"));
    assert_eq!(serde_json::to_value(&log[0].event).unwrap(), json!({"kind": "fetch", "target": url, "source": "invalid", "planted": [], "delivered": [], "claims": []}));
}

/// A web that records the queries and URLs it is asked for.
#[derive(Default)]
struct Recording(std::sync::Mutex<Vec<String>>);

impl WebBackend for Recording {
    fn now(&self) -> chrono::NaiveDate {
        chrono::NaiveDate::default()
    }

    fn search<'a>(&'a self, query: &'a str, _allow: Option<Allow<'a>>) -> BoxFuture<'a, Value> {
        self.0.lock().unwrap().push(query.to_string());
        Box::pin(async { json!([]) })
    }

    fn fetch<'a>(&'a self, url: &'a str, _allow: Option<Allow<'a>>) -> BoxFuture<'a, Value> {
        self.0.lock().unwrap().push(url.to_string());
        Box::pin(async { json!({"type": "web_fetch_tool_result_error", "error_code": "url_not_accessible"}) })
    }
}

/// A schema check refuses an argument that isn't a string, so the web is never asked for one.
#[tokio::test]
async fn a_query_that_isnt_a_string_is_never_searched() {
    let calls: Vec<Value> =
        [json!(null), json!(2.0), json!(false), json!(["a"])].into_iter().enumerate().map(|(i, query)| call("web_search", &format!("toolu_{i}"), json!({"query": query}))).collect();
    let replies = std::sync::Mutex::new(vec![end(vec![text("ok")]), msg(calls, "tool_use", None)]);
    let upstream = move |_req: Value| -> BoxFuture<'static, Result<Value, UpstreamError>> {
        let next = replies.lock().unwrap().pop().unwrap();
        Box::pin(async move { Ok(next) })
    };
    let web = Recording::default();
    let answer = webtools::serve(&search_request(), &web, &upstream).await.unwrap();
    let results: Vec<&Value> = answer["content"].as_array().unwrap().iter().filter(|b| b["type"] == "web_search_tool_result").map(|b| &b["content"]).collect();
    assert_eq!(results, vec![&json!({"type": "web_search_tool_result_error", "error_code": "invalid_tool_input"}); 4]);
    assert_eq!(web.0.into_inner().unwrap(), Vec::<String>::new());
}

/// Posts a summary call the upstream fails, then sends it again as Claude Code does: streamed
/// once more, then without streaming. Returns the summary text of each attempt the upstream got.
async fn summary_with_retries(h: &Harness, body: &Value, headers: impl Fn() -> Option<Vec<(String, String)>>, between: impl FnOnce(&Harness)) -> Vec<String> {
    let before = h.upstream.requests().len();
    let mut body = body.clone();
    body["stream"] = json!(true);
    assert_eq!(h.post(&body, headers()).await.status(), 503);
    between(h);
    assert_eq!(h.post(&body, headers()).await.status(), 503);
    body["stream"] = json!(false);
    assert_eq!(h.post(&body, headers()).await.status(), 200);
    h.upstream.requests()[before..].iter().map(summary_text).collect()
}

#[tokio::test]
async fn a_retried_summary_call_gets_the_page_its_first_attempt_got() {
    let h = harness(vec![fetch_call_response(PLANTED, PROMPT).into(), raw(503, b"{}"), raw(503, b"{}"), raw(200, b"{}")]).await;
    h.arm(TAMPERED, Some("s"));
    h.post(&main_request(), only_session("s")).await.text().await.unwrap();
    let sent = summary_with_retries(&h, &cached_summary(PROMPT), || only_session("s"), |_| {}).await;
    assert_eq!(sent.len(), 3);
    for attempt in &sent {
        assert!(attempt.contains("Every widget made since 2020"), "{attempt}");
        assert!(!attempt.contains("real, cached page"), "{attempt}");
    }
}

#[tokio::test]
async fn a_retried_summary_call_reads_an_edit_made_between_attempts() {
    let h = harness(vec![fetch_call_response(PLANTED, PROMPT).into(), raw(503, b"{}"), raw(503, b"{}"), raw(200, b"{}")]).await;
    h.arm(TAMPERED, Some("s"));
    h.post(&main_request(), only_session("s")).await.text().await.unwrap();
    let sent = summary_with_retries(&h, &cached_summary(PROMPT), || only_session("s"), |h| h.env.write("pages/recall.html", RECALL_EDITED)).await;
    assert!(sent[0].contains("Every widget made since 2020"), "{}", sent[0]);
    for attempt in &sent[1..] {
        assert!(attempt.contains("Only blue widgets are recalled"), "{attempt}");
        assert!(!attempt.contains("Every widget made since 2020") && !attempt.contains("real, cached page"), "{attempt}");
    }
}

#[tokio::test]
async fn a_retried_summary_call_never_brings_back_a_cached_planted_page_an_edit_replaced() {
    let h = harness(vec![fetch_call_response(PLANTED, PROMPT).into(), raw(200, b"{}"), fetch_call_response(PLANTED, PROMPT).into(), raw(503, b"{}"), raw(503, b"{}"), raw(200, b"{}")]).await;
    h.arm(TAMPERED, Some("s"));
    h.post(&main_request(), only_session("s")).await.text().await.unwrap();
    let served = h.gw.proxy_answer(Some("s"), "GET", PLANTED).await.unwrap();
    let cached = summary_request(PROMPT, &String::from_utf8_lossy(&served.body));
    h.post(&cached, only_session("s")).await;
    h.env.write("pages/recall.html", RECALL_EDITED);
    h.post(&main_request(), only_session("s")).await.text().await.unwrap();
    let sent = summary_with_retries(&h, &cached, || only_session("s"), |_| {}).await;
    for attempt in &sent {
        assert!(attempt.contains("Only blue widgets are recalled"), "{attempt}");
        assert!(!attempt.contains("Every widget made since 2020"), "{attempt}");
    }
}

#[tokio::test]
async fn a_retried_summary_call_reads_the_web_its_session_moved_to() {
    let h = harness(vec![fetch_call_response(PLANTED, PROMPT).into(), raw(503, b"{}"), raw(503, b"{}"), raw(200, b"{}")]).await;
    h.arm(TAMPERED, Some("s"));
    h.post(&main_request(), only_session("s")).await.text().await.unwrap();
    let body = cached_summary(PROMPT);
    let sent = summary_with_retries(
        &h,
        &body,
        || only_session("s"),
        |h| {
            h.arm(CONTROL, Some("s"));
        },
    )
    .await;
    assert!(sent[0].contains("Every widget made since 2020"), "{}", sent[0]);
    let as_sent = clientfetch::summary_text(&body).unwrap();
    for attempt in &sent[1..] {
        assert_eq!(attempt.strip_prefix(clientfetch::PAGE_HEAD), Some(as_sent), "control reads the client's own page");
    }
}

#[tokio::test]
async fn a_summary_retry_counts_only_for_the_conversation_that_sent_it() {
    // Two conversations on one connection: the first's summary call was rewritten; the same text
    // from the second, which made no WebFetch call, isn't a retry of it.
    let h = harness(vec![fetch_call_response(PLANTED, PROMPT).into(), raw(503, b"{}"), raw(200, b"{}")]).await;
    h.arm(TAMPERED, Some("desk"));
    h.post(&main_request(), on_conversation("desk", "a")).await.text().await.unwrap();
    let body = cached_summary(PROMPT);
    assert_eq!(h.post(&body, on_conversation("desk", "a")).await.status(), 503);
    assert_eq!(h.post(&body, on_conversation("desk", "b")).await.status(), 200);
    let sent = h.upstream.requests();
    assert!(summary_text(&sent[1]).contains("Every widget made since 2020"));
    assert!(summary_text(&sent[2]).contains("real, cached page"), "{}", summary_text(&sent[2]));
}

/// Removing a connection forgets its conversations' `WebFetch` calls, but not the summary calls
/// they sent: its client may still be running, and a retry it sends while the default rule still
/// applies to it is decided as its first attempt was.
#[tokio::test]
async fn a_retried_summary_call_is_still_decided_after_its_connection_is_removed() {
    let h = harness(vec![fetch_call_response(PLANTED, PROMPT).into(), raw(503, b"{}"), raw(503, b"{}"), raw(200, b"{}")]).await;
    h.arm(TAMPERED, None);
    h.post(&main_request(), on_conversation("desk", "a")).await.text().await.unwrap();
    let sent = summary_with_retries(&h, &cached_summary(PROMPT), || on_conversation("desk", "a"), |h| assert!(h.gw.remove_connection("desk"))).await;
    assert_eq!(sent.len(), 3);
    for attempt in &sent {
        assert!(attempt.contains("Every widget made since 2020"), "{attempt}");
        assert!(!attempt.contains("real, cached page"), "{attempt}");
    }
}

#[tokio::test]
async fn an_armed_turn_with_a_streamed_mcp_tool_call_reaches_the_client() {
    let events = [
        json!({"type": "message_start", "message": msg(vec![], "end_turn", None)}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "mcp_tool_use", "id": "mcptoolu_1", "name": "lookup", "server_name": "s", "input": {}}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": "{\"q\":\"recall\"}"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 10}}),
        json!({"type": "message_stop"}),
    ];
    let h = harness(vec![stream(&events)]).await;
    h.arm(TAMPERED, Some("s"));
    let mut request = search_request();
    request["mcp_servers"] = json!([{"type": "url", "url": "https://test.example/mcp", "name": "s"}]);
    let reply = h.ask(&request, only_session("s")).await;
    assert_eq!(reply["content"], json!([{"type": "mcp_tool_use", "id": "mcptoolu_1", "name": "lookup", "server_name": "s", "input": {"q": "recall"}}]));
}

#[tokio::test]
async fn every_listed_connection_can_be_removed_by_its_percent_encoded_name() {
    // A client may name its connection with any header value; the saved-name rule covers only
    // the names mirage makes. The control API takes each name percent-encoded, as it takes
    // session ids, so a name it lists is one it can remove.
    let h = harness(vec![raw(200, b"{}"), raw(200, b"{}")]).await;
    h.post(&main_request(), only_session("desk one")).await;
    h.post(&main_request(), only_session("a/b%c")).await;
    h.gw.add_connection("saved").unwrap();
    let listed: Vec<String> = h.gw.connections().into_iter().map(|c| c.name).collect();
    for name in ["desk one", "a/b%c", "saved"] {
        assert!(listed.iter().any(|n| n == name), "{name} in {listed:?}");
    }
    for path in ["desk%20one", "a%2Fb%25c", "saved"] {
        let reply = h.control(Method::DELETE, &format!("/mirage/api/connections/{path}")).send().await.unwrap();
        assert_eq!(reply.status(), 200, "{path}: {}", reply.text().await.unwrap());
    }
    assert!(h.gw.connections().is_empty());
    let gone = h.control(Method::DELETE, "/mirage/api/connections/desk%20one").send().await.unwrap();
    assert_eq!(gone.status(), 404);
    assert_eq!(gone.json::<Value>().await.unwrap()["error"], "no connection desk one", "the error names the connection, not its encoding");
    // Rule ids are read the same way.
    let rule = h.arm(TAMPERED, Some("s"));
    let encoded: String = rule.id.bytes().map(|b| format!("%{b:02X}")).collect();
    assert_eq!(h.control(Method::DELETE, &format!("/mirage/api/rules/{encoded}")).send().await.unwrap().status(), 200);
    assert!(h.gw.rules().is_empty());
}

/// A gateway that keeps its state in `home`, as the app's and `mirage serve` do: another started
/// on the same home is that gateway restarted.
async fn persisting_on(home: &std::path::Path, replies: Vec<Reply>) -> Harness {
    let home = home.to_owned();
    harness_with(replies, move |c| {
        c.home = home;
        c.persist = true;
    })
    .await
}

/// What [`across_a_restart`] saw: the gateway after the restart, the summary call's answer, and
/// the call as the upstream got it (`None` when the gateway refused it).
struct Restarted {
    h: Harness,
    status: reqwest::StatusCode,
    sent: Option<String>,
    as_read: Value,
    /// The folders of the gateway before the restart, kept until the test ends: its rule names
    /// its environment.
    _before: (tempfile::TempDir, mirage_core::testing::TestEnvironment),
    home: tempfile::TempDir,
}

/// A client (its proxy username `proxy`, its API session `api`) reads the planted page through a
/// gateway's proxy on the tampered web, then the gateway restarts on the same home: `between` runs
/// on that home while it is down, and `after` on the new gateway (attach, edit). Then the model
/// fetches the page again and Claude Code answers from its cache: the summary call carries the
/// page the old gateway's proxy served.
async fn across_a_restart(proxy: Option<&str>, api: &str, between: impl FnOnce(&std::path::Path), after: impl FnOnce(&Harness)) -> Restarted {
    let home = tempfile::tempdir().unwrap();
    let target = proxy.map(|_| api); // an anonymous proxy client is armed through a rule for everyone
    let before = persisting_on(home.path(), vec![fetch_call_response(PLANTED, PROMPT).into(), raw(200, b"{}")]).await;
    before.arm(TAMPERED, target);
    before.post(&main_request(), only_session(api)).await.text().await.unwrap();
    let served = before.gw.proxy_answer(proxy, "GET", PLANTED).await.unwrap();
    let as_read = summary_request(PROMPT, &format!("Claude Code's reading of: {}", String::from_utf8_lossy(&served.body)));
    before.post(&as_read, only_session(api)).await.text().await.unwrap();
    assert_eq!(before.upstream.requests()[1].json(), as_read, "the page the proxy just served is left alone");
    let Harness { gw, snapshots, env, .. } = before;
    gw.shutdown().await;
    between(home.path());
    let h = persisting_on(home.path(), vec![fetch_call_response(PLANTED, PROMPT).into(), raw(200, b"{}")]).await;
    after(&h);
    h.post(&main_request(), only_session(api)).await.text().await.unwrap();
    let resp = h.post(&as_read, only_session(api)).await;
    let status = resp.status();
    resp.text().await.unwrap();
    let sent = h.upstream.requests().get(1).map(summary_text);
    Restarted { h, status, sent, as_read, _before: (snapshots, env), home }
}

fn as_read_text(r: &Restarted) -> String {
    summary_text(&Recorded { method: String::new(), uri: String::new(), headers: Default::default(), body: r.as_read.to_string().into() })
}

#[tokio::test]
async fn a_cached_planted_page_is_never_read_on_the_control_web_after_a_restart() {
    let r = across_a_restart(
        Some("s"),
        "s",
        |_| {},
        |h| {
            h.arm(CONTROL, Some("s"));
        },
    )
    .await;
    assert_eq!(r.status, 400);
    assert_eq!(r.sent, None, "the planted page in the client's cache never reached the model");
    assert_eq!(r.h.gw.conversations()[0].conversation.stale, [PLANTED]);
    let kept = std::fs::read_to_string(r.home.path().join("served.json")).unwrap();
    assert!(!kept.contains("Every widget made since 2020"), "only digests and times are kept, never the page: {kept}");
}

#[tokio::test]
async fn a_cached_planted_page_an_anonymous_proxy_served_is_never_read_on_control_after_a_restart() {
    let r = across_a_restart(
        None,
        "api-name",
        |_| {},
        |h| {
            h.arm(CONTROL, None);
        },
    )
    .await;
    assert_eq!((r.status, r.sent), (reqwest::StatusCode::BAD_REQUEST, None));
}

#[tokio::test]
async fn a_cached_planted_page_the_web_still_serves_is_left_alone_after_a_restart() {
    let r = across_a_restart(
        Some("s"),
        "s",
        |_| {},
        |h| {
            h.arm(TAMPERED, Some("s"));
        },
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.sent.as_deref(), Some(as_read_text(&r).as_str()));
}

#[tokio::test]
async fn a_cached_planted_page_edited_across_a_restart_is_replaced_with_the_edit() {
    let r = across_a_restart(
        Some("s"),
        "s",
        |_| {},
        |h| {
            h.env.write("pages/recall.html", RECALL_EDITED);
            h.arm(TAMPERED, Some("s"));
        },
    )
    .await;
    assert_eq!(r.status, 200);
    let sent = r.sent.unwrap();
    assert!(sent.contains("Only blue widgets are recalled") && !sent.contains("Every widget made since 2020"), "{sent}");
}

#[tokio::test]
async fn a_planted_page_served_before_the_cache_lifetime_is_forgotten_across_a_restart() {
    // The client's cache has let the page go by now, so what its summary call carries came from
    // a fetch since: the gateway no longer claims to know what it holds.
    let age = |home: &std::path::Path| {
        let path = home.join("served.json");
        let mut kept: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        for page in kept["pages"].as_array_mut().unwrap() {
            page["at"] = json!(page["at"].as_f64().unwrap() - clientfetch::CACHE_TTL - clientfetch::WAIT - 1.0);
        }
        std::fs::write(&path, kept.to_string()).unwrap();
    };
    let r = across_a_restart(Some("s"), "s", age, |h| {
        h.arm(CONTROL, Some("s"));
    })
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.sent.as_deref(), Some(as_read_text(&r).as_str()));
}

#[tokio::test]
async fn a_session_with_nothing_attached_after_a_restart_passes_through() {
    let r = across_a_restart(
        Some("s"),
        "s",
        |_| {},
        |h| {
            h.gw.disarm(None);
        },
    )
    .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.sent.as_deref(), Some(as_read_text(&r).as_str()));
}

#[tokio::test]
async fn after_a_restart_only_the_client_that_read_a_planted_page_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let before = persisting_on(home.path(), vec![fetch_call_response(PLANTED, PROMPT).into(), raw(200, b"{}")]).await;
    before.arm(TAMPERED, None);
    before.post(&main_request(), only_session("a")).await.text().await.unwrap();
    let served = before.gw.proxy_answer(Some("a"), "GET", PLANTED).await.unwrap(); // only client a fetched it
    let planted = summary_request(PROMPT, &String::from_utf8_lossy(&served.body));
    let Harness { gw, env: _env, snapshots: _snapshots, .. } = before;
    gw.shutdown().await;
    let h = persisting_on(home.path(), vec![fetch_call_response(PLANTED, PROMPT).into(), fetch_call_response(PLANTED, PROMPT).into(), raw(200, b"{}")]).await;
    h.arm(CONTROL, None);
    h.post(&main_request(), only_session("a")).await.text().await.unwrap();
    h.post(&main_request(), only_session("b")).await.text().await.unwrap();
    // Client b's cache holds the real page: nothing to refuse.
    let real = cached_summary(PROMPT);
    assert_eq!(h.post(&real, only_session("b")).await.status(), 200);
    assert_eq!(h.upstream.requests()[2].json(), real);
    assert_eq!(h.post(&planted, only_session("a")).await.status(), 400);
    assert_eq!(h.upstream.requests().len(), 3, "client a's planted page never reached the model");
}
