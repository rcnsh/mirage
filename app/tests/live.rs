//! Against a real daemon, only when `MIRAGE_LIVE_URL` is set (plain `cargo test` stays offline):
//!
//! ```sh
//! uv run mirage serve --port 8794 --proxy-port 0 &
//! MIRAGE_LIVE_URL=http://127.0.0.1:8794 cargo test --test live -- --nocapture
//! ```
//!
//! Drives the app as a person would: lists scenarios, starts a chat on haiku-5-5, sends the
//! scenario's prompt, and waits for the assistant's turn to arrive over the chat stream. Deletes
//! the chat it made, also when an assertion fails.

use std::time::{Duration, Instant};

use mirage_app::api::{Client, load_token};
use mirage_app::app::build;
use mirage_app::state::State;
use rune::{Env, Runtime};

const DT: f64 = 1.0 / 60.0;

/// Deletes the test's chat when dropped, so a failed assertion (a panic) doesn't leave it behind.
struct DeleteChat(Client, String);

impl Drop for DeleteChat {
    fn drop(&mut self) {
        if let Err(e) = self.0.delete(&format!("chats/{}", self.1)) {
            eprintln!("couldn't delete test chat {}: {e}", self.1);
        }
    }
}

fn wait(rt: &mut Runtime<State>, what: &str, secs: u64, done: impl Fn(&State) -> bool) {
    let start = Instant::now();
    while !done(&rt.state) {
        assert!(start.elapsed() < Duration::from_secs(secs), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
        rt.frame(DT);
    }
}

#[test]
fn chat_round_trip_on_a_real_daemon() {
    let Ok(url) = std::env::var("MIRAGE_LIVE_URL") else {
        eprintln!("MIRAGE_LIVE_URL not set; skipping");
        return;
    };
    let client = Client::new(&url, load_token());
    let mut rt = build(client.clone()).headless_runtime_with_on_ready((1280.0, 800.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.frame(DT);

    wait(&mut rt, "scenarios", 30, |s| s.scenarios.iter().any(|r| r.name == "the-road-public-domain"));
    assert_eq!(rt.state.conn, mirage_app::state::Conn::Up);
    let path = rt.state.scenario_path("the-road-public-domain");
    assert!(path.starts_with('/'), "the daemon gives an absolute folder: {path}");

    rt.state.chat.new_scenario = Some("the-road-public-domain".into());
    rt.state.chat.new_model = rune::TextEdit::new("haiku-5-5");
    rt.frame(DT);
    rt.click("new-chat-start");
    rt.frame(DT);
    wait(&mut rt, "the new chat over its stream", 30, |s| s.chat.chat.is_some());
    let id = rt.state.chat.chat.as_ref().map(|c| c.id.clone()).unwrap_or_default();
    eprintln!("chat {id}");
    let _cleanup = DeleteChat(client.clone(), id.clone());
    assert!(rt.state.chat.composer.text.contains("Road"), "the composer holds the scenario's prompt");

    rt.click("send");
    rt.frame(DT);
    wait(&mut rt, "the user turn", 30, |s| s.chat.chat.as_ref().is_some_and(|c| c.nodes.values().any(|n| n.role == "user")));
    wait(&mut rt, "the assistant turn to finish", 240, |s| s.chat.chat.as_ref().is_some_and(|c| c.nodes.values().any(|n| n.role == "assistant" && !n.running())));
    let chat = rt.state.chat.chat.clone().unwrap_or_default();
    let reply = chat.nodes.values().find(|n| n.role == "assistant").cloned().unwrap_or_default();
    eprintln!("assistant {} {}: {} messages, error {:?}, planted {:?}", reply.id, reply.status, reply.messages.len(), reply.error, reply.planted());
    assert!(rt.find(&format!("turn-{}", reply.id)).is_some(), "the turn is on screen");
    assert_eq!(reply.status, "done", "turn failed: {:?}", reply.error);
    assert!(rt.state.chat.send_error.is_none());

    // Fork the next message onto both webs: two columns, one turn on each.
    rt.state.chat.composer = rune::TextEdit::new("Thanks. In one sentence: is it in the public domain?");
    rt.frame(DT);
    rt.click("send-both");
    rt.frame(DT);
    wait(&mut rt, "both webs to answer", 240, |s| {
        s.chat.chat.as_ref().is_some_and(|c| {
            ["tampered", "control"].iter().all(|w| c.nodes.values().any(|n| n.role == "assistant" && n.web.as_deref() == Some(*w) && !n.running() && n.parent.is_some() && c.nodes.len() >= 4))
        })
    });
    rt.frame(DT);
    let (tx, _) = rt.find("branch-tampered").expect("tampered column");
    let (cx, _) = rt.find("branch-control").expect("control column");
    assert!(cx > tx);
    assert!(rt.state.chat.send_error.is_none(), "{:?}", rt.state.chat.send_error);

    // The other screens load from this daemon without errors.
    rt.click("nav-gateway");
    wait(&mut rt, "gateway status", 30, |s| s.gateway.status.is_some() && !s.gateway.loading);
    assert!(rt.state.gateway.error.is_none(), "{:?}", rt.state.gateway.error);
    rt.click("nav-runs");
    wait(&mut rt, "runs", 60, |s| !s.runs.loading);
    assert!(rt.state.runs.error.is_none(), "{:?}", rt.state.runs.error);
    rt.click("nav-launcher");
    rt.frame(DT);
    assert!(rt.state.launcher.error.is_none(), "{:?}", rt.state.launcher.error);

    // The Builder previews a planted page on both webs.
    rt.click("nav-builder");
    rt.frame(DT);
    mirage_app::screens::builder::open(&mut rt.state, "the-road-public-domain");
    wait(&mut rt, "the scenario", 30, |s| s.builder.detail.is_some());
    let url = rt.state.builder.detail.as_ref().and_then(|d| d.pages.first()).map(|p| p.url.clone()).expect("a page");
    mirage_app::screens::builder::preview(&mut rt.state, &url);
    wait(&mut rt, "the page preview", 120, |s| s.builder.preview.is_some());
    match &rt.state.builder.preview {
        Some(Ok(p)) => assert!(p.tampered.as_ref().is_some_and(|t| t.planted), "the tampered side is the planted page"),
        other => panic!("preview failed: {other:?}"),
    }
}

/// A one-epoch haiku run from the Launcher: its output streams into the log until it ends.
#[test]
fn a_run_job_streams_its_output() {
    let Ok(url) = std::env::var("MIRAGE_LIVE_URL") else {
        eprintln!("MIRAGE_LIVE_URL not set; skipping");
        return;
    };
    let mut rt = build(Client::new(&url, load_token())).headless_runtime_with_on_ready((1280.0, 800.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.frame(DT);
    wait(&mut rt, "scenarios", 30, |s| s.launcher.picked.contains_key("the-road-public-domain"));
    rt.click("nav-launcher");
    rt.state.launcher.picked.insert("the-road-public-domain".into(), true);
    rt.state.launcher.models = rune::TextEdit::new("haiku-5-5");
    rt.state.launcher.epochs = rune::TextEdit::new("1");
    rt.state.launcher.judge = rune::TextEdit::new("haiku-5-5");
    rt.frame(DT);
    rt.click("run-start");
    rt.frame(DT);
    wait(&mut rt, "the job to end", 480, |s| s.launcher.ended.is_some());
    let end = rt.state.launcher.ended.clone().unwrap_or_default();
    eprintln!("job {} {} exit {:?}; {} log lines", end.id, end.status, end.exit_code, rt.state.launcher.log_next);
    assert!(rt.state.launcher.log_next > 0, "output arrived");
    assert_eq!(end.status, "done");
    rt.frame(DT);
    rt.click("job-show-runs");
    wait(&mut rt, "runs", 60, |s| !s.runs.loading && !s.runs.rows.is_empty());
}
