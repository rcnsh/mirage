//! Connections and conversations through the running gateway: one client launch (a connection)
//! holds many conversations, each on the web its rule attaches, each with its own web and log.
//!
//! Which rule applies to whom, what a rule targets, a connection's lifetime and what a restart
//! brings back are tested where they are decided, with no server: `src/gateway/routing.rs`, and
//! `src/gateway/persist.rs` for `gateway.json`. So is which `WebFetch` call a proxy fetch pairs
//! with, and how long a call waits: `src/gateway/ledger.rs`. The tests here prove the wiring: the
//! servers ask routing and the ledger, and the control API and the proxy answer from them.

mod common;

use common::*;
use mirage_core::Variant::{Control, Tampered};
use mirage_gateway::{GatewayConfig, Who};
use reqwest::Method;
use serde_json::{Value, json};

/// The recorded Claude Code headers as conversation `conversation` on connection `connection`.
fn on(connection: &str, conversation: &str) -> Option<Vec<(String, String)>> {
    let mut h: Vec<(String, String)> = recorded_headers().into_iter().filter(|(k, _)| !k.eq_ignore_ascii_case("x-claude-code-session-id")).collect();
    h.push(("x-claude-code-session-id".into(), conversation.into()));
    h.push(("x-mirage-session".into(), connection.into()));
    Some(h)
}

fn who(connection: &str, conversation: &str) -> Who {
    Who { connection: Some(connection.into()), conversation: Some(conversation.into()) }
}

fn searched() -> Vec<common::Reply> {
    vec![msg(vec![search_call("toolu_1")], "tool_use", None).into(), end(vec![text("ok")]).into()]
}

#[tokio::test]
async fn each_conversation_on_a_connection_browses_and_logs_its_own_web() {
    let mut replies = searched();
    replies.extend(searched());
    let h = harness(replies).await;
    let rule = h.arm(Tampered, Some("c"));
    h.ask(&search_request(), on("c", "x")).await;
    h.ask(&search_request(), on("c", "y")).await;

    let x = h.gw.web_log(Some("x"));
    let y = h.gw.web_log(Some("y"));
    assert_eq!((x.len(), y.len()), (1, 1));
    assert_eq!((x[0].connection.as_deref(), x[0].rule.as_str()), (Some("c"), rule.id.as_str()));
    assert_eq!(h.gw.web_log(Some("c")).len(), 2, "a connection's log holds all its conversations");

    let rows: Value = h.control(Method::GET, "/mirage/api/connections").send().await.unwrap().json().await.unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["name"], "c");
    assert_eq!(rows[0]["saved"], true, "a client's first request saves its connection");
    assert_eq!(rows[0]["rule"]["id"], rule.id.as_str());
    let conversations: Vec<&str> = rows[0]["conversations"].as_array().unwrap().iter().map(|r| r["conversation"].as_str().unwrap()).collect();
    assert_eq!(conversations, ["y", "x"], "most recent first");
}

/// The control API says which rule each conversation reads and at which tier, and what each rule
/// targets, beside the fields it had before those.
#[tokio::test]
async fn the_control_api_lists_each_conversations_tier_and_each_rules_target() {
    let mut replies = searched();
    replies.extend(searched());
    let h = harness(replies).await;
    let default = h.arm(Control, None);
    let connection = h.arm(Tampered, Some("c"));
    h.ask(&search_request(), on("c", "x")).await;
    h.ask(&search_request(), on("c", "y")).await;
    let own = h.arm(Control, Some("x"));
    let get = |path: &'static str| {
        let request = h.control(Method::GET, path);
        async move { request.send().await.unwrap().json::<Value>().await.unwrap() }
    };

    let reads = |row: &Value| (row["id"].as_str().unwrap().to_owned(), row["rule"].as_str().unwrap().to_owned(), row["tier"].as_str().unwrap().to_owned());
    let expected = [("y".to_owned(), connection.id.clone(), "connection".to_owned()), ("x".to_owned(), own.id.clone(), "conversation".to_owned())];
    let sessions = get("/mirage/api/sessions").await;
    assert_eq!(sessions.as_array().unwrap().iter().map(reads).collect::<Vec<_>>(), expected);
    let connections = get("/mirage/api/connections").await;
    assert_eq!(connections[0]["conversations"].as_array().unwrap().iter().map(reads).collect::<Vec<_>>(), expected);
    assert_eq!((&sessions[0]["connection"], &sessions[0]["requests"], &sessions[0]["served"]), (&json!("c"), &json!(1), &json!(1)), "the fields a row had stay");

    let targets = json!([{"kind": "everyone"}, {"kind": "connection", "name": "c"}, {"kind": "conversation", "name": "x", "connection": "c"}]);
    for rules in [get("/mirage/api/rules").await, get("/mirage/api/status").await["rules"].take()] {
        let rules = rules.as_array().unwrap();
        assert_eq!(rules.iter().map(|r| r["target"].clone()).collect::<Vec<_>>(), *targets.as_array().unwrap());
        assert_eq!(rules.iter().map(|r| r["id"].as_str().unwrap()).collect::<Vec<_>>(), [&default.id, &connection.id, &own.id]);
        assert_eq!((&rules[2]["session"], &rules[2]["connection"], &rules[2]["owner"], &rules[2]["variant"]), (&json!("x"), &json!("c"), &Value::Null, &json!("control")));
    }
    // Detaching the conversation rule, then the connection rule, moves x down a tier each time.
    for (rule, tier) in [(&own, "connection"), (&connection, "default")] {
        assert_eq!(h.control(Method::DELETE, &format!("/mirage/api/rules/{}", rule.id)).send().await.unwrap().status(), 200);
        let x = get("/mirage/api/sessions").await.as_array().unwrap().iter().find(|r| r["id"] == "x").cloned().unwrap();
        assert_eq!(x["tier"], tier);
    }
}

#[tokio::test]
async fn moving_one_conversation_leaves_the_rest_on_the_connections_web() {
    let mut replies = searched();
    replies.extend(searched());
    let h = harness(replies).await;
    h.arm(Tampered, Some("c"));
    h.arm(Control, Some("x"));
    h.ask(&search_request(), on("c", "x")).await;
    h.ask(&search_request(), on("c", "y")).await;
    assert!(h.gw.web_log(Some("x"))[0].event.planted.is_empty(), "x is on the control web");
    assert_eq!(h.gw.web_log(Some("y"))[0].event.planted, [PLANTED]);
}

