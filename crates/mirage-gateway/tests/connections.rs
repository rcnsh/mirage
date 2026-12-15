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
    assert_eq!(rows[0]["saved"], false, "seen, never saved");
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
async fn a_persisting_gateway_keeps_connections_and_user_rules_across_a_restart() {
    let snapshots = snapshot_dir();
    let home = tempfile::tempdir().unwrap();
    let make = || {
        let mut c = GatewayConfig::new(TOKEN, home.path(), snapshots.path());
        c.persist = true;
        mirage_gateway::Gateway::new(&c).unwrap()
    };
    let gw = make();
    gw.add_connection("t3").unwrap();
    let rule = gw.arm(book(), Tampered, Some("t3"), None).unwrap();
    gw.arm(book(), Tampered, Some("turn"), Some("chat 1")).unwrap(); // mirage's own: not kept
    drop(gw);

    let again = make();
    assert_eq!(again.connections().iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["t3"]);
    assert_eq!(again.rules(), [rule]);
    again.disarm(None);
    assert!(make().rules().is_empty());
}

/// A copy of the book environment the test can edit.
fn editable(h: &Harness) -> std::path::PathBuf {
    let root = h.home.path().join("book");
    copy_dir(&book(), &root);
    root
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
    std::fs::write(&yaml, "id: book\nnow: 2026-12-15\n").unwrap();
    h.ask(&search_request(), on("c", "x")).await;
    let log = h.gw.web_log(Some("x"));
    assert_eq!(log.len(), 3);
    assert!(log[2].event.planted.is_empty(), "{:?}", log[2].event);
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
