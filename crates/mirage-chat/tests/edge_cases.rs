//! Edge cases in the chat service: a turn that panics or prints bytes that aren't UTF-8, an export
//! of no named branches, and chat files with fields or number spellings this version didn't write.

mod common;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use common::{EchoEngine, recall, service};
use mirage_chat::{Chat, ChatStore, Engine, NewChat, OnMessage, Status, Turn, TurnContext, TurnError};
use serde_json::json;

/// An engine whose turn panics (a bug in an engine, the tools or the web code).
struct PanicEngine;

#[async_trait]
impl Engine for PanicEngine {
    async fn turn(&self, _ctx: TurnContext, _on_message: OnMessage<'_>) -> Result<Turn, TurnError> {
        panic!("boom")
    }
}

/// A panicking engine still ends its turn as an error, so `wait` returns and the branch can go on.
#[tokio::test]
async fn a_panicking_turn_still_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let env = recall();
    let svc = service(dir.path(), vec![("direct", Arc::new(PanicEngine) as Arc<dyn Engine>)]);
    let chat = svc.create(NewChat::new(env.path(), "haiku-5-5")).unwrap();
    let reply = svc.send(&chat.id, &[None], "hi", None).unwrap()[1].clone();
    let waited = tokio::time::timeout(Duration::from_secs(3), svc.wait(&chat.id)).await;
    let node = svc.chat(&chat.id).unwrap().nodes[&reply.id].clone();
    assert!(waited.is_ok(), "wait() still blocked after 3s; node status {:?}, is_running {}", node.status, svc.is_running(&reply.id));
    assert_eq!(node.status, Status::Error);
}

/// `leaves: []` names no branch, so it exports every branch, as no list does.
#[tokio::test]
async fn export_with_empty_leaves_exports_every_branch() {
    let dir = tempfile::tempdir().unwrap();
    let env = recall();
    let engine = Arc::new(EchoEngine::default());
    let svc = service(dir.path(), vec![("echo", engine as Arc<dyn Engine>)]);
    let chat = svc.create(NewChat::new(env.path(), "haiku-5-5").engine("echo")).unwrap();
    svc.send(&chat.id, &[None], "hi", Some(&["tampered".to_owned(), "control".to_owned()])).unwrap();
    svc.wait(&chat.id).await.unwrap();
    let exported = svc.export(&chat.id, &dir.path().join("logs"), None, Some(&[])).await;
    let exported = exported.expect("an empty leaves list exports every branch");
    assert_eq!(exported.log.samples.unwrap().len(), 2);
}

/// A node field this version doesn't know survives a save, so a newer version's file isn't
/// quietly cut down.
#[tokio::test]
async fn unknown_node_fields_are_not_silently_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let env = recall();
    let engine = Arc::new(EchoEngine::default());
    let svc = service(dir.path(), vec![("echo", engine as Arc<dyn Engine>)]);
    let chat = svc.create(NewChat::new(env.path(), "haiku-5-5").engine("echo")).unwrap();
    svc.send(&chat.id, &[None], "hi", None).unwrap();
    svc.wait(&chat.id).await.unwrap();
    drop(svc);
    let path = ChatStore::new(dir.path().join("chats")).path(&chat.id).unwrap();
    let mut data: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    for node in data["nodes"].as_object_mut().unwrap().values_mut() {
        node["pinned"] = json!(true); // a field a newer version added
    }
    std::fs::write(&path, data.to_string()).unwrap();
    let svc = service(dir.path(), vec![]);
    svc.rename(&chat.id, "renamed").unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains("\"pinned\": true"), "loaded, then saved without the newer field: {saved}");
}

/// Floats Python spells `1e-05` / `1e+16` keep their bytes through a load and save.
#[test]
fn python_float_spelling_survives_a_round_trip() {
    // json.dumps({"x": [1e-05, 1e16]}, ensure_ascii=False) in Python:
    let python = r#"{"id": "0a1b2c3d", "scenario": "/s", "model": "m", "engine": "direct", "system": "", "title": "", "web": "tampered", "nodes": {"u0000001": {"id": "u0000001", "parent": null, "role": "user", "messages": [], "web": null, "engine": null, "model": null, "status": "done", "error": null, "stop_reason": null, "events": [], "meta": {"x": [1e-05, 1e+16]}, "children": [], "created": 1765843201.25}}, "created": 1765843200.5, "updated": 1765843260.5}"#;
    let chat = Chat::from_json_text(python).unwrap();
    // The one key renamed since: `scenario` loads, and saves as `environment`.
    assert_eq!(chat.to_json_text(), python.replace(r#""scenario""#, r#""environment""#));
}

/// A line of claude's output that isn't UTF-8 is set aside, as the Python's `json.loads` of the
/// bytes did, and the turn goes on.
#[tokio::test]
#[cfg(unix)] // the fake claude is a shell script
async fn a_non_utf8_stdout_line_does_not_fail_the_turn() {
    use mirage_chat::ClaudeCodeEngine;
    use mirage_gateway::{Gateway, GatewayConfig};
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let env = recall();
    let mut config = GatewayConfig::new("t", dir.path().join("home"), dir.path().join("snap"));
    config.port = 0;
    config.proxy_port = Some(0);
    let handle = Gateway::start(config).await.unwrap();
    let events = [
        json!({"type": "system", "subtype": "init", "session_id": "S"}),
        json!({"type": "assistant", "message": {"id": "m1", "model": "claude-haiku-5-5", "content": [{"type": "text", "text": "ok"}]}}),
        json!({"type": "result", "subtype": "success", "is_error": false, "stop_reason": "end_turn", "session_id": "S"}),
    ];
    std::fs::write(dir.path().join("events.jsonl"), events.iter().map(|e| format!("{e}\n")).collect::<String>()).unwrap();
    let claude = dir.path().join("claude");
    std::fs::write(&claude, format!("#!/bin/sh\ncat > /dev/null\nprintf 'warn \\377\\n'\ncat '{}'\n", dir.path().join("events.jsonl").display())).unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    let shell = std::collections::HashMap::from([("PATH".to_owned(), std::env::var("PATH").unwrap()), ("HOME".to_owned(), dir.path().display().to_string())]);
    let engine = ClaudeCodeEngine::new(handle.gateway(), handle.url(), dir.path().join("work"), dir.path().join("cas")).with_claude(claude.display().to_string()).with_env(shell);
    let svc = service(dir.path(), vec![("claude-code", Arc::new(engine) as Arc<dyn Engine>)]);
    let chat = svc.create(NewChat::new(env.path(), "haiku-5-5").engine("claude-code")).unwrap();
    let reply = svc.send(&chat.id, &[None], "hi", None).unwrap()[1].clone();
    svc.wait(&chat.id).await.unwrap();
    let node = svc.chat(&chat.id).unwrap().nodes[&reply.id].clone();
    assert_eq!(node.status, Status::Done, "{:?}", node.error);
}