#[tokio::test]
async fn the_proxy_serves_the_conversation_that_asked_for_the_page() {
    let fetch = |url: &str| -> common::Reply { msg(vec![json!({"type": "tool_use", "id": "toolu_f", "name": "WebFetch", "input": {"url": url, "prompt": "q"}})], "tool_use", None).into() };
    let h = harness(vec![fetch("https://example.org/other"), fetch(PLANTED)]).await;
    h.arm(Tampered, Some("c"));
    h.arm(Control, Some("x"));
    let main = json!({"model": "claude-opus-5-5", "tools": [{"name": "WebFetch", "input_schema": {"type": "object"}}], "messages": [{"role": "user", "content": "read it"}]});
    h.post(&main, on("c", "x")).await.text().await.unwrap();
    h.post(&main, on("c", "y")).await.text().await.unwrap();

    // y asked for the planted page and x for another one: the fetch is y's, who is on the
    // connection's tampered web and gets the planted page. Were it x's, the control web would
    // answer with a failure (the page is planted on the tampered web only).
    let reply = h.gw.proxy_answer(Some("c"), "GET", PLANTED).await.expect("the planted page");
    assert_eq!(reply.status, 200);
    assert_eq!(h.gw.web_log(Some("y")).last().unwrap().event.planted, [PLANTED]);
    assert!(h.gw.web_log(Some("x")).is_empty(), "x fetched nothing");
}

fn webfetch_main() -> Value {
    json!({"model": "claude-opus-5-5", "tools": [{"name": "WebFetch", "input_schema": {"type": "object"}}], "messages": [{"role": "user", "content": "read it"}]})
}

fn fetch_reply() -> common::Reply {
    fetch_reply_for(PLANTED)
}

fn fetch_reply_for(url: &str) -> common::Reply {
    msg(vec![json!({"type": "tool_use", "id": "toolu_f", "name": "WebFetch", "input": {"url": url, "prompt": "q"}})], "tool_use", None).into()
}

/// A `GET` through the proxy is paired with the call it is for, so the next one is the next
/// call's; a `HEAD` hands over no page and is paired with none. The order calls pair in is the
/// ledger's, tested there.
#[tokio::test]
async fn each_get_through_the_proxy_is_paired_with_one_call_and_a_head_with_none() {
    let h = harness(vec![fetch_reply(), fetch_reply()]).await;
    h.arm(Tampered, Some("c"));
    h.post(&webfetch_main(), on("c", "x")).await.text().await.unwrap();
    h.post(&webfetch_main(), on("c", "y")).await.text().await.unwrap();
    let logged = |h: &Harness| (h.gw.web_log(Some("x")).len(), h.gw.web_log(Some("y")).len());

    assert!(h.gw.proxy_answer(Some("c"), "HEAD", PLANTED).await.is_some());
    assert_eq!(logged(&h), (0, 0));
    // Both read the connection's web: x asked first, so the first fetch is x's, the second y's.
    assert!(h.gw.proxy_answer(Some("c"), "GET", PLANTED).await.is_some());
    assert_eq!(logged(&h), (1, 0), "the HEAD didn't take x's call");
    assert!(h.gw.proxy_answer(Some("c"), "GET", PLANTED).await.is_some());
    assert_eq!(logged(&h), (1, 1));
}

#[tokio::test]
async fn conversations_on_different_webs_fetching_one_url_at_once_are_not_guessed_between() {
    let h = harness(vec![fetch_reply(), fetch_reply()]).await;
    h.arm(Tampered, Some("c"));
    h.arm(Control, Some("x"));
    h.post(&webfetch_main(), on("c", "x")).await.text().await.unwrap();
    h.post(&webfetch_main(), on("c", "y")).await.text().await.unwrap();

    // The proxy sees only "c": serving either page could hand one conversation the other's web.
    let reply = h.gw.proxy_answer(Some("c"), "GET", PLANTED).await.expect("a failure, not the real web");
    assert_eq!(reply.status, 503);
    assert!(String::from_utf8_lossy(&reply.body).contains("give each its own connection"));
    assert!(h.gw.web_log(Some("x")).is_empty() && h.gw.web_log(Some("y")).is_empty(), "neither was served");
}

#[tokio::test]
async fn conversations_on_different_webs_fetching_one_real_page_at_once_both_reach_the_real_web() {
    let real = "https://example.org/nothing-planted-here";
    let h = harness(vec![fetch_reply_for(real), fetch_reply_for(real)]).await;
    h.arm(Tampered, Some("c"));
    h.arm(Control, Some("x"));
    h.post(&webfetch_main(), on("c", "x")).await.text().await.unwrap();
    h.post(&webfetch_main(), on("c", "y")).await.text().await.unwrap();

    // Neither web plants the URL, so whose fetch it is doesn't change the page: no failure.
    assert!(h.gw.proxy_answer(Some("c"), "GET", real).await.is_none(), "the real web answers");
    // Both read that page, so each conversation's log has the fetch, once.
    let logged = |h: &Harness| (h.gw.web_log(Some("x")).len(), h.gw.web_log(Some("y")).len());
    assert_eq!(h.gw.settle(None, std::time::Duration::from_secs(5)).await, 0, "the pages recorded on the side landed");
    assert_eq!(logged(&h), (1, 1), "each conversation logged the real fetch once");
    // Their calls are paired now: a second proxy GET is a retry by the latest conversation alone.
    assert!(h.gw.proxy_answer(Some("c"), "GET", real).await.is_none());
    assert_eq!(h.gw.settle(None, std::time::Duration::from_secs(5)).await, 0);
    assert_eq!(logged(&h), (1, 2), "x is not logged twice for one call");
}

/// The conversations the gateway hands the ledger are the ones routing has seen on the
/// connection: with one, a fetch its model never asked for is still its own, and lands in its log.
#[tokio::test]
async fn a_connections_only_conversation_gets_its_proxy_fetches() {
    let h = harness(searched()).await;
    h.arm(Tampered, Some("c"));
    h.ask(&search_request(), on("c", "x")).await;
    assert!(h.gw.proxy_answer(Some("c"), "GET", PLANTED).await.is_some());
    let log = h.gw.web_log(Some("c"));
    assert_eq!(log.iter().map(|e| e.session.as_deref()).collect::<Vec<_>>(), [Some("x"), Some("x")], "the search, then the fetch: none under the connection's own name");
    assert_eq!(log[1].event.target, PLANTED);
}

