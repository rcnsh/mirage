//! The app's view driven headlessly from its scenes: no window, no engine.

use mirage_app::app::view;
use mirage_app::scenes::SCENES;
use mirage_app::state::{Screen, State};
use rune::{Env, Runtime};

const DT: f64 = 1.0 / 60.0;

fn scene(name: &str, dark: bool) -> Runtime<State> {
    scene_in(name, dark, (1280.0, 800.0), |_| {})
}

fn scene_with(name: &str, size: (f32, f32), edit: impl FnOnce(&mut State)) -> Runtime<State> {
    scene_in(name, false, size, edit)
}

/// A scene at `size`, changed by `edit` before its first frame (a change made after that, outside
/// an event, doesn't draw).
fn scene_in(name: &str, dark: bool, size: (f32, f32), edit: impl FnOnce(&mut State)) -> Runtime<State> {
    let mut s = State::new(None);
    let (_, seed) = SCENES.iter().find(|(n, _)| *n == name).expect("scene");
    seed(&mut s);
    edit(&mut s);
    let mut rt = Runtime::new(s, view, size, Env::new(dark, 1.0));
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
    rt.click("nav-connections");
    rt.frame(DT);
    assert_eq!(rt.state.screen, Screen::Connections);
    assert!(rt.find("connection-list").is_some());
    rt.click("nav-environments");
    rt.frame(DT);
    assert_eq!(rt.state.screen, Screen::Environments);
}

#[test]
fn a_connection_shows_its_setup_its_conversations_and_the_one_picked() {
    let mut rt = scene("connections", false);
    for key in ["environment-panel", "setup-text", "conversations-panel", "conversation-panel", "transcript", "web-log"] {
        assert!(rt.find(key).is_some(), "{key}");
    }
    // Picking the conversation again closes it.
    let id = rt.state.connections.conversation.clone().unwrap();
    rt.click(&format!("conversation-{id}"));
    rt.frame(DT);
    assert!(rt.state.connections.conversation.is_none());
    assert!(rt.find("conversation-panel").is_none());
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
fn a_failed_gateway_is_one_line_with_the_fix_behind_its_info_icon() {
    let mut s = State::new(None);
    let (_, seed) = SCENES.iter().find(|(n, _)| *n == "gateway-failed").expect("scene");
    seed(&mut s);
    s.gw_help_hover = false; // the scene shows the tip open
    let mut rt = Runtime::new(s, view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(DT);
    let texts = |rt: &Runtime<State>| rt.elements().iter().filter_map(|e| e.text.clone()).collect::<Vec<_>>();
    assert!(texts(&rt).iter().any(|t| t == "not running: port 8790 is in use"), "{:?}", texts(&rt));
    let tip_shown = |rt: &Runtime<State>| texts(rt).iter().any(|t| t.contains("Pick other ports in Settings"));
    assert!(!tip_shown(&rt), "the fix stays hidden until asked for");
    let (x, y) = rt.find("gw-help").expect("info icon");
    rt.pointer_move(x, y);
    for _ in 0..20 {
        rt.frame(DT);
    }
    assert!(tip_shown(&rt), "hovering shows it, with no system delay");
    rt.pointer_move(640.0, 600.0);
    for _ in 0..30 {
        rt.frame(DT);
    }
    assert!(!tip_shown(&rt), "leaving hides it");
    rt.click("gw-settings");
    rt.frame(DT);
    assert_eq!(rt.state.screen, Screen::Settings, "the bar links to Settings");
}

#[test]
fn a_running_gateway_shows_its_ports_and_no_fix() {
    let rt = scene("chat-fork", false);
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("running on :8790 · proxy :8791 · 1 rule armed")));
    assert!(rt.find("gw-help").is_none());
    assert!(rt.find("gw-resume").is_none());
}

