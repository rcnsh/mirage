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
fn right_clicking_a_connection_opens_its_menu() {
    let mut rt = scene("connections", false);
    right_click(&mut rt, "connection-terminal");
    assert_eq!(rt.state.connections.menu.as_ref().map(|(n, _)| n.as_str()), Some("terminal"));
    for item in ["connection-open", "copy-claude", "copy-shell", "copy-url", "copy-vars", "copy-name", "connection-remove-menu"] {
        assert!(rt.find(item).is_some(), "menu item {item}");
    }
    assert!(rt.find("connection-detach").is_none(), "nothing attached, nothing to detach");
    rt.click("connection-open");
    rt.frame(DT);
    assert!(rt.state.connections.menu.is_none(), "picking an item closes the menu");
    assert_eq!(rt.state.connections.selected.as_deref(), Some("terminal"));

    right_click(&mut rt, "connection-every-client");
    assert!(rt.find("connection-open").is_some());
    for item in ["copy-shell", "copy-name", "connection-remove-menu"] {
        assert!(rt.find(item).is_none(), "the default has no {item}");
    }
}

#[test]
fn each_client_gets_only_its_own_setup_and_the_status_says_it_connected() {
    let rt = scene("connections", false);
    assert!(rt.find("setup-text").is_some());
    assert!(rt.find("setup-vars").is_some(), "Claude Code also offers its variables for apps that launch it");
    assert!(rt.find("connection-status").is_some());
    for kind in 1..4 {
        let rt = scene_with("connections", (1280.0, 800.0), |s| s.connections.client_kind = kind);
        assert!(rt.find("setup-text").is_some(), "client {kind}");
        assert!(rt.find("setup-vars").is_none(), "client {kind} shows one thing to copy");
    }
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
fn about_names_the_search_in_use() {
    let shows = |rt: &Runtime<State>, name: &str| rt.elements().iter().any(|e| e.text.as_deref() == Some(name));
    let rt = scene("about", false);
    assert!(shows(&rt, "Yahoo"), "the default");
    let serper = |s: &mut State| s.settings.saved.web.search = mirage_core::SearchProvider::Serper;
    let rt = scene_with("about", (1280.0, 800.0), serper);
    assert!(shows(&rt, "Yahoo"), "Google is chosen but has no key, so Yahoo answers");
    let rt = scene_with("about", (1280.0, 800.0), |s| {
        serper(s);
        s.settings.keys.serper = true;
    });
    assert!(shows(&rt, "Google (via Serper)"));
    assert!(rt.find("brave-attribution").is_some(), "the Brave credit stays");
}

#[test]
fn brave_search_asks_for_its_key_under_the_choice_and_stays_keyless_until_then() {
    let tall = (1280.0, 1600.0);
    let mut rt = scene_with("settings", tall, |_| {});
    assert!(rt.find("settings-brave-key").is_none());
    assert!(rt.find("settings-anthropic-key").is_some());
    rt.click("settings-search/items/item1");
    rt.frame(DT);
    let f = &rt.state.settings;
    assert_eq!(f.search, mirage_core::SearchProvider::Brave);
    assert_eq!(f.want.web.search, mirage_core::SearchProvider::Brave, "the choice applies at once, like a switch");
    assert!(rt.find("settings-brave-key").is_some(), "the key field opens under the choice");
    assert!(rt.find("settings-brave-pending").is_some(), "and says search stays keyless until the key is saved");
    assert!(rt.find("settings-brave-get-key").is_some(), "with a link to get one");
    let rt = scene_with("settings-brave", tall, |s| s.settings.keys.brave = true);
    assert!(rt.find("settings-brave-key").is_some());
    assert!(rt.find("settings-brave-pending").is_none());
    assert!(rt.find("settings-brave-get-key").is_none(), "no need for the link once there's a key");
    let rt = scene_with("settings-brave", tall, |s| s.settings.keys = mirage_app::screens::settings::KeyState { brave: true, brave_from_env: true, ..Default::default() });
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Set in your shell. Unset BRAVE_API_KEY to remove it.")));
}

#[test]
fn google_via_serper_opens_its_own_key_under_the_list() {
    let tall = (1280.0, 1600.0);
    let mut rt = scene_with("settings", tall, |_| {});
    rt.click("settings-search/items/item2");
    rt.frame(DT);
    assert_eq!(rt.state.settings.want.web.search, mirage_core::SearchProvider::Serper);
    assert!(rt.find("settings-serper-key").is_some(), "Serper's key field opens");
    assert!(rt.find("settings-brave-key").is_none(), "not Brave's");
    assert!(rt.find("settings-serper-pending").is_some());
    assert!(rt.find("settings-serper-get-key").is_some());
    let rt = scene_with("settings", tall, |s| {
        s.settings.search = mirage_core::SearchProvider::Serper;
        s.settings.keys = mirage_app::screens::settings::KeyState { serper: true, serper_from_env: true, ..Default::default() };
    });
    assert!(rt.find("settings-serper-pending").is_none());
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Set in your shell. Unset SERPER_API_KEY to remove it.")));
}

#[test]
fn the_model_list_offers_a_custom_slug_and_keeps_it() {
    use rune::{Key, KeyEvent, Mods};
    let mut rt = scene("chat-models", false);
    assert!(rt.find("new-model-option-sonnet-5-5").is_some(), "the list holds the account's models");
    assert!(rt.find("new-model-option-opus-4-8").is_none(), "older models wait behind one row");
    rt.click("new-model-option-+older");
    rt.frame(DT);
    assert!(rt.find("new-model-option-opus-5").is_some(), "the row shows them in place, the list still open");
    rt.state.chat.models_older = false;
    rt.frame(DT);
    rt.click("new-model-option-+custom");
    rt.frame(DT);
    assert_eq!(rt.state.chat.new_model_custom.as_ref().map(|e| e.text.as_str()), Some("sonnet-5-5"), "the field starts from the picked model");
    rt.state.chat.new_model_custom = Some(rune::TextEdit::new(""));
    rt.frame(DT);
    rt.click("new-model");
    for ch in "claude-sonnet-5-5-preview".chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
        rt.frame(0.0);
    }
    assert_eq!(rt.state.chat.new_model_custom.as_ref().map(|e| e.text.as_str()), Some("claude-sonnet-5-5-preview"));
    rt.click("new-model-list");
    rt.frame(DT);
    assert!(rt.state.chat.new_model_custom.is_none());
    assert_eq!(rt.state.chat.new_model, "claude-sonnet-5-5-preview", "back on the list, the typed slug stays picked");
    assert!(rt.find("new-model-option-claude-sonnet-5-5-preview").is_none(), "the list is closed");
    rt.click("new-model-trigger");
    rt.frame(DT);
    assert!(rt.find("new-model-option-claude-sonnet-5-5-preview").is_some(), "a slug not in the list shows under Custom");
}