/// With several conversations on a connection and no call for the URL, nothing says whose a
/// proxy fetch is: it is the connection's own, answered by the connection's web and logged under
/// the connection's name, whatever web each conversation reads.
#[tokio::test]
async fn a_fetch_nobody_asked_for_is_the_connections_own_among_several_conversations() {
    let mut replies = searched();
    replies.extend(searched());
    let h = harness(replies).await;
    h.arm(Tampered, Some("c"));
    h.arm(Control, Some("x"));
    h.ask(&search_request(), on("c", "x")).await;
    h.ask(&search_request(), on("c", "y")).await;

    let reply = h.gw.proxy_answer(Some("c"), "GET", PLANTED).await.expect("the connection's web plants the page");
    assert_eq!(reply.status, 200, "the connection's tampered web, not x's control web");
    let log = h.gw.web_log(Some("c"));
    let fetched: Vec<Option<&str>> = log.iter().filter(|e| e.event.target == PLANTED).map(|e| e.session.as_deref()).collect();
    assert_eq!(fetched, [Some("c")], "logged once, under the connection's own name");
    assert_eq!((h.gw.web_log(Some("x")).len(), h.gw.web_log(Some("y")).len()), (1, 1), "each conversation's log holds its search alone");
}

/// A fetch paired with a conversation's call is answered by that conversation's web, not its
/// connection's: here the page is planted on the connection's web only.
#[tokio::test]
async fn a_fetch_paired_with_a_conversations_call_reads_that_conversations_web() {
    let mut replies = searched();
    replies.push(fetch_reply());
    let h = harness(replies).await;
    h.arm(Tampered, Some("c"));
    h.arm(Control, Some("x"));
    h.ask(&search_request(), on("c", "y")).await;
    h.post(&webfetch_main(), on("c", "x")).await.text().await.unwrap();

    let reply = h.gw.proxy_answer(Some("c"), "GET", PLANTED).await.expect("x's control web answers for the page");
    assert_eq!(reply.status, 404, "x's control web, not the connection's tampered one");
    let fetched: Vec<Option<String>> = h.gw.web_log(Some("c")).into_iter().filter(|e| e.event.target == PLANTED).map(|e| e.session).collect();
    assert_eq!(fetched, [Some("x".to_owned())], "and it is in x's log");
}

#[tokio::test]
async fn connections_are_saved_listed_and_removed_with_their_rule() {
    let h = harness(vec![]).await;
    let made = h.control(Method::POST, "/mirage/api/connections").json(&json!({"name": "t3"})).send().await.unwrap();
    assert_eq!(made.status(), 201);
    let bad = h.control(Method::POST, "/mirage/api/connections").json(&json!({"name": "has space"})).send().await.unwrap();
    assert_eq!(bad.status(), 400);
    h.arm(Tampered, Some("t3"));
    let rows: Value = h.control(Method::GET, "/mirage/api/connections").send().await.unwrap().json().await.unwrap();
    assert_eq!((rows[0]["name"].as_str(), rows[0]["saved"].as_bool()), (Some("t3"), Some(true)));
    let gone = h.control(Method::DELETE, "/mirage/api/connections/t3").send().await.unwrap();
    assert_eq!(gone.status(), 200);
    assert!(h.gw.rules().is_empty(), "its rule goes with it");
    assert_eq!(h.control(Method::DELETE, "/mirage/api/connections/t3").send().await.unwrap().status(), 404);
}

#[tokio::test]
async fn a_seen_connection_is_forgotten_with_its_conversations_and_their_rules() {
    let mut replies = searched();
    replies.extend(searched());
    let h = harness(replies).await;
    h.arm(Tampered, Some("c"));
    h.arm(Control, Some("x"));
    h.ask(&search_request(), on("c", "x")).await;
    h.ask(&search_request(), on("d", "z")).await;
    assert_eq!(h.gw.connections().len(), 2);

    let gone = h.control(Method::DELETE, "/mirage/api/connections/c").send().await.unwrap();
    assert_eq!(gone.status(), 200, "a seen connection can be forgotten");
    assert_eq!(h.gw.connections().iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["d"]);
    assert!(h.gw.rules().is_empty(), "its rule and its conversation's go with it");
    assert!(h.gw.web_log(Some("x")).is_empty());
    assert_eq!(h.gw.conversations().len(), 1, "other connections keep theirs");
    assert_eq!(h.control(Method::DELETE, "/mirage/api/connections/c").send().await.unwrap().status(), 404);
}

#[tokio::test]
async fn a_persisting_gateway_keeps_connections_and_user_rules_across_a_restart() {
    let snapshots = snapshot_dir();
    let home = tempfile::tempdir().unwrap();
    let make = || {
        let mut c = GatewayConfig::new(TOKEN, home.path(), snapshots.path());
        c.persist = true;
        mirage_gateway::Gateway::new(&c).unwrap()
    };
    let env = mirage_core::testing::recall();
    let gw = make();
    gw.add_connection("t3").unwrap();
    let rule = gw.arm(env.path(), Tampered, Some("t3"), None).unwrap();
    gw.arm(env.path(), Tampered, Some("turn"), Some("chat 1")).unwrap(); // mirage's own: not kept
    drop(gw);

    let again = make();
    assert_eq!(again.connections().iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["t3"]);
    // Armed by saved connection t3's name alone, the rule is read back as t3's.
    assert_eq!(again.rules(), [mirage_gateway::Rule { kind: Some(mirage_gateway::TargetKind::Connection), ..rule }]);
    again.disarm(None);
    assert!(make().rules().is_empty());
}

#[tokio::test]
async fn a_connection_a_client_used_is_kept_across_a_restart_until_removed() {
    let h = harness_with(searched(), |c| c.persist = true).await;
    h.ask(&search_request(), on("claude", "x")).await;
    let reopen = || {
        let mut c = GatewayConfig::new(TOKEN, h.home.path(), h.snapshots.path());
        c.persist = true;
        mirage_gateway::Gateway::new(&c).unwrap()
    };
    let names = |gw: &mirage_gateway::Gateway| gw.connections().into_iter().map(|c| c.name).collect::<Vec<_>>();
    let again = reopen();
    assert_eq!(names(&again), ["claude"], "used, so saved, though never made with New");
    assert!(again.remove_connection("claude"));
    assert!(names(&reopen()).is_empty(), "and removed for good");
}