#[test]
fn settings_apply_without_a_save_button_and_wait_for_a_valid_form() {
    let mut rt = scene("settings", false);
    for key in [
        "settings-on-close",
        "settings-dock",
        "settings-login",
        "settings-port",
        "settings-proxy-port",
        "settings-upstream-mode",
        "settings-start-on-open",
        "settings-anthropic-key",
        "settings-record",
        "settings-search",
        "settings-environments",
        "settings-snapshots",
        "settings-logs",
        "settings-judge",
        "settings-epochs",
        "settings-connections",
    ] {
        assert!(rt.find(key).is_some(), "{key}");
    }
    assert!(rt.find("settings-save").is_none() && rt.find("settings-revert").is_none());
    // Quitting takes text that hasn't sat its quiet ticks yet, if it makes sense.
    assert!(mirage_app::screens::settings::pending(&rt.state).is_none());
    rt.state.settings.port = rune::TextEdit::new("8792");
    assert_eq!(mirage_app::screens::settings::pending(&rt.state).map(|p| p.gateway.port), Some(8792));
    rt.state.settings.port = rune::TextEdit::new("8790");
    // A switch clicked mid-typing takes only itself: the half-typed port stays out.
    rt.state.settings.port = rune::TextEdit::new("87");
    rt.click("settings-dock");
    rt.frame(DT);
    assert!(rt.state.settings.want.general.dock_while_closed);
    assert_eq!(rt.state.settings.want.gateway.port, 8790);
    mirage_app::screens::settings::apply(&mut rt.state);
    assert_eq!(rt.state.settings.want.gateway.port, 87, "Return takes it");
    rt.state.settings.port = rune::TextEdit::new("8790");
    rt.click("settings-dock");
    rt.frame(DT);
    mirage_app::screens::settings::apply(&mut rt.state);
    assert!(!rt.state.settings.dirty());
    // A half-typed port says nothing until it has sat a tick, then says what's wrong.
    rt.state.settings.port = rune::TextEdit::new("87x");
    for _ in 0..3 {
        assert!(!mirage_app::screens::settings::settle(&mut rt.state));
        assert!(rt.state.settings.message.is_none());
    }
    assert!(mirage_app::screens::settings::settle(&mut rt.state));
    assert!(matches!(&rt.state.settings.message, Some(Err(e)) if e.contains("gateway port")));
    // Custom URL with its field still empty is unfinished, not wrong.
    rt.state.settings.port = rune::TextEdit::new("8790");
    mirage_app::screens::settings::apply(&mut rt.state);
    assert!(rt.state.settings.message.is_none());
    rt.click("settings-upstream-mode");
    rt.frame(DT);
    assert!(rt.state.settings.upstream_custom);
    assert!(rt.state.settings.message.is_none());
    // Leaving with no URL typed goes back to the saved upstream.
    rt.state.enter(mirage_app::state::Screen::About);
    assert!(!rt.state.settings.upstream_custom);
    rt.state.enter(mirage_app::state::Screen::Settings);
    rt.click("settings-upstream-mode");
    rt.frame(DT);
    // Without an engine nothing is in flight, so a later bad value still says why.
    rt.state.settings.upstream = rune::TextEdit::new("localhost:1");
    mirage_app::screens::settings::apply(&mut rt.state);
    assert!(!rt.state.settings.saving);
    assert!(matches!(rt.state.settings.message, Some(Err(_))));
}

#[test]
fn about_carries_the_brave_search_attribution() {
    let rt = scene("about", false);
    assert!(rt.find("brave-attribution").is_some());
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Search results by Brave Search API")));
}

#[test]
fn brave_search_asks_for_its_key_under_the_choice_and_stays_keyless_until_then() {
    let tall = (1280.0, 1600.0);
    let mut rt = scene_with("settings", tall, |_| {});
    // Keyless by default: no Brave key field, and the Keys group holds only Anthropic's.
    assert!(rt.find("settings-brave-key").is_none());
    assert!(rt.find("settings-anthropic-key").is_some());
    rt.click("settings-search");
    rt.frame(DT);
    let f = &rt.state.settings;
    assert!(f.brave);
    assert_eq!(f.want.web.search, mirage_core::SearchProvider::Brave, "the choice applies at once, like a switch");
    assert!(rt.find("settings-brave-key").is_some(), "the key field opens under the choice");
    assert!(rt.find("settings-brave-pending").is_some(), "and says search stays keyless until the key is saved");
    assert!(rt.find("settings-brave-get-key").is_some(), "with a link to get one");
    // With the key in, the warning goes.
    let rt = scene_with("settings-brave", tall, |s| s.settings.keys.brave = true);
    assert!(rt.find("settings-brave-key").is_some());
    assert!(rt.find("settings-brave-pending").is_none());
    assert!(rt.find("settings-brave-get-key").is_none(), "no need for the link once there's a key");
    // A key from the shell can't be removed here, and the screen says why.
    let rt = scene_with("settings-brave", tall, |s| s.settings.keys = mirage_app::screens::settings::KeyState { brave: true, brave_from_env: true, ..Default::default() });
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Set in your shell. Unset BRAVE_API_KEY to remove it.")));
}