fn rect(rt: &Runtime<State>, key: &str) -> [f32; 4] {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key} isn't drawn")).rect
}

#[test]
fn every_list_is_as_wide_as_the_others() {
    for size in [(1280.0, 800.0), (900.0, 560.0)] {
        let widths: Vec<f32> = [("chat-fork", "chat-side"), ("environments", "environment-list"), ("connections", "connection-list")]
            .into_iter()
            .map(|(scene, list)| rect(&scene_with(scene, size, |_| {}), list)[2])
            .collect();
        assert!(widths.iter().all(|w| (w - widths[0]).abs() < 0.5), "{size:?}: {widths:?}");
    }
}

#[test]
fn at_the_smallest_window_the_list_narrows_and_the_chat_keeps_room() {
    let rt = scene_with("chat-fork", (900.0, 560.0), |_| {});
    let main = rect(&rt, "chat-main");
    assert!(main[2] >= 450.0, "the chat is {} wide", main[2]);
    let (header, judge) = (rect(&rt, "chat-header"), rect(&rt, "chat-judge"));
    assert!(judge[0] + judge[2] <= header[0] + header[2] + 0.5, "Judge stays inside the header");
    let rt = scene_with("environments", (900.0, 560.0), |_| {});
    let (scroll, open) = (rect(&rt, "environments-scroll"), rect(&rt, "browse-control"));
    assert!(open[0] + open[2] <= scroll[0] + scroll[2] + 0.5, "Open control stays on screen: {open:?} in {scroll:?}");
}

#[test]
fn new_in_each_list_opens_its_dialog() {
    for (name, new, field) in [("chat-fork", "chat-new", "new-chat-start"), ("environments", "environment-new", "new-environment-name"), ("connections", "connection-new", "new-connection-name")] {
        let mut rt = scene(name, false);
        assert!(rt.find(field).is_none(), "{name}: the form waits behind New");
        rt.click(new);
        for _ in 0..10 {
            rt.frame(DT);
        }
        assert!(rt.find(field).is_some(), "{name}: New opens the dialog with {field}");
    }
}