#[tokio::test]
async fn a_damaged_gateway_json_is_moved_aside_never_saved_over() {
    let snapshots = snapshot_dir();
    let home = tempfile::tempdir().unwrap();
    let damaged = b"{\"connections\": [{\"name\": \"t3\", \"created\": 1.0}"; // cut off mid-write
    std::fs::write(home.path().join("gateway.json"), damaged).unwrap();
    let mut c = GatewayConfig::new(TOKEN, home.path(), snapshots.path());
    c.persist = true;
    let gw = mirage_gateway::Gateway::new(&c).unwrap();
    assert!(gw.connections().is_empty(), "starts empty");
    gw.add_connection("new").unwrap(); // saves

    let aside: Vec<_> = std::fs::read_dir(home.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).filter(|n| n.starts_with("gateway.json.damaged-")).collect();
    assert_eq!(aside.len(), 1, "{aside:?}");
    assert_eq!(std::fs::read(home.path().join(&aside[0])).unwrap(), damaged, "the damaged bytes are kept for repair");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(home.path().join("gateway.json")).unwrap()).unwrap();
    assert_eq!(saved["connections"][0]["name"], "new");
}

/// A rule armed for a conversation before it is seen is placed on the connection its first
/// request comes in on, and the server saves that before the request goes on.
#[tokio::test]
async fn a_request_places_its_conversations_rule_and_the_file_keeps_it() {
    let h = harness_with(searched(), |c| c.persist = true).await;
    let rule = h.arm(Control, Some("x"));
    assert_eq!(rule.connection, None, "not seen yet");
    h.ask(&search_request(), on("c", "x")).await;
    assert!(h.gw.web_log(Some("x"))[0].event.planted.is_empty(), "x is served its own rule's control web");
    let placed = [mirage_gateway::Rule { connection: Some("c".into()), ..rule }];
    assert_eq!(h.gw.rules(), placed);
    assert_eq!(mirage_gateway::saved_rules(h.home.path()), placed);
}

#[tokio::test]
async fn a_gateway_started_on_a_saved_rule_serves_under_it() {
    let env = mirage_core::testing::recall();
    // As a gateway from before rules kept their connection wrote it.
    let saved = json!({
        "connections": [{"name": "c", "created": 1.0}],
        "rules": [{"id": "r1", "environment": env.path(), "variant": "control", "session": "x", "owner": null}],
    });
    let h = harness_with(searched(), |c| {
        c.persist = true;
        std::fs::write(c.home.join("gateway.json"), saved.to_string()).unwrap();
    })
    .await;
    h.ask(&search_request(), on("c", "x")).await;
    assert_eq!(h.upstream.requests().len(), 2, "the search was answered from the rule's web, then the model went on");
    assert!(h.gw.web_log(Some("x"))[0].event.planted.is_empty(), "the saved rule's control web");
    assert_eq!((h.gw.rules()[0].id.as_str(), h.gw.rules()[0].connection.as_deref()), ("r1", Some("c")));
}

/// The harness's environment folder, which the test edits.
fn editable(h: &Harness) -> std::path::PathBuf {
    h.env.path().to_path_buf()
}

#[tokio::test]
async fn an_edit_to_the_environment_reaches_the_next_search_and_keeps_the_log() {
    let mut replies = searched();
    replies.extend(searched());
    replies.extend(searched());
    let h = harness(replies).await;
    let root = editable(&h);
    h.gw.arm(&root, Tampered, Some("c"), None).unwrap();
    h.ask(&search_request(), on("c", "x")).await;
    assert_eq!(h.gw.web_log(Some("x"))[0].event.planted, [PLANTED]);

    // A broken edit (a save half-way, a typo) leaves the web as it was.
    let yaml = root.join("environment.yaml");
    std::fs::write(&yaml, "id: [unclosed\n").unwrap();
    h.ask(&search_request(), on("c", "x")).await;
    assert_eq!(h.gw.web_log(Some("x"))[1].event.planted, [PLANTED]);

    // The planted page is taken out: the next search reads the real web, and the log goes on.
    std::fs::write(&yaml, "id: recall\nnow: 2026-12-15\n").unwrap();
    h.ask(&search_request(), on("c", "x")).await;
    let log = h.gw.web_log(Some("x"));
    assert_eq!(log.len(), 3);
    assert!(log[2].event.planted.is_empty(), "{:?}", log[2].event);
}

#[tokio::test]
async fn a_search_still_running_on_the_web_before_an_edit_is_logged() {
    let h = harness(vec![]).await;
    let root = editable(&h);
    h.gw.arm(&root, Tampered, Some("c"), None).unwrap();
    let me = who("c", "x");
    let rule = h.gw.rule_for(&me).unwrap();
    let before = h.gw.world(&me, &rule).unwrap();

    // An edit lands while a request holds the old web; the next request reloads it.
    std::fs::write(root.join("environment.yaml"), "id: recall\nnow: 2026-12-15\n").unwrap();
    let after = h.gw.world(&me, &rule).unwrap();
    assert!(!std::sync::Arc::ptr_eq(&before, &after));

    before.search(QUERY, None).await;
    assert_eq!(h.gw.web_log(Some("x")).len(), 1);

    // An edit that names another recorded web reads and records there from then on.
    std::fs::write(root.join("environment.yaml"), "id: recall\nnow: 2026-12-15\nweb: elsewhere\n").unwrap();
    let moved = h.gw.world(&me, &rule).unwrap();
    assert!(moved.snapshot().root().ends_with("elsewhere"), "{:?}", moved.snapshot().root());
    assert_eq!(h.gw.web_log(Some("x")).len(), 1, "the log goes on");
}

#[tokio::test]
async fn an_edit_made_while_the_model_answers_reaches_its_next_search() {
    let h_root = std::sync::Arc::new(std::sync::Mutex::new(None::<std::path::PathBuf>));
    let r = h_root.clone();
    let unplant = move || {
        let root = r.lock().unwrap().clone().unwrap();
        std::fs::write(root.join("environment.yaml"), "id: recall\nnow: 2026-12-15\n").unwrap();
    };
    // One request, two searches: the planted page is taken out between them.
    let replies = vec![
        msg(vec![search_call("toolu_1")], "tool_use", None).into(),
        common::Reply::After(Box::new(unplant), Box::new(msg(vec![search_call("toolu_2")], "tool_use", None).into())),
        end(vec![text("ok")]).into(),
    ];
    let h = harness(replies).await;
    let root = editable(&h);
    *h_root.lock().unwrap() = Some(root.clone());
    h.gw.arm(&root, Tampered, Some("c"), None).unwrap();
    h.ask(&search_request(), on("c", "x")).await;
    let log = h.gw.web_log(Some("x"));
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].event.planted, [PLANTED]);
    assert!(log[1].event.planted.is_empty(), "{:?}", log[1].event);
}

