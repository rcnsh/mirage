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

fn right_click(rt: &mut Runtime<State>, key: &str) {
    let (x, y) = rt.find(key).expect(key);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    for _ in 0..30 {
        rt.frame(DT);
    }
}

#[test]
fn right_clicking_a_chat_opens_its_menu_and_rename_fills_in_the_title() {
    let mut rt = scene("chat-fork", false);
    right_click(&mut rt, "chat-row-77c0d1aa");
    assert_eq!(rt.state.chat.menu.as_ref().map(|(id, _)| id.as_str()), Some("77c0d1aa"));
    for item in ["open", "rename", "duplicate", "judge", "copy-id", "delete"] {
        assert!(rt.find(item).is_some(), "menu item {item}");
    }
    rt.click("rename");
    rt.frame(DT);
    assert!(rt.state.chat.menu.is_none(), "picking an item closes the menu");
    assert_eq!(rt.state.chat.renaming.as_deref(), Some("77c0d1aa"));
    assert_eq!(rt.state.chat.rename.text, "Is Harry Potter public domain now?");
    assert!(rt.find("rename-input").is_some());
    rt.click("rename-cancel");
    rt.frame(DT);
    assert!(rt.state.chat.renaming.is_none());
}

#[test]
fn delete_asks_first() {
    let mut rt = scene("chat-fork", false);
    right_click(&mut rt, "chat-row-77c0d1aa");
    rt.click("delete");
    rt.frame(DT);
    assert_eq!(rt.state.chat.deleting.as_deref(), Some("77c0d1aa"));
    assert!(rt.find("delete-confirm").is_some());
    rt.click("delete-cancel");
    rt.frame(DT);
    assert!(rt.state.chat.deleting.is_none());
    assert_eq!(rt.state.chat.list.len(), 3, "nothing deleted");
}

#[test]
fn a_down_daemon_is_one_line_with_the_fix_behind_its_info_icon() {
    use mirage_app::state::Conn;
    let why = "can't reach the daemon at http://127.0.0.1:8790: io: Connection refused (os error 61)";
    let mut s = State::new(None);
    s.conn = Conn::Down(why.into());
    s.notice = Some(format!("scenarios: {why}"));
    s.chat.list_error = Some(why.into());
    let mut rt = Runtime::new(s, view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(DT);
    let els = rt.elements();
    assert!(!els.iter().any(|e| e.text.as_deref().is_some_and(|t| t.contains("can't reach"))), "no raw error anywhere");
    assert!(els.iter().any(|e| e.text.as_deref() == Some("Not running")));
    let tip_shown = |rt: &Runtime<State>| rt.elements().iter().any(|e| e.text.as_deref().is_some_and(|t| t.contains("mirage serve")));
    assert!(!tip_shown(&rt), "the fix stays hidden until asked for");
    rt.click("conn-help");
    for _ in 0..20 {
        rt.frame(DT);
    }
    assert!(tip_shown(&rt), "a click opens it");
    rt.pointer_move(640.0, 600.0);
    for _ in 0..30 {
        rt.frame(DT);
    }
    assert!(tip_shown(&rt), "and keeps it open once the pointer leaves");
    rt.click("conn-help");
    rt.pointer_move(640.0, 600.0); // off the icon, as a person would after clicking
    for _ in 0..30 {
        rt.frame(DT);
    }
    assert!(!tip_shown(&rt), "a second click closes it");
    assert!(rt.find("notice-dismiss").is_none());
}
