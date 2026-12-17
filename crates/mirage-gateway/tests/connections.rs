//! Connections and conversations: one client launch (a connection) holds many conversations, each
//! armed by the connection's rule unless it has its own, each with its own web and log.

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
async fn a_conversations_own_rule_beats_its_connections_which_beats_everyones() {
    let h = harness(vec![]).await;
    let everyone = h.arm(Control, None);
    assert_eq!(h.gw.rule_for(&who("c", "x")).unwrap().id, everyone.id);
    let connection = h.arm(Tampered, Some("c"));
    assert_eq!(h.gw.rule_for(&who("c", "x")).unwrap().id, connection.id);
    assert_eq!(h.gw.rule_for(&who("c", "y")).unwrap().id, connection.id);
    let own = h.arm(Control, Some("x"));
    assert_eq!(h.gw.rule_for(&who("c", "x")).unwrap().id, own.id);
    assert_eq!(h.gw.rule_for(&who("c", "y")).unwrap().id, connection.id, "the other conversation keeps the connection's");
    assert_eq!(h.gw.rule_for(&who("d", "z")).unwrap().id, everyone.id);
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

    // y asked for the planted page; x asked for another one.
    assert_eq!(h.gw.proxy_who(Some("c"), PLANTED), who("c", "y"));
    assert_eq!(h.gw.proxy_who(Some("c"), &PLANTED.replace("https://", "http://")), who("c", "y"), "as Claude Code's cache keys it");
    assert_eq!(h.gw.proxy_who(Some("c"), "https://example.org/other"), who("c", "x"));
    // Nobody asked: two conversations can't be told apart, so it's the connection's.
    assert_eq!(h.gw.proxy_who(Some("c"), "https://example.org/nobody"), Who::connection(Some("c")));
    assert_eq!(h.gw.proxy_who(None, PLANTED), Who::default());

    // y is on the connection's tampered web, and gets the planted page.
    assert!(h.gw.proxy_answer(Some("c"), "GET", PLANTED).await.is_some());
    assert_eq!(h.gw.web_log(Some("y")).last().unwrap().event.planted, [PLANTED]);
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

#[tokio::test]
async fn two_conversations_on_one_web_fetching_one_url_each_get_one_fetch_in_order() {
    let h = harness(vec![fetch_reply(), fetch_reply()]).await;
    h.arm(Tampered, Some("c"));
    h.post(&webfetch_main(), on("c", "x")).await.text().await.unwrap();
    h.post(&webfetch_main(), on("c", "y")).await.text().await.unwrap();

    // Both read the connection's web: x asked first, so the first fetch is x's, the second y's.
    assert!(h.gw.proxy_answer(Some("c"), "GET", PLANTED).await.is_some());
    assert_eq!((h.gw.web_log(Some("x")).len(), h.gw.web_log(Some("y")).len()), (1, 0));
    assert!(h.gw.proxy_answer(Some("c"), "GET", PLANTED).await.is_some());
    assert_eq!((h.gw.web_log(Some("x")).len(), h.gw.web_log(Some("y")).len()), (1, 1));
    // A third fetch (a retry) goes with the latest call.
    assert_eq!(h.gw.proxy_who(Some("c"), PLANTED), who("c", "y"));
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

#[tokio::test]
async fn a_fetch_the_client_answered_from_its_cache_doesnt_hold_up_the_next() {
    let summary = json!({"messages": [{"role": "user", "content": [{"type": "text", "text": "\nWeb page content:\n---\nthe page from the client's cache\n---\n\nq\n\nProvide a concise response"}]}]});
    let h = harness(vec![fetch_reply(), raw(200, b"{}"), fetch_reply()]).await;
    h.arm(Tampered, Some("c"));
    h.arm(Control, Some("x"));
    // x's WebFetch came from Claude Code's cache: its summary arrives and no proxy fetch ever does.
    h.post(&webfetch_main(), on("c", "x")).await.text().await.unwrap();
    h.post(&summary, on("c", "x")).await.text().await.unwrap();
    h.post(&webfetch_main(), on("c", "y")).await.text().await.unwrap();

    // So y's fetch is y's alone, not one to fail as ambiguous.
    let reply = h.gw.proxy_answer(Some("c"), "GET", PLANTED).await.expect("y's planted page");
    assert_eq!(reply.status, 200);
    assert_eq!(h.gw.web_log(Some("y")).len(), 1);
}

#[tokio::test]
async fn a_connections_only_conversation_gets_its_proxy_fetches() {
    let h = harness(searched()).await;
    h.arm(Tampered, Some("c"));
    h.ask(&search_request(), on("c", "x")).await;
    assert_eq!(h.gw.proxy_who(Some("c"), "https://example.org/anything"), who("c", "x"));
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
    assert_eq!(h.gw.sessions().len(), 1, "other connections keep theirs");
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
    assert_eq!(again.rules(), [rule]);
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
async fn a_conversations_rule_stays_its_connections_across_a_restart() {
    let h = harness_with(searched(), |c| c.persist = true).await;
    h.ask(&search_request(), on("c", "x")).await;
    let rule = h.arm(Control, Some("x"));
    assert_eq!(rule.connection.as_deref(), Some("c"), "a conversation seen on c");
    let reopen = || {
        let mut c = GatewayConfig::new(TOKEN, h.home.path(), h.snapshots.path());
        c.persist = true;
        mirage_gateway::Gateway::new(&c).unwrap()
    };
    let again = reopen();
    assert_eq!(again.connections().iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["c"], "x is c's conversation, not a connection");
    assert!(again.under_test("c"), "x's rule still puts c under test before x is seen again");
    assert_eq!(again.rule_for(&who("c", "x")).unwrap().id, rule.id);
    assert_eq!(again.rule_for(&who("d", "x")), None, "only on its own connection");
    assert!(again.remove_connection("c"));
    assert!(again.rules().is_empty(), "removing c removes its conversation's rule, seen or not");
    assert!(reopen().rules().is_empty());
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

#[tokio::test]
async fn rules_saved_before_they_kept_their_connection_still_load() {
    let snapshots = snapshot_dir();
    let home = tempfile::tempdir().unwrap();
    let env = mirage_core::testing::recall();
    let old = json!({
        "connections": [{"name": "c", "created": 1.0}],
        "rules": [{"id": "r1", "environment": env.path(), "variant": "control", "session": "x", "owner": null}],
    });
    std::fs::write(home.path().join("gateway.json"), old.to_string()).unwrap();
    let mut config = GatewayConfig::new(TOKEN, home.path(), snapshots.path());
    config.persist = true;
    config.port = 0;
    config.proxy_port = None;
    let (upstream, url) = FakeUpstream::start(searched()).await;
    config.upstream = url;
    let gw = mirage_gateway::Gateway::start(config).await.unwrap();
    assert_eq!(gw.rules()[0].id, "r1");
    // Seen again on c: the rule learns its connection, and keeps it.
    let resp = test_client().post(format!("{}/v1/messages", gw.url())).json(&search_request()).headers(header_map(on("c", "x").unwrap())).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(upstream.requests().len(), 2);
    assert_eq!(gw.rules()[0].connection.as_deref(), Some("c"));
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(home.path().join("gateway.json")).unwrap()).unwrap();
    assert_eq!(saved["rules"][0]["connection"], "c");
    assert_eq!(gw.connections().iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["c"]);
    gw.shutdown().await;
}

fn header_map(pairs: Vec<(String, String)>) -> http::HeaderMap {
    pairs.into_iter().map(|(k, v)| (http::HeaderName::try_from(k).unwrap(), http::HeaderValue::try_from(v).unwrap())).collect()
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
    assert_eq!(empty.json::<Value>().await.unwrap(), json!({"error": "no control route GET /mirage/api/sessions//messages"}));
}

#[tokio::test]
async fn an_operator_reads_a_conversation_and_is_refused_from_inside_a_test() {
    let h = harness(searched()).await;
    h.arm(Tampered, Some("c"));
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
    h.gw.disarm(h.gw.rules().iter().find(|r| r.session.as_deref() == Some("c")).map(|r| r.id.as_str()));
    assert_eq!(from("c").send().await.unwrap().status(), 403, "one of its conversations is still under test");
}
