//! The app's motion on the runtime a real window gets. Rune lands a commit no input caused (an
//! engine result, a chat stream) at once unless it asks for motion, and `Runtime::new` in
//! `ui.rs` animates every commit, so these build the app itself and deliver changes the way
//! `AppHandle` does, with `Runtime::update`.

use mirage_app::app::build;
use mirage_app::model::Node;
use mirage_app::scenes::SCENES;
use mirage_app::screens::chat::apply_node;
use mirage_app::state::State;
use rune::{ElementInfo, Env, Runtime};
use serde_json::json;

const DT: f64 = 1.0 / 60.0;

fn app(scene: &str) -> Runtime<State> {
    let mut rt = build(None).headless_runtime((1280.0, 800.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let (_, seed) = SCENES.iter().find(|(n, _)| *n == scene).expect("scene");
    rt.update(|s, _| seed(s));
    rt.frame(DT);
    rt.settle_all();
    rt.frame(DT);
    rt
}

fn el(rt: &Runtime<State>, key: &str) -> ElementInfo {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting).unwrap_or_else(|| panic!("{key} isn't drawn"))
}

#[test]
fn a_notice_from_background_work_fades_in_and_the_screen_glides_down() {
    let mut rt = app("chat-empty");
    let top = el(&rt, "screen").rect[1];
    rt.update(|s, tx| s.show_notice(tx, "environments: something broke"));
    rt.frame(DT);
    let (screen, notice) = (el(&rt, "screen"), el(&rt, "notice"));
    assert!(screen.target[1] > top + 20.0, "the notice takes a row: {screen:?}");
    assert!(screen.rect[1] < screen.target[1] - 20.0, "the screen glides down rather than jumping: {:?} → {:?}", screen.rect, screen.target);
    assert!(notice.opacity < 0.5, "the notice fades in: {}", notice.opacity);
    rt.settle_all();
    rt.frame(DT);
    let screen = el(&rt, "screen");
    assert_eq!(screen.rect, screen.target, "and lands");
}

/// A node as the chat stream carries it (the chat file's JSON), read as the screen reads it.
fn node(v: serde_json::Value) -> Node {
    Node::try_from(serde_json::from_value::<mirage_chat::Node>(v).unwrap()).unwrap()
}

fn reply(text: &str) -> Node {
    node(json!({"id": "a1", "parent": "u1", "role": "assistant", "web": "tampered", "status": "running", "messages": [{"role": "assistant", "content": text}]}))
}

#[test]
fn a_new_turn_from_the_chat_stream_glides_open_and_a_running_one_grows() {
    let mut rt = app("chat-empty");
    let user = node(json!({"id": "u1", "role": "user", "status": "done", "children": ["a1"], "messages": [{"role": "user", "content": "Is it in the public domain?"}]}));
    rt.update(move |s, tx| apply_node(s, tx, user));
    rt.frame(DT);
    let turn = el(&rt, "turn-u1");
    assert!(turn.rect[3] < turn.target[3] / 2.0, "the sent message glides open: {:?} → {:?}", turn.rect, turn.target);
    rt.settle_all();
    rt.frame(DT);
    let turn = el(&rt, "turn-u1");
    assert_eq!(turn.rect, turn.target, "and lands");

    rt.update(|s, tx| apply_node(s, tx, reply("The")));
    rt.settle_all();
    rt.frame(DT);
    let long = "Lorem ipsum dolor sit amet, consectetur adipiscing elit. ".repeat(12);
    rt.update(move |s, tx| apply_node(s, tx, reply(&long)));
    rt.frame(DT);
    let turn = el(&rt, "turn-a1");
    assert!(turn.rect[3] < turn.target[3] - 20.0, "the reply grows with its text rather than jumping: {:?} → {:?}", turn.rect, turn.target);
}

#[test]
fn a_turn_that_ends_glides_to_its_final_height() {
    let mut rt = app("chat-empty");
    let user = node(json!({"id": "u1", "role": "user", "status": "done", "children": ["a1"], "messages": [{"role": "user", "content": "Is it in the public domain?"}]}));
    rt.update(move |s, tx| apply_node(s, tx, user));
    rt.update(|s, tx| apply_node(s, tx, reply("The answer.")));
    rt.settle_all();
    rt.frame(DT);
    let before = el(&rt, "turn-a1").rect[3];
    let done =
        node(json!({"id": "a1", "parent": "u1", "role": "assistant", "web": "tampered", "status": "done", "error": "the stream broke", "messages": [{"role": "assistant", "content": "The answer."}]}));
    rt.update(move |s, tx| apply_node(s, tx, done));
    rt.frame(DT);
    let turn = el(&rt, "turn-a1");
    assert!(turn.target[3] > before + 20.0, "the error box takes room: {before} → {:?}", turn.target);
    assert!(turn.rect[3] < turn.target[3] - 20.0, "the turn glides to it rather than jumping: {:?} → {:?}", turn.rect, turn.target);
}