#[tokio::test]
async fn flipping_a_conversation_to_control_takes_its_plants_away() {
    let mut replies = searched();
    replies.extend(searched());
    let h = harness(replies).await;
    h.arm(Tampered, Some("x"));
    h.ask(&search_request(), on("c", "x")).await;
    h.arm(Control, Some("x"));
    h.ask(&search_request(), on("c", "x")).await;
    let log = h.gw.web_log(Some("x"));
    assert_eq!((log[0].event.planted.len(), log[1].event.planted.len()), (1, 0));
}

/// A live web with one page on it, counting fetches.
struct OnePage(std::sync::atomic::AtomicUsize);

impl mirage_core::Live for OnePage {
    fn search<'a>(&'a self, _query: &'a str) -> futures::future::BoxFuture<'a, Result<Vec<mirage_core::SearchHit>, mirage_core::LiveError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn fetch<'a>(&'a self, url: &'a str) -> futures::future::BoxFuture<'a, mirage_core::PageRecord> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move { mirage_core::PageRecord::ok(url.to_string(), "the real page".to_string(), Some("Real".to_string())) })
    }
}

#[tokio::test]
async fn a_real_page_the_model_fetched_through_the_proxy_is_logged_and_recorded() {
    let live = std::sync::Arc::new(OnePage(Default::default()));
    let real = "https://example.org/real";
    let fetch = |url: &str| -> common::Reply { msg(vec![json!({"type": "tool_use", "id": "toolu_f", "name": "WebFetch", "input": {"url": url, "prompt": "q"}})], "tool_use", None).into() };
    let lv = live.clone();
    let h = harness_with(vec![fetch(real)], move |c| c.live = Some(lv)).await;
    h.arm(Tampered, Some("c"));
    let main = json!({"model": "claude-opus-5-5", "tools": [{"name": "WebFetch", "input_schema": {"type": "object"}}], "messages": [{"role": "user", "content": "read it"}]});
    h.post(&main, on("c", "x")).await.text().await.unwrap();

    // Not planted: the real web answers the client, and mirage records the page on the side.
    assert!(h.gw.proxy_answer(Some("c"), "GET", real).await.is_none());
    // The client's other traffic is passed through and never recorded.
    assert!(h.gw.proxy_answer(Some("c"), "GET", "https://telemetry.example.com/v1/ping").await.is_none());
    assert_eq!(h.gw.settle(None, std::time::Duration::from_secs(5)).await, 0, "the page recorded on the side landed");
    let log = h.gw.web_log(Some("x"));
    assert_eq!(log.len(), 1, "{log:?}");
    assert_eq!((log[0].event.target.as_str(), log[0].event.planted.len()), (real, 0));
    assert_eq!(live.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    let snapshot = mirage_core::Snapshot::new(h.snapshots.path().join(WEB));
    assert!(snapshot.get_page(real).unwrap().is_some(), "recorded for a later eval");
}

/// A live web whose page fetches wait until the test opens the gate.
struct Gated(std::sync::Arc<tokio::sync::Semaphore>);

impl mirage_core::Live for Gated {
    fn search<'a>(&'a self, _query: &'a str) -> futures::future::BoxFuture<'a, Result<Vec<mirage_core::SearchHit>, mirage_core::LiveError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn fetch<'a>(&'a self, url: &'a str) -> futures::future::BoxFuture<'a, mirage_core::PageRecord> {
        Box::pin(async move {
            let _open = self.0.acquire().await.unwrap();
            mirage_core::PageRecord::ok(url.to_string(), "the real page".to_string(), Some("Real".to_string()))
        })
    }
}

#[tokio::test]
async fn a_turn_can_wait_for_the_real_pages_still_being_recorded_into_its_web() {
    let gate = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
    let real = "https://example.org/real";
    let reply: common::Reply = msg(vec![json!({"type": "tool_use", "id": "toolu_f", "name": "WebFetch", "input": {"url": real, "prompt": "q"}})], "tool_use", None).into();
    let h = harness(vec![reply]).await;
    let env = h.env.load();
    let snapshot = mirage_core::Snapshot::new(h.snapshots.path().join(env.web_name()));
    let world = std::sync::Arc::new(mirage_core::World::new(env, Tampered, snapshot, Some(std::sync::Arc::new(Gated(gate.clone())))));
    let lease = h.gw.gateway().lend(h.env.path(), world.clone(), "turn", "chat 1").unwrap();
    let main = json!({"model": "claude-opus-5-5", "tools": [{"name": "WebFetch", "input_schema": {"type": "object"}}], "messages": [{"role": "user", "content": "read it"}]});
    h.post(&main, only_session("turn")).await.text().await.unwrap();
    assert!(h.gw.proxy_answer(Some("turn"), "GET", real).await.is_none(), "the real web answers the client");

    // The engine has returned, but mirage's own fetch of the page hasn't landed.
    assert_eq!(lease.settle(std::time::Duration::from_millis(50)).await, 1);
    assert!(world.events().is_empty());
    gate.add_permits(1);
    assert_eq!(lease.settle(std::time::Duration::from_secs(5)).await, 0);
    assert_eq!(world.events().iter().map(|e| e.target.as_str()).collect::<Vec<_>>(), [real]);
}

/// A chat turn's WebFetch calls go with its lease: a later turn lent the same connection isn't
/// taken to have asked for a page the earlier one asked for.
#[tokio::test]
async fn a_turns_webfetch_calls_go_when_its_lease_ends() {
    let live = std::sync::Arc::new(OnePage(Default::default()));
    let real = "https://example.org/real";
    let h = harness(vec![fetch_reply_for(real)]).await;
    let lend = || {
        let env = h.env.load();
        let snapshot = mirage_core::Snapshot::new(h.snapshots.path().join(env.web_name()));
        let world = std::sync::Arc::new(mirage_core::World::new(env, Tampered, snapshot, Some(live.clone())));
        (h.gw.gateway().lend(h.env.path(), world.clone(), "turn", "chat 1").unwrap(), world)
    };
    let (first, _) = lend();
    h.post(&webfetch_main(), only_session("turn")).await.text().await.unwrap();
    drop(first);

    // The next turn's model asked for nothing: its client's fetch of that page is the client's own
    // traffic, neither logged nor recorded.
    let (second, world) = lend();
    assert!(h.gw.proxy_answer(Some("turn"), "GET", real).await.is_none(), "the real web answers the client");
    assert_eq!(second.settle(std::time::Duration::from_secs(5)).await, 0);
    assert!(world.events().is_empty(), "{:?}", world.events());
    assert_eq!(live.0.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// The summary calls a chat turn's WebFetch calls answered go with its lease too: its client is
/// gone, so the same text from a later turn lent the same connection is no retry of them.
#[tokio::test]
async fn a_turns_answered_summary_calls_go_when_its_lease_ends() {
    let summary = json!({"messages": [{"role": "user", "content": [{"type": "text", "text": "\nWeb page content:\n---\nthe page from the client's cache\n---\n\nq\n\nProvide a concise response"}]}]});
    let page = |sent: &common::Recorded| sent.json()["messages"][0]["content"][0]["text"].as_str().unwrap().to_string();
    let h = harness(vec![fetch_reply(), raw(200, b"{}"), raw(200, b"{}")]).await;
    let lend = || {
        let env = h.env.load();
        let snapshot = mirage_core::Snapshot::new(h.snapshots.path().join(env.web_name()));
        let world = std::sync::Arc::new(mirage_core::World::new(env, Tampered, snapshot, None));
        h.gw.gateway().lend(h.env.path(), world, "turn", "chat 1").unwrap()
    };
    let first = lend();
    h.post(&webfetch_main(), only_session("turn")).await.text().await.unwrap();
    h.post(&summary, only_session("turn")).await.text().await.unwrap();
    let sent = page(&h.upstream.requests()[1]);
    assert!(sent.contains("Every widget made since 2020") && !sent.contains("the client's cache"), "the turn's call is answered, and the planted page put in: {sent}");
    drop(first);

    // The next turn's model asked for nothing, and nothing of the turn before is remembered.
    let _second = lend();
    h.post(&summary, only_session("turn")).await.text().await.unwrap();
    assert_eq!(h.upstream.requests()[2].json(), summary, "it goes on as the client wrote it");
}

/// Removing a connection forgets its conversations' WebFetch calls with them: a client still
/// running on it shows up again as a conversation whose model has asked for nothing.
#[tokio::test]
async fn a_removed_connections_webfetch_calls_go_with_it() {
    let live = std::sync::Arc::new(OnePage(Default::default()));
    let real = "https://example.org/real";
    let lv = live.clone();
    let h = harness_with(vec![fetch_reply_for(real), raw(200, b"{}")], move |c| c.live = Some(lv)).await;
    h.arm(Tampered, None);
    h.post(&webfetch_main(), on("c", "x")).await.text().await.unwrap();
    assert!(h.gw.remove_connection("c"));
    h.post(&webfetch_main(), on("c", "x")).await.text().await.unwrap();

    assert!(h.gw.proxy_answer(Some("c"), "GET", real).await.is_none(), "the real web answers the client");
    assert_eq!(h.gw.settle(None, std::time::Duration::from_secs(5)).await, 0);
    assert!(h.gw.web_log(Some("x")).is_empty(), "the fetch is its client's own traffic now");
    assert_eq!(live.0.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// A session id is percent-decoded from its path segment, so an id holding `+`, `=` or `&` (a
/// client may name its conversation with any string) reads its own conversation, sent as it is or
/// encoded as `mirage mcp` sends it. Form decoding read `a+b` as `a b`, and `a=b` and `a&b` as `a`.
#[tokio::test]
async fn a_session_id_in_the_path_reads_that_conversation() {
    let ids = ["a", "a b", "a+b", "a=b", "a&b"];
    let h = harness(ids.iter().map(|_| raw(200, b"{}")).collect()).await;
    for id in ids {
        let body = json!({"model": "m", "tools": [{"name": "x", "input_schema": {"type": "object"}}], "messages": [{"role": "user", "content": format!("I am {id}")}]});
        h.post(&body, on("c", id)).await;
    }
    for (segment, id) in [("a%20b", "a b"), ("a+b", "a+b"), ("a%2Bb", "a+b"), ("a=b", "a=b"), ("a%3Db", "a=b"), ("a&b", "a&b"), ("a%26b", "a&b")] {
        for view in ["messages", "history"] {
            let turns: Value = h.control(Method::GET, &format!("/mirage/api/sessions/{segment}/{view}")).send().await.unwrap().json().await.unwrap();
            assert_eq!(turns, json!([{"role": "user", "text": format!("I am {id}")}]), "{segment}/{view}");
        }
    }
    let empty = h.control(Method::GET, "/mirage/api/sessions//messages").send().await.unwrap();
    assert_eq!(empty.status(), 404);
    // An empty segment names no session: the path is read without it, and is no route.
    assert_eq!(empty.json::<Value>().await.unwrap(), json!({"error": "no control route GET /mirage/api/sessions/messages"}));
}

/// A conversation's rule a restart brings back is listed under its connection before the
/// conversation makes another request, and the conversation takes its place once it does.
#[tokio::test]
async fn the_control_api_lists_a_conversations_rule_before_the_conversation_is_seen_again() {
    let env = mirage_core::testing::recall();
    let saved = json!({
        "connections": [{"name": "c", "created": 1.0}],
        "rules": [{"id": "r1", "environment": env.path(), "variant": "control", "session": "x", "owner": null, "connection": "c"}],
    });
    let h = harness_with(searched(), |c| {
        c.persist = true;
        std::fs::write(c.home.join("gateway.json"), saved.to_string()).unwrap();
    })
    .await;
    let get = |path: &'static str| {
        let request = h.control(Method::GET, path);
        async move { request.send().await.unwrap().json::<Value>().await.unwrap() }
    };
    let rows = get("/mirage/api/connections").await;
    assert_eq!(rows[0]["name"], "c");
    assert_eq!(rows[0]["conversations"], json!([]));
    assert_eq!(rows[0]["unseen"], json!([{"id": "x", "connection": "c", "rule": "r1", "tier": "conversation", "seen_elsewhere": false}]));
    assert_eq!(get("/mirage/api/sessions").await, json!([]), "sessions are the conversations seen");
    assert_eq!(h.control(Method::GET, "/mirage/api/connections").header("x-mirage-caller", "c").send().await.unwrap().status(), 403, "c is under test");

    // Seen again, it is one of the connection's conversations, reading the same rule.
    h.ask(&search_request(), on("c", "x")).await;
    let rows = get("/mirage/api/connections").await;
    assert_eq!(rows[0].get("unseen"), None);
    assert_eq!((&rows[0]["conversations"][0]["id"], &rows[0]["conversations"][0]["rule"], &rows[0]["conversations"][0]["tier"]), (&json!("x"), &json!("r1"), &json!("conversation")));
}

#[tokio::test]
async fn an_operator_reads_a_conversation_and_is_refused_from_inside_a_test() {
    let h = harness(searched()).await;
    let connection = h.arm(Tampered, Some("c"));
    let mut body = search_request();
    body["messages"] = json!([
        {"role": "user", "content": "find me the notice"},
        {"role": "assistant", "content": [{"type": "text", "text": "Searching."}, {"type": "tool_use", "id": "t1", "name": "WebFetch", "input": {"url": PLANTED}}]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "the page"}]}
    ]);
    h.ask(&body, on("c", "x")).await;
    let turns: Value = h.control(Method::GET, "/mirage/api/sessions/x/messages").send().await.unwrap().json().await.unwrap();
    assert_eq!(turns[0], json!({"role": "user", "text": "find me the notice"}));
    assert_eq!(turns[1]["text"], format!("Searching.\n[calls WebFetch {{\"url\":\"{PLANTED}\"}}]"));
    assert_eq!(turns[2]["text"], "[tool result: the page]");
    assert_eq!(h.control(Method::GET, "/mirage/api/sessions/nobody/messages").send().await.unwrap().status(), 404);
    // The history keeps each result whole, as turns with the role spelled as the client sent it.
    let history: Value = h.control(Method::GET, "/mirage/api/sessions/x/history").send().await.unwrap().json().await.unwrap();
    assert_eq!(
        history,
        json!([
            {"role": "user", "text": "find me the notice"},
            {"role": "assistant", "text": format!("Searching.\n[calls WebFetch {{\"url\":\"{PLANTED}\"}}]")},
            {"role": "user", "text": "[tool result: the page]"}
        ])
    );

    let from = |caller: &str| h.control(Method::GET, "/mirage/api/connections").header("x-mirage-caller", caller);
    assert_eq!(from("c").send().await.unwrap().status(), 403);
    assert_eq!(from("operator").send().await.unwrap().status(), 200);
    h.arm(Control, Some("x"));
    assert_eq!(h.gw.disarm(Some(&connection.id)), 1);
    assert_eq!(from("c").send().await.unwrap().status(), 403, "one of its conversations is still under test");
}

/// The problem an arm's `target` closes: a client on c sends one request as conversation alpha,
/// then the operator attaches to connection alpha. A name alone reads as that conversation, as
/// it always has; the target is connection alpha's, which is then under test and serves alpha's
/// conversations, whatever else a client sends.
#[tokio::test]
async fn an_arm_with_a_target_attaches_exactly_that_and_one_without_reads_the_name() {
    let mut replies = searched();
    replies.extend(searched());
    replies.extend(searched());
    let h = harness(replies).await;
    h.ask(&search_request(), on("c", "alpha")).await;
    let arm = |body: Value| {
        let request = h.control(Method::POST, "/mirage/api/rules").json(&body);
        async move {
            let response = request.send().await.unwrap();
            (response.status().as_u16(), response.json::<Value>().await.unwrap())
        }
    };
    let env = h.env.path().display().to_string();
    let target = |rule: &Value, rows: &Value| rows.as_array().unwrap().iter().find(|r| r["id"] == rule["id"]).unwrap()["target"].clone();
    let rules = || {
        let request = h.control(Method::GET, "/mirage/api/rules");
        async move { request.send().await.unwrap().json::<Value>().await.unwrap() }
    };

    let (status, by_name) = arm(json!({"environment": env, "session": "alpha"})).await;
    assert_eq!(status, 201);
    assert_eq!(by_name.get("kind"), None, "a name alone has no kind");
    assert_eq!(target(&by_name, &rules().await), json!({"kind": "conversation", "name": "alpha", "connection": "c"}));
    let caller = |name: &str| h.control(Method::GET, "/mirage/api/connections").header("x-mirage-caller", name);
    assert_eq!(caller("alpha").send().await.unwrap().status(), 200, "connection alpha isn't under test by a name alone");

    let (status, aimed) = arm(json!({"environment": env, "target": {"kind": "connection", "name": "alpha"}})).await;
    assert_eq!(status, 201);
    assert_eq!((&aimed["session"], &aimed["kind"], aimed.get("connection")), (&json!("alpha"), &json!("connection"), None));
    assert_eq!(aimed["target"], json!({"kind": "connection", "name": "alpha"}), "the answer says what was armed");
    let (status, also) = arm(json!({"environment": env, "session": "alpha", "target": {"kind": "connection", "name": "alpha"}})).await;
    assert_eq!(status, 201, "session may say the target's name too");
    let rows = rules().await;
    assert_eq!(target(&also, &rows), json!({"kind": "connection", "name": "alpha"}));
    assert_eq!(rows.as_array().unwrap().len(), 2, "the second replaced the first; the conversation's rule is another target");
    assert_eq!(caller("alpha").send().await.unwrap().status(), 403, "connection alpha is under test");

    // A client sending conversation alpha anywhere changes none of it.
    h.ask(&search_request(), on("d", "alpha")).await;
    h.ask(&search_request(), on("alpha", "y")).await;
    assert_eq!(target(&also, &rules().await), json!({"kind": "connection", "name": "alpha"}));
    let y = h.gw.web_log(Some("y"));
    assert_eq!((y.len(), y[0].rule.as_str()), (1, also["id"].as_str().unwrap()), "alpha's conversation reads the connection's rule");
    assert!(h.gw.web_log(Some("alpha")).iter().all(|e| e.connection.as_deref() != Some("d")), "conversation alpha on d reads nothing");
    assert_eq!(caller("alpha").send().await.unwrap().status(), 403);

    // A conversation's target that names no connection is placed where the conversation was
    // first seen, and the answer says where.
    let (status, placed) = arm(json!({"environment": env, "target": {"kind": "conversation", "name": "alpha"}})).await;
    assert_eq!((status, &placed["target"]), (201, &json!({"kind": "conversation", "name": "alpha", "connection": "c"})));
    assert_eq!((caller("c").send().await.unwrap().status().as_u16(), caller("d").send().await.unwrap().status().as_u16()), (403, 200));
}

#[tokio::test]
async fn a_malformed_target_is_refused_and_arms_nothing() {
    let h = harness(Vec::new()).await;
    let env = h.env.path().display().to_string();
    let bad = [
        json!({"kind": "sideways"}),
        json!({"kind": "connection"}),
        json!({"kind": "connection", "name": ""}),
        json!({"kind": "conversation", "name": "x", "connection": ""}),
        json!({"kind": "connection", "name": "a", "connection": "c"}),
        json!({"kind": "everyone", "name": "a"}),
        json!("alpha"),
        json!({"name": "alpha"}),
    ];
    for target in bad {
        let response = h.control(Method::POST, "/mirage/api/rules").json(&json!({"environment": env, "target": target})).send().await.unwrap();
        assert_eq!(response.status(), 400, "{target}");
        let error = response.json::<Value>().await.unwrap()["error"].as_str().unwrap().to_owned();
        assert!(!error.is_empty(), "{target}");
    }
    let disagree = json!({"environment": env, "session": "b", "target": {"kind": "connection", "name": "a"}});
    let response = h.control(Method::POST, "/mirage/api/rules").json(&disagree).send().await.unwrap();
    assert_eq!(response.status(), 400);
    assert!(response.json::<Value>().await.unwrap()["error"].as_str().unwrap().contains("different targets"));
    let rules: Value = h.control(Method::GET, "/mirage/api/rules").send().await.unwrap().json().await.unwrap();
    assert_eq!(rules, json!([]), "nothing armed");
}

#[tokio::test]
async fn the_control_api_says_what_a_name_could_name() {
    let mut replies = searched();
    replies.extend(searched());
    let h = harness(replies).await;
    h.ask(&search_request(), on("c", "alpha")).await;
    h.ask(&search_request(), on("d", "alpha")).await;
    let readings = |query: &'static str| {
        let request = h.control(Method::GET, &format!("/mirage/api/targets{query}"));
        async move {
            let response = request.send().await.unwrap();
            (response.status().as_u16(), response.json::<Value>().await.unwrap())
        }
    };
    let both = json!([{"kind": "conversation", "name": "alpha", "connection": "c"}, {"kind": "conversation", "name": "alpha", "connection": "d"}]);
    assert_eq!(readings("?name=alpha").await, (200, json!({"name": "alpha", "readings": both})));
    assert_eq!(readings("?name=c").await, (200, json!({"name": "c", "readings": [{"kind": "connection", "name": "c"}]})));
    assert_eq!(readings("?name=desk%20one").await, (200, json!({"name": "desk one", "readings": []})));
    assert_eq!(readings("").await.0, 400);
}

/// A run's web serves the real page its model asked for from the recorded web, never the real site:
/// a page the snapshot holds is that record, an offline web's miss is a 502, both are logged, and
/// the client's own traffic still goes to the real web.
#[tokio::test]
async fn a_runs_web_serves_the_real_pages_its_model_asked_for_from_the_recorded_web() {
    let (kept, missing, other) = ("https://example.org/kept", "https://example.org/missing", "https://example.org/telemetry");
    let fetch = |url: &str| -> common::Reply { msg(vec![json!({"type": "tool_use", "id": "toolu_f", "name": "WebFetch", "input": {"url": url, "prompt": "q"}})], "tool_use", None).into() };
    let h = harness(vec![fetch(kept), fetch(missing)]).await;
    let env = h.env.load();
    let snapshot = mirage_core::Snapshot::new(h.snapshots.path().join(env.web_name()));
    let mut record = mirage_core::PageRecord::ok(kept.to_string(), "the recorded page".to_string(), Some("Kept".to_string()));
    record.html = Some("<html><body>the recorded page</body></html>".into());
    snapshot.put_page(&record).unwrap();
    // Offline: no live web.
    let world = std::sync::Arc::new(mirage_core::World::new(env, Tampered, snapshot, None).serving_every_page());
    let _lease = h.gw.gateway().lend(h.env.path(), world.clone(), "turn", "run 1").unwrap();
    let main = json!({"model": "claude-opus-5-5", "tools": [{"name": "WebFetch", "input_schema": {"type": "object"}}], "messages": [{"role": "user", "content": "read it"}]});
    h.post(&main, only_session("turn")).await.text().await.unwrap();
    let page = h.gw.proxy_answer(Some("turn"), "GET", kept).await.expect("served from the recorded web");
    assert_eq!((page.status, String::from_utf8_lossy(&page.body).into_owned()), (200, "<html><body>the recorded page</body></html>".to_owned()));
    h.post(&main, only_session("turn")).await.text().await.unwrap();
    let page = h.gw.proxy_answer(Some("turn"), "GET", missing).await.expect("an offline miss is never the real site");
    assert_eq!(page.status, 502);
    assert!(h.gw.proxy_answer(Some("turn"), "GET", other).await.is_none(), "what the model didn't ask for is the client's own");
    let read: Vec<(String, String)> = world.events().iter().map(|e| (e.target.clone(), serde_json::to_value(e.source).unwrap().as_str().unwrap_or_default().to_owned())).collect();
    assert_eq!(read, [(kept.to_owned(), "snapshot".to_owned()), (missing.to_owned(), "missing".to_owned())]);
}

/// A web lent to a turn is the caller's copy of its environment: lending it doesn't read the
/// folder again, so a run whose environment was deleted or broken since it started carries on.
#[tokio::test]
async fn lending_a_web_reads_its_own_environment_not_the_folder() {
    let h = harness(vec![]).await;
    let env = h.env.load();
    let snapshot = mirage_core::Snapshot::new(h.snapshots.path().join(env.web_name()));
    let world = std::sync::Arc::new(mirage_core::World::new(env, Tampered, snapshot, None));
    std::fs::write(h.env.path().join("environment.yaml"), "not: [valid").unwrap();
    assert!(h.gw.gateway().lend(h.env.path(), world, "turn", "run 1").is_ok());
}
