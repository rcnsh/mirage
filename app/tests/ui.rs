//! The app's view driven headlessly from its scenes: no window, no daemon.

use mirage_app::app::view;
use mirage_app::scenes::SCENES;
use mirage_app::state::{Screen, State};
use rune::{Env, Runtime};

const DT: f64 = 1.0 / 60.0;

fn scene(name: &str, dark: bool) -> Runtime<State> {
    let mut s = State::new(None);
    let (_, seed) = SCENES.iter().find(|(n, _)| *n == name).expect("scene");
    seed(&mut s);
    let mut rt = Runtime::new(s, view, (1280.0, 800.0), Env::new(dark, 1.0));
    rt.frame(0.0);
    rt.frame(DT);
    rt
}

#[test]
fn every_scene_renders_without_duplicate_keys() {
    for (name, _) in SCENES {
        for dark in [false, true] {
            let rt = scene(name, dark);
            assert!(rt.duplicate_keys().is_empty(), "{name}: duplicate keys {:?}", rt.duplicate_keys());
        }
    }
}

#[test]
fn a_forked_chat_shows_both_columns_side_by_side() {
    let rt = scene("chat-fork", false);
    let (tx, ty) = rt.find("branch-tampered").expect("tampered column");
    let (cx, cy) = rt.find("branch-control").expect("control column");
    assert!(cx > tx, "control column should be right of tampered");
    assert!((cy - ty).abs() < 1.0, "the columns should start at the same height");
}

#[test]
fn the_sibling_switcher_shows_the_other_re_run() {
    let mut rt = scene("chat-fork", false);
    assert!(rt.find("turn-t3b").is_some());
    assert!(rt.find("turn-t3").is_none());
    rt.click("switch-prev-t3b");
    rt.frame(DT);
    assert!(rt.find("turn-t3").is_some(), "‹ shows the first re-run");
    assert!(rt.find("turn-t3b").is_none());
}

#[test]
fn different_only_filters_runs_where_webs_agree() {
    let mut rt = scene("runs", false);
    assert_eq!(rt.state.runs.visible.len(), 5);
    rt.click("runs-different");
    rt.frame(DT);
    assert!(rt.state.runs.different_only);
    assert_eq!(rt.state.runs.visible.len(), 4, "the 0% vs 0% run drops out");
}

#[test]
fn the_sidebar_switches_screens() {
    let mut rt = scene("chat-fork", false);
    rt.click("nav-gateway");
    rt.frame(DT);
    assert_eq!(rt.state.screen, Screen::Gateway);
    assert!(rt.find("web-log").is_some());
}
