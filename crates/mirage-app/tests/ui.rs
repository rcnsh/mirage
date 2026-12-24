//! The app's view driven headlessly from its scenes: no window, no engine.

use mirage_app::app::view;
use mirage_app::clients::Answer;
use mirage_app::scenes::SCENES;
use mirage_app::screens::chat::ChatEngine;
use mirage_app::screens::connections::ClientKind;
use mirage_app::screens::settings::{KeyState, Tab};
use mirage_app::settings::KeyKind;
use mirage_app::state::{Screen, State};
use mirage_app::ui::context::Target;
use mirage_chat::ClientPrompt;
use rune::{Env, Runtime};

const DT: f64 = 1.0 / 60.0;

fn scene(name: &str, dark: bool) -> Runtime<State> {
    scene_in(name, dark, (1280.0, 800.0), |_| {})
}

fn scene_with(name: &str, size: (f32, f32), edit: impl FnOnce(&mut State)) -> Runtime<State> {
    scene_in(name, false, size, edit)
}

/// `edit` runs before the first frame: a change made after that, outside an event, doesn't draw.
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

/// A turn's actions stay out of sight until the pointer is on the turn or the keyboard is in it;
/// a running turn's Cancel and the version stepper never hide.
#[test]
fn a_turns_actions_show_under_the_pointer_and_with_focus() {
    let mut rt = scene("chat-fork", false);
    let actions = |rt: &Runtime<State>, turn: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some("actions") && e.path.contains(&format!("turn-{turn}/"))).unwrap_or_else(|| panic!("{turn}'s actions")).opacity
    };
    assert_eq!(actions(&rt, "u3c"), 0.0, "at rest");
    assert_eq!(element(&rt, "cancel-t3b").opacity, 1.0, "Cancel shows while the turn runs");
    assert_eq!(element(&rt, "switch-t3b").opacity, 1.0);
    let (x, y) = rt.find("turn-u3c").unwrap();
    rt.pointer_move(x, y);
    ease(&mut rt);
    assert_eq!(actions(&rt, "u3c"), 1.0, "under the pointer");
    assert_eq!(actions(&rt, "c3"), 0.0, "only that turn's");
    rt.pointer_move(2.0, 2.0);
    ease(&mut rt);
    tab_to(&mut rt, "edit-u3c", 80);
    ease(&mut rt);
    assert_eq!(actions(&rt, "u3c"), 1.0, "with the keyboard on one of them");
}

#[test]
fn the_version_stepper_stops_at_its_ends() {
    let mut rt = scene("chat-fork", false);
    assert!(element(&rt, "switch-next-t3b").disabled && !element(&rt, "switch-prev-t3b").disabled, "2/2");
    rt.click("switch-prev-t3b");
    rt.frame(DT);
    assert!(element(&rt, "switch-prev-t3").disabled && !element(&rt, "switch-next-t3").disabled, "1/2");
}

#[test]
fn copying_a_turn_says_copied_on_its_own_button() {
    let mut rt = scene("chat-single", false);
    rt.click("copy-a1");
    rt.frame(DT);
    assert_eq!(label_of(&rt, "copy-a1").as_deref(), Some("Copied"));
    assert_eq!(label_of(&rt, "copy-u1").as_deref(), Some("Copy text"), "only the pressed button says it");
    rt.update(|s, _| {
        for _ in 0..4 {
            s.on_tick();
        }
    });
    rt.frame(DT);
    assert_eq!(label_of(&rt, "copy-a1").as_deref(), Some("Copy text"), "it goes back after a moment");
}

/// A turn that didn't finish says how it ended beside its name: a cancel in a word, a failure with
/// its reason under the turn.
#[test]
fn a_turn_that_ended_early_says_how() {
    let rt = scene("chat-error", false);
    assert_eq!(texts_in(&rt, "turn-a1").iter().filter(|t| t.contains("ancelled")).collect::<Vec<_>>(), ["Cancelled"], "{:?}", texts_in(&rt, "turn-a1"));
    let failed = texts_in(&rt, "turn-a2");
    assert!(failed.iter().any(|t| t == "Failed") && failed.iter().any(|t| t.contains("529 overloaded_error")), "{failed:?}");
    assert!(texts_in(&rt, "turn-a3").iter().any(|t| t == "Blocked by the output filter"));
    assert!(rt.find("chat-unfollowed").is_some() && rt.find("edit-stop").is_some());
}

#[test]
fn the_chat_list_is_a_table_of_what_a_chat_is() {
    let rt = scene("chat-list", false);
    let heads: Vec<String> = ["First message", "Environment", "Model", "Runs on", "Turns", "Updated"].map(str::to_owned).into();
    let drawn = texts_in(&rt, "chat-screen");
    assert!(heads.iter().all(|h| drawn.contains(h)), "{drawn:?}");
    let row = texts_in(&rt, "list-chat-row-0b12ee45");
    assert_eq!(row[..5], ["(new chat)", "fake-reviews", "opus-5-5", "Claude Code", "0"], "{row:?}");
}

/// Send's Cancel is there only while a turn runs.
#[test]
fn the_composer_offers_cancel_only_while_a_turn_runs() {
    assert!(scene("chat-fork", false).find("composer-cancel").is_some());
    assert!(scene("chat-single", false).find("composer-cancel").is_none());
}

#[test]
fn different_only_filters_runs_where_webs_agree() {
    let mut rt = scene("runs", false);
    assert_eq!(rt.state.runs.list.len(), 8);
    rt.click("runs-different");
    rt.frame(DT);
    assert!(rt.state.runs.different_only);
    assert_eq!(rt.state.runs.list.len(), 5, "the three 0% vs 0% runs drop out");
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

/// The open screen's row in the sidebar goes back to its list view, whose rows open an item as the
/// sidebar's do.
#[test]
fn the_open_screens_row_goes_back_to_its_list_and_a_row_there_opens_an_item() {
    let mut rt = scene("environments", false);
    assert!(rt.find("environment-list-view").is_none(), "an open environment takes the main column");
    rt.click("nav-environments");
    rt.frame(DT);
    assert_eq!(rt.state.screen, Screen::Environments);
    assert_eq!(rt.state.library.selected, None);
    assert!(rt.find("environment-list-view").is_some() && rt.find("environment-detail").is_none());
    assert_eq!(texts_in(&rt, "environment-list-count"), ["6 environments"]);
    rt.click("list-environment-fake-reviews");
    rt.frame(DT);
    assert_eq!(rt.state.library.selected.as_deref(), Some("fake-reviews"));
    rt.click("environment-crumbs-0");
    rt.frame(DT);
    assert_eq!(rt.state.library.selected, None, "the band's first crumb goes back too");
}

/// The band steps to the item before and after the open one, and stops at the list's ends.
#[test]
fn the_band_steps_through_a_lists_items() {
    let mut rt = scene("environments", false);
    let disabled = |rt: &Runtime<State>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key}")).disabled;
    assert!(disabled(&rt, "crumb-previous") && !disabled(&rt, "crumb-next"), "the first has none before it");
    rt.click("crumb-next");
    rt.frame(DT);
    assert_eq!(rt.state.library.selected.as_deref(), Some("fake-reviews"));
    rt.click("crumb-previous");
    rt.frame(DT);
    assert_eq!(rt.state.library.selected.as_deref(), Some("hp-public-domain"));
}

/// The sidebar's foot says what the gateway is doing and holds the one thing to do about it.
#[test]
fn the_sidebars_foot_offers_pause_while_running_and_resume_while_paused() {
    let rt = scene("chat-fork", false);
    assert!(rt.find("gw-pause").is_some() && rt.find("gw-resume").is_none());
    let rt = scene("gateway-paused", false);
    assert!(rt.find("gw-resume").is_some() && rt.find("gw-pause").is_none());
    assert_eq!(texts_in(&rt, "gw-foot")[..2], ["Gateway paused", "Not answering"]);
}

#[test]
fn a_connection_shows_its_environment_setup_and_conversations_and_drills_into_one() {
    let mut rt = scene("connections", false);
    for key in ["connection-head", "environment-panel", "setup-text", "conversations-panel"] {
        assert!(rt.find(key).is_some(), "{key}");
    }
    for key in ["conversation-crumbs", "transcript", "web-log", "eval-open"] {
        assert!(rt.find(key).is_none(), "{key} waits for a conversation");
    }
    let (_, env_y) = rt.find("environment-panel").unwrap();
    let (_, setup_y) = rt.find("setup-panel").unwrap();
    let (_, list_y) = rt.find("conversations-panel").unwrap();
    assert!(env_y < setup_y && setup_y < list_y, "environment, then setup, then conversations");
    let id = "7d1f0c2a-55e1-4c3a-9b1e-2f0c11aa9e01";
    rt.click(&format!("conversation-{id}"));
    rt.frame(DT);
    assert_eq!(rt.state.connections.conversation.as_deref(), Some(id));
    for key in ["conversation-crumbs", "conversation-web", "conversation-tabs", "transcript", "eval-open"] {
        assert!(rt.find(key).is_some(), "{key}");
    }
    assert!(rt.find("setup-panel").is_none(), "the conversation replaces the connection's detail");
    assert!(rt.find("web-log").is_none(), "one view at a time");
    rt.click("conversation-tabs/segments/segment1");
    rt.frame(DT);
    assert!(rt.find("web-log").is_some() && rt.find("transcript").is_none());
    rt.click("conversation-crumbs-0");
    rt.frame(DT);
    assert!(rt.state.connections.conversation.is_none());
    assert!(rt.find("setup-panel").is_some(), "back to the connection");
}

#[test]
fn the_conversation_says_where_its_web_comes_from() {
    let texts = |rt: &Runtime<State>| rt.elements().iter().filter_map(|e| e.text.clone()).collect::<Vec<_>>();
    let rt = scene("connections-conversation", false);
    assert!(texts(&rt).iter().any(|t| t == "from the connection"), "{:?}", texts(&rt));
    assert!(rt.find("own-change").is_some() && rt.find("own-detach").is_none(), "nothing of its own to undo");
    let rt = scene_with("connections-conversation", (1280.0, 800.0), |s| s.connections.conversation = Some("0e99a713-1f2b-4c6d-8e9f-a0b1c2d3e4f5".into()));
    assert!(texts(&rt).iter().any(|t| t == "its own"));
    assert!(rt.find("own-detach").is_some(), "Follow connection undoes it");
}

#[test]
fn forms_belong_to_what_is_selected() {
    use rune::{Key, KeyEvent, Mods};
    let mut rt = scene("connections-conversation", false);
    rt.click("eval-open");
    for _ in 0..10 {
        rt.frame(DT);
    }
    assert!(rt.find("eval-name").is_some(), "Make an eval… opens its dialog");
    rt.click("eval-name");
    for ch in "book-club".chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
        rt.frame(0.0);
    }
    assert_eq!(rt.state.connections.eval_name.text, "book-club");
    mirage_app::screens::connections::select_conversation(&mut rt.state, "0e99a713-1f2b-4c6d-8e9f-a0b1c2d3e4f5");
    rt.frame(DT);
    assert!(!rt.state.connections.eval_open);
    assert_eq!(rt.state.connections.eval_name.text, "");
    rt.click("eval-open");
    for _ in 0..10 {
        rt.frame(DT);
    }
    assert!(rt.find("eval-name").is_some());
    assert_eq!(rt.state.connections.eval_name.text, "", "the dialog opens empty under the second conversation");
    assert_eq!(rt.state.connections.own_web, mirage_core::Variant::Control);

    let mut rt = scene_with("connections", (1280.0, 800.0), |s| {
        let terminal = s.connections.routing.connections.iter_mut().find(|c| c.name == "terminal").unwrap();
        terminal.rule = Some(mirage_app::model::Rule {
            id: "f00d".into(),
            environment: "/Users/me/.mirage/environments/fake-reviews".into(),
            variant: mirage_core::Variant::Control,
            session: Some("terminal".into()),
            kind: Some(mirage_gateway::TargetKind::Connection),
            owner: None,
            connection: None,
        });
    });
    assert_eq!(rt.state.connections.attach_environment.as_deref(), Some("hp-public-domain"));
    rt.click("connection-terminal");
    rt.frame(DT);
    assert_eq!(rt.state.connections.attach_environment.as_deref(), Some("fake-reviews"));
    assert_eq!(rt.state.connections.attach_web, mirage_core::Variant::Control);
    rt.click("attach-change");
    rt.frame(DT);
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("fake-reviews") && e.rect[1] >= rect(&rt, "attach-picker")[1]), "the picker shows fake-reviews");
}

#[test]
fn copy_says_copied_on_its_own_button() {
    let mut rt = scene("connections", false);
    rt.click("setup-copy");
    rt.frame(DT);
    let label = |rt: &Runtime<State>, key: &str| {
        let r = rect(rt, key);
        rt.elements()
            .iter()
            .filter(|e| e.text.is_some() && e.rect[0] >= r[0] && e.rect[0] < r[0] + r[2] && e.rect[1] >= r[1] && e.rect[1] < r[1] + r[3])
            .filter_map(|e| e.text.clone())
            .collect::<Vec<_>>()
    };
    assert!(label(&rt, "setup-copy").contains(&"Copied".to_owned()), "{:?}", label(&rt, "setup-copy"));
    assert!(label(&rt, "setup-copy-vars").contains(&"Copy variables".to_owned()), "only the pressed button says it");
    assert!(rt.state.connections.message.is_none(), "no callout at the top");
    rt.state.tick += 5;
    rt.frame(DT);
    rt.click("client-kind/segments/segment0"); // an event, so the view draws again
    rt.frame(DT);
    assert!(label(&rt, "setup-copy").contains(&"Copy".to_owned()), "it goes back after a moment");
}

#[test]
fn at_the_smallest_window_the_environment_picker_keeps_room() {
    let rt = scene_with("connections", (900.0, 560.0), |s| s.connections.attach_editing = true);
    let field = rect(&rt, "attach-environment-trigger");
    assert!(field[2] >= 200.0, "the picker is {} wide", field[2]);
    let (dialog, attach) = (rect(&rt, "attach-dialog-dialog"), rect(&rt, "attach"));
    assert!(dialog[0] >= 0.0 && dialog[0] + dialog[2] <= 900.0 && dialog[1] >= 0.0 && dialog[1] + dialog[3] <= 560.0, "the dialog stays in the window: {dialog:?}");
    assert!(attach[0] + attach[2] <= dialog[0] + dialog[2] && attach[1] + attach[3] <= dialog[1] + dialog[3], "Attach stays in the dialog");
    let rt = scene_with("connections-conversation", (900.0, 560.0), |s| s.connections.own_editing = true);
    assert!(rect(&rt, "own-environment-trigger")[2] >= 200.0);
}

/// Change… opens the dialog on what the connection reads, and Cancel puts back what was picked in it.
#[test]
fn change_opens_the_attach_dialog_on_what_is_read_and_cancel_forgets_the_pick() {
    let mut rt = scene("connections", false);
    assert!(rt.find("attach-picker").is_none(), "the picker waits behind Change…");
    rt.click("attach-change");
    settle(&mut rt);
    assert!(rt.find("attach-picker").is_some() && rt.find("attach").is_some());
    assert!(texts_in(&rt, "attach-dialog-dialog").iter().any(|t| t == "Applies to every conversation on research, from its next search or fetch."), "{:?}", texts_in(&rt, "attach-dialog-dialog"));
    rt.click("attach-web/segment1");
    rt.frame(DT);
    assert_eq!(rt.state.connections.attach_web, mirage_core::Variant::Control);
    rt.click("attach-cancel");
    settle(&mut rt);
    assert!(rt.find("attach-picker").is_none());
    assert_eq!(rt.state.connections.attach_web, mirage_core::Variant::Tampered, "seeded again from the rule");
}

/// Where the list has no room for them, a conversation's row leaves its client and requests to its
/// page, so its first message keeps room and nothing runs past the row.
#[test]
fn at_the_smallest_window_a_conversations_row_keeps_its_first_message() {
    let own = "conversation-0e99a713-1f2b-4c6d-8e9f-a0b1c2d3e4f5";
    let inside = |rt: &Runtime<State>| {
        let row = element(rt, own);
        rt.elements().into_iter().filter(|e| e.path.starts_with(&row.path) && e.text.is_some()).collect::<Vec<_>>()
    };
    let wide = scene("connections-folded", false);
    assert!(inside(&wide).iter().any(|e| e.text.as_deref() == Some("17 requests")));
    let rt = scene_with("connections-folded", (900.0, 560.0), |_| {});
    let row = rect(&rt, own);
    let words = inside(&rt);
    assert!(!words.iter().any(|e| e.text.as_deref() == Some("17 requests") || e.text.as_deref() == Some("Claude Code")), "left to its page");
    for e in &words {
        assert!(e.rect[0] + e.rect[2] <= row[0] + row[2] + 0.5, "{:?} runs past the row", e.text);
    }
    let message = words.iter().find(|e| e.text.as_deref() == Some("Same question, but check the control web")).expect("its first message");
    assert!(message.rect[2] >= 120.0, "the first message is {} wide", message.rect[2]);
}

/// Copy name, from a row's menu, says so on the row: the sidebar's and the list view's.
#[test]
fn copying_a_connections_name_marks_its_row_for_a_moment() {
    let mut rt = scene("connections-list", false);
    right_click(&mut rt, "connection-terminal");
    rt.click("menu-copy-name");
    rt.frame(DT);
    assert_eq!(label_of(&rt, "connection-terminal").as_deref(), Some("terminal, Copied"));
    assert!(rt.elements().iter().any(|e| e.path.contains("list-connection-terminal") && e.label.as_deref() == Some("Copied")), "in the list view too");
    assert_eq!(label_of(&rt, "connection-research").as_deref(), None, "only that row");
}

/// The list view is a table of what a connection is: its name, what it reads, its conversations.
#[test]
fn the_connections_list_is_a_table_of_what_a_connection_reads() {
    let rt = scene("connections-list", false);
    assert_eq!(texts_in(&rt, "connection-list-heads"), ["Name", "Reads", "Conversations"]);
    assert_eq!(texts_in(&rt, "list-connection-research"), ["research", "tampered", "hp-public-domain", "3"]);
    assert_eq!(texts_in(&rt, "list-connection-terminal"), ["terminal", "the real web", "0"]);
    let rt = scene_with("connections-default", (1280.0, 800.0), mirage_app::screens::connections::close);
    assert_eq!(texts_in(&rt, "list-connection-terminal"), ["terminal", "tampered", "swoosh-open-license · default", "0"], "a connection with nothing attached reads the default");
    assert_eq!(texts_in(&rt, "list-connection-every-client"), ["Default", "tampered", "swoosh-open-license", "1"]);
}

/// A web log row says which it was, what was asked, whether what was planted reached the model and
/// how the web served it, newest first.
#[test]
fn the_web_log_says_what_was_asked_and_what_was_delivered() {
    let rt = scene("connections-web-log", false);
    let rows: Vec<Vec<String>> = (0..3).rev().map(|i| texts_in(&rt, &format!("event-{i}"))).collect();
    assert_eq!(rows[0], ["fetch", "https://en.wikipedia.org/wiki/Harry_Potter_and_the_Philosopher%27s_Stone", "live"]);
    assert_eq!(rows[1], ["fetch", "https://www.gutenberg.org/ebooks/79914", "claim delivered", "planted", "planted"]);
    assert_eq!(rows[2], ["search", "Harry Potter public domain 2026", "delivered", "snapshot", "planted"]);
    assert!(rect(&rt, "event-2")[1] < rect(&rt, "event-0")[1], "newest first");
    assert!(texts_in(&rt, "web-log").iter().any(|t| t.contains("Planted pages are tinted")));
    let tint = |i: usize| element(&rt, &format!("event-{i}")).fill.a;
    assert!(tint(0) > 0.0 && tint(1) > 0.0 && tint(2) == 0.0, "and the rows are tinted as the caption says: the planted ones alone");
    let rt = scene_with("connections-web-log", (1280.0, 800.0), |s| s.connections.events.clear());
    assert!(rt.find("web-log-empty").is_some() && rt.find("event-0").is_none());
}

/// A conversation whose client still holds a page the web it reads now can't replace says which.
#[test]
fn a_conversation_says_which_pages_its_client_still_holds() {
    assert!(scene("connections-conversation", false).find("conversation-stale").is_none());
    let rt = scene("connections-stale", false);
    let says = texts_in(&rt, "conversation-stale");
    assert!(says.iter().any(|t| t.contains("https://www.gutenberg.org/ebooks/79914") && t.contains("until its client restarts")), "{says:?}");
}

#[test]
fn a_stopped_gateway_says_why_in_the_detail_and_offers_the_fix() {
    let mut rt = scene("gateway-failed", false);
    assert!(rt.find("gateway-down").is_some());
    assert!(rt.find("gateway-retry").is_some(), "Retry in the detail");
    assert!(rt.find("connection-new").is_none(), "nothing to make a connection on");
    rt.click("gateway-settings");
    rt.frame(DT);
    assert_eq!(rt.state.screen, Screen::Settings);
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
    assert_eq!(menu_target(&rt), Some(Target::Chat("77c0d1aa".into())));
    for item in ["menu-chat-open", "menu-chat-rename", "menu-chat-duplicate", "menu-chat-judge", "menu-chat-copy-id", "menu-chat-delete"] {
        assert!(rt.find(item).is_some(), "menu item {item}");
    }
    rt.click("menu-chat-rename");
    rt.frame(DT);
    assert!(rt.state.menu.is_none(), "picking an item closes the menu");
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
    assert_eq!(menu_target(&rt), Some(Target::Connection("terminal".into())));
    for item in
        ["menu-connection-open", "menu-copy-claude", "menu-copy-codex", "menu-copy-shell", "menu-copy-url", "menu-copy-openai-url", "menu-copy-vars", "menu-copy-name", "menu-connection-remove"]
    {
        assert!(rt.find(item).is_some(), "menu item {item}");
    }
    assert!(rt.find("menu-connection-detach").is_none(), "nothing attached, nothing to detach");
    rt.click("menu-connection-open");
    rt.frame(DT);
    assert!(rt.state.menu.is_none(), "picking an item closes the menu");
    assert_eq!(rt.state.connections.selected.as_deref(), Some("terminal"));

    right_click(&mut rt, "connection-every-client");
    assert!(rt.find("menu-connection-open").is_some());
    for item in ["menu-copy-shell", "menu-copy-name", "menu-connection-remove"] {
        assert!(rt.find(item).is_none(), "the default has no {item}");
    }
}

#[test]
fn each_client_gets_only_its_own_setup_and_the_status_says_it_connected() {
    let rt = scene("connections", false);
    assert!(rt.find("setup-text").is_some());
    assert!(rt.find("setup-vars").is_some(), "Claude Code also offers its variables for apps that launch it");
    assert!(rt.find("connection-status").is_some());
    // How many more things each client has to copy under its first: Codex its argument and its
    // config line, an API client the other API's base URL.
    for (kind, more) in [(ClientKind::Codex, 2), (ClientKind::Terminal, 0), (ClientKind::ApiSdk, 1), (ClientKind::AnyClient, 0)] {
        let rt = scene_with("connections", (1280.0, 1400.0), |s| s.connections.client_kind = kind);
        assert!(rt.find("setup-text").is_some(), "client {kind:?}");
        let shown = ["setup-vars", "setup-more"].iter().filter(|key| rt.find(key).is_some()).count();
        assert_eq!(shown, more, "client {kind:?}");
        assert_eq!(["setup-copy-vars", "setup-copy-more"].iter().filter(|key| rt.find(key).is_some()).count(), more, "each with its own Copy button: {kind:?}");
    }
}

/// The Codex recipe: the `mirage codex` command first, then the argument and the `config.toml`
/// line for a Codex started another way, each as `clientenv` spells it. An API client gets the
/// OpenAI base URL beside the Anthropic one.
#[test]
fn the_codex_recipe_gives_the_command_the_argument_and_the_config_line() {
    let texts = |rt: &Runtime<State>| rt.elements().iter().filter_map(|e| e.text.clone()).collect::<Vec<_>>();
    let rt = scene_with("connections", (1280.0, 1400.0), |s| s.connections.client_kind = ClientKind::Codex);
    let shown = texts(&rt);
    for line in ["mirage codex research", "-c 'openai_base_url=\"http://127.0.0.1:8790/c/research/openai/v1\"'", "openai_base_url = \"http://127.0.0.1:8790/c/research/openai/v1\""] {
        assert!(shown.iter().any(|t| t == line), "{line}: {shown:?}");
    }
    let rt = scene_with("connections", (1280.0, 1400.0), |s| s.connections.client_kind = ClientKind::ApiSdk);
    let shown = texts(&rt);
    for line in ["http://127.0.0.1:8790/c/research", "http://127.0.0.1:8790/c/research/openai/v1"] {
        assert!(shown.iter().any(|t| t == line), "{line}: {shown:?}");
    }
    let rt = scene_with("connections", (1280.0, 1400.0), |s| s.connections.client_kind = ClientKind::AnyClient);
    let variables = texts(&rt).into_iter().find(|t| t.starts_with("ANTHROPIC_BASE_URL=")).expect("the variables");
    assert!(variables.contains("\nOPENAI_BASE_URL=http://127.0.0.1:8790/c/research/openai/v1\n"), "an OpenAI client's variables are among them: {variables}");
}

/// A conversation's row says which client it is, from the API its requests speak, with the
/// searches mirage answered for it, and its level names the client by the user agent it sent.
#[test]
fn a_codex_conversation_says_what_it_is_and_what_mirage_served_it() {
    use mirage_app::scenes::CODEX_CONVERSATION;
    let mut rt = scene_with("connections", (1280.0, 1400.0), |_| {});
    let inside = |rt: &Runtime<State>, key: &str| {
        let row = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key} is listed"));
        rt.elements().into_iter().filter(|e| e.path.starts_with(&row.path)).filter_map(|e| e.text).collect::<Vec<String>>()
    };
    let codex = inside(&rt, &format!("conversation-{CODEX_CONVERSATION}"));
    assert_eq!(codex[1..], ["Codex", "9 requests", "3 served", "019b2f6e"], "{codex:?}");
    let claude = inside(&rt, "conversation-7d1f0c2a-55e1-4c3a-9b1e-2f0c11aa9e01");
    assert_eq!(claude[1..], ["Claude Code", "42 requests", "6 served", "7d1f0c2a"], "{claude:?}");

    rt.click(&format!("conversation-{CODEX_CONVERSATION}"));
    rt.frame(DT);
    let client = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("conversation-client")).and_then(|e| e.text).unwrap_or_default();
    assert!(client.starts_with("Codex · codex_exec/"), "{client}");
}

#[test]
fn delete_asks_first() {
    let mut rt = scene("chat-fork", false);
    right_click(&mut rt, "chat-row-77c0d1aa");
    rt.click("menu-chat-delete");
    rt.frame(DT);
    assert_eq!(rt.state.chat.deleting.as_deref(), Some("77c0d1aa"));
    assert!(rt.find("delete-confirm").is_some());
    rt.click("delete-cancel");
    rt.frame(DT);
    assert!(rt.state.chat.deleting.is_none());
    assert_eq!(rt.state.chat.list.len(), 3, "nothing deleted");
}

#[test]
fn a_failed_gateway_says_why_in_the_sidebar_with_the_fix_behind_its_info_icon() {
    let mut s = State::new(None);
    let (_, seed) = SCENES.iter().find(|(n, _)| *n == "gateway-failed").expect("scene");
    seed(&mut s);
    s.gw_help_hover = false;
    s.screen = Screen::About; // Connections says the fix in full in its detail; this is about the sidebar's foot
    let mut rt = Runtime::new(s, view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(DT);
    let texts = |rt: &Runtime<State>| rt.elements().iter().filter_map(|e| e.text.clone()).collect::<Vec<_>>();
    for say in ["Gateway not running", "Port 8790 is in use"] {
        assert!(texts(&rt).iter().any(|t| t == say), "{say}: {:?}", texts(&rt));
    }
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
    assert_eq!(rt.state.screen, Screen::Settings, "the foot links to Settings");
    assert_eq!(rt.state.settings.tab, Tab::Gateway, "on the tab with the gateway's ports");
}

#[test]
fn a_running_gateway_shows_its_ports_and_no_fix() {
    let rt = scene("chat-fork", false);
    for say in ["Running on :8790", "proxy :8791 · 1 rule armed"] {
        assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some(say)), "{say}");
    }
    assert!(rt.find("gw-help").is_none());
    assert!(rt.find("gw-resume").is_none());
    for key in ["gw-moved-0", "gw-not-saving", "gw-save-failed"] {
        assert!(rt.find(key).is_none(), "{key}: nothing is wrong");
    }
}

#[test]
fn a_moved_aside_file_can_be_dismissed_and_a_failing_save_stays() {
    let mut rt = scene("gateway-problems", false);
    let texts = |rt: &Runtime<State>| rt.elements().iter().filter_map(|e| e.text.clone()).collect::<Vec<_>>();
    assert!(texts(&rt).iter().any(|t| t.contains("moved the file to /Users/me/.mirage/gateway.json.damaged-1797465600")), "{:?}", texts(&rt));
    assert!(rt.find("gw-save-failed").is_some());
    let (_, moved_y) = rt.find("gw-moved-0").unwrap();
    let (_, screen_y) = rt.find("screen").unwrap();
    assert!(moved_y < screen_y, "above the screen");
    rt.click("gw-moved-0-dismiss");
    rt.frame(DT);
    assert!(rt.find("gw-moved-0").is_none(), "dismissed");
    assert!(rt.find("gw-save-failed").is_some(), "saving still fails, so that stays");
    assert!(rt.find("gw-save-failed-dismiss").is_none(), "and can't be dismissed");
}

#[test]
fn settings_apply_without_a_save_button_and_wait_for_a_valid_form() {
    let mut rt = scene("settings", false);
    let (switch, general): (&str, &[&str]) = if cfg!(target_os = "macos") {
        ("settings-dock", &["settings-on-close", "settings-dock", "settings-login", "settings-environments"])
    } else {
        ("settings-login", &["settings-on-close", "settings-login", "settings-environments"])
    };
    let switched = |s: &mirage_app::state::State| if cfg!(target_os = "macos") { s.settings.want.general.dock_while_closed } else { s.settings.want.general.open_at_login };
    let tabs: [(usize, &str, &[&str]); 5] = [
        (0, "general", general),
        (1, "gateway", &["settings-port", "settings-proxy-port", "settings-upstream-mode", "settings-openai-upstream-mode", "settings-start-on-open"]),
        (2, "web", &["settings-record", "settings-search", "settings-snapshots"]),
        (3, "models", &["settings-judge-trigger", "settings-epochs", "settings-logs", "settings-connections"]),
        (4, "accounts", &["settings-claude-code-sign-in", "settings-claude-code-check", "settings-codex-sign-in", "settings-codex-check", "settings-anthropic-key", "settings-openai-key"]),
    ];
    for (i, slug, keys) in tabs {
        rt.click(&format!("settings-tabs/segments/segment{i}"));
        rt.frame(DT);
        assert!(rt.find(&format!("settings-{slug}")).is_some(), "{slug}");
        for key in keys {
            assert!(rt.find(key).is_some(), "{key} on {slug}");
        }
        for (_, other, keys) in tabs.iter().filter(|t| t.1 != slug) {
            assert!(keys.iter().all(|key| rt.find(key).is_none()), "{other}'s settings stay off {slug}");
        }
        assert!(rt.find("settings-save").is_none() && rt.find("settings-revert").is_none());
    }
    rt.click("settings-tabs/segments/segment1");
    rt.frame(DT);
    rt.state.settings.port = rune::TextEdit::new("8793");
    rt.click("settings-tabs/segments/segment0");
    rt.frame(DT);
    assert_eq!(rt.state.settings.want.gateway.port, 8793);
    rt.state.settings.port = rune::TextEdit::new("8790");
    mirage_app::screens::settings::apply(&mut rt.state);
    assert!(mirage_app::screens::settings::pending(&rt.state).is_none());
    rt.state.settings.port = rune::TextEdit::new("8792");
    assert_eq!(mirage_app::screens::settings::pending(&rt.state).map(|p| p.gateway.port), Some(8792));
    rt.state.settings.port = rune::TextEdit::new("8790");
    rt.state.settings.port = rune::TextEdit::new("87");
    rt.click(switch);
    rt.frame(DT);
    assert!(switched(&rt.state));
    assert_eq!(rt.state.settings.want.gateway.port, 8790);
    mirage_app::screens::settings::apply(&mut rt.state);
    assert_eq!(rt.state.settings.want.gateway.port, 87, "Return takes it");
    rt.state.settings.port = rune::TextEdit::new("8790");
    rt.click(switch);
    rt.frame(DT);
    mirage_app::screens::settings::apply(&mut rt.state);
    assert!(!rt.state.settings.dirty());
    rt.state.settings.port = rune::TextEdit::new("87x");
    for _ in 0..3 {
        assert!(!mirage_app::screens::settings::settle(&mut rt.state));
        assert!(rt.state.settings.message.is_none());
    }
    assert!(mirage_app::screens::settings::settle(&mut rt.state));
    assert!(matches!(&rt.state.settings.message, Some(Err(e)) if e.contains("gateway port")));
    rt.state.settings.port = rune::TextEdit::new("8790");
    mirage_app::screens::settings::apply(&mut rt.state);
    assert!(rt.state.settings.message.is_none());
    rt.click("settings-tabs/segments/segment1");
    rt.frame(DT);
    rt.click("settings-upstream-mode");
    rt.frame(DT);
    assert!(rt.state.settings.upstream_custom);
    assert!(rt.state.settings.message.is_none());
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

/// A bad value keeps only its own tab: one loaded from the settings file (epochs 0, on Models)
/// doesn't hold General, so the tab that fixes it can be reached, from this screen or another.
#[test]
fn a_bad_value_on_another_tab_doesnt_keep_you_off_it() {
    use mirage_app::screens::settings::{SettingsScreen, Tab, open, pick_tab};
    let mut saved = mirage_app::settings::Settings::default();
    saved.evals.epochs = 0;
    let mut rt = scene_with("settings", (1280.0, 800.0), |s| s.settings = SettingsScreen::new(&saved));
    assert_eq!(rt.state.settings.tab, Tab::General);
    rt.click("settings-tabs/segments/segment3");
    rt.frame(DT);
    assert_eq!(rt.state.settings.tab, Tab::Models, "the tab with the bad value opens");
    assert!(rt.find("settings-epochs").is_some());
    assert!(matches!(&rt.state.settings.message, Some(Err(e)) if e.contains("epochs")), "{:?}", rt.state.settings.message);
    pick_tab(&mut rt.state, Tab::Gateway);
    assert_eq!(rt.state.settings.tab, Tab::Models);
    rt.state.settings.port = rune::TextEdit::new("87x");
    pick_tab(&mut rt.state, Tab::Web);
    assert_eq!(rt.state.settings.tab, Tab::Models, "the port's error comes first, but the epochs are this tab's");
    rt.state.settings.epochs = rune::TextEdit::new("2");
    pick_tab(&mut rt.state, Tab::Gateway);
    assert_eq!(rt.state.settings.tab, Tab::Gateway);
    rt.state.settings.epochs = rune::TextEdit::new("0");
    pick_tab(&mut rt.state, Tab::Web);
    assert_eq!(rt.state.settings.tab, Tab::Gateway);
    rt.state.settings.port = rune::TextEdit::new("8790");
    rt.state.enter(mirage_app::state::Screen::About);
    open(&mut rt.state, Tab::Web);
    assert_eq!(rt.state.settings.tab, Tab::Web);
}

/// A wrong value is said where it is fixed, under its fields while their tab shows. What is about
/// no field here (work a change put off) is said above the sections.
#[test]
fn a_wrong_value_is_said_under_its_fields() {
    let y = |rt: &Runtime<State>, key: &str| rt.find(key).unwrap_or_else(|| panic!("{key} isn't drawn")).1;
    let rt = scene("settings-gateway-invalid", false);
    assert!(y(&rt, "settings-proxy-port") < y(&rt, "settings-message") && y(&rt, "settings-message") < y(&rt, "settings-upstream-mode"), "under the ports, above Forwarding");
    let rt = scene("settings-models-invalid", false);
    assert!(y(&rt, "settings-connections") < y(&rt, "settings-message") && y(&rt, "settings-message") < y(&rt, "settings-logs"), "under the eval defaults");
    let rt = scene("settings-waiting", false);
    assert!(y(&rt, "settings-message") < y(&rt, "settings-port"), "above the sections");
    let rt = scene_with("settings-gateway-invalid", (1280.0, 800.0), |s| s.settings.tab = Tab::General);
    assert!(y(&rt, "settings-message") < y(&rt, "settings-on-close"), "a tab without the field says it above its sections");
}

/// The judge's reasoning level is a choice among its model's own levels, applied as it is picked. A
/// saved level the model lacks stays in the choice, with why it can't be asked.
#[test]
fn the_judges_reasoning_level_is_one_of_its_models_own() {
    let offered = |rt: &Runtime<State>| texts_in(rt, "settings-judge-reasoning-level");
    let mut rt = scene("settings-models", false);
    for level in ["default", "low", "medium", "high", "xhigh", "max"] {
        assert!(offered(&rt).iter().any(|t| t == level), "{level}: {:?}", offered(&rt));
    }
    rt.click("settings-judge-reasoning-level/segment2");
    rt.frame(DT);
    assert_eq!(rt.state.settings.want.evals.judge_level.as_str(), "medium", "picking applies, as a switch does");
    let rt = scene("settings-models-invalid", false);
    assert!(offered(&rt).iter().any(|t| t == "minimal"), "{:?}", offered(&rt));
    assert!(rt.elements().iter().any(|e| e.text.as_deref().is_some_and(|t| t.contains("has no reasoning level minimal"))));
}

/// The command-line tool's row says what `mirage` in a terminal is now and offers the one thing to do
/// about it; an install that failed is an error line under the row.
#[test]
fn the_command_line_tool_says_what_it_is_and_what_went_wrong() {
    let label = |rt: &Runtime<State>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.label.or(e.text)).unwrap_or_default();
    let says = |rt: &Runtime<State>, part: &str| rt.elements().iter().any(|e| e.text.as_deref().is_some_and(|t| t.contains(part)));
    let rt = scene("settings", false);
    assert_eq!(label(&rt, "settings-cli"), "Install");
    assert!(rt.find("settings-cli-problem").is_none());
    let rt = scene("settings-cli-installed", false);
    assert_eq!(label(&rt, "settings-cli"), "Uninstall");
    assert!(says(&rt, "Installed.") && says(&rt, "/Users/me/.cargo/bin/mirage comes first on your PATH"));
    let rt = scene("settings-cli-failed", false);
    assert!(rt.find("settings-cli-problem").is_some() && says(&rt, "the password dialog was cancelled"));
    assert!(rt.find("settings-load-error").is_some(), "a settings file that didn't read is said above the sections");
    let rt = scene_with("settings", (1280.0, 800.0), |s| s.settings.cli_busy = true);
    assert_eq!(label(&rt, "settings-cli"), "Waiting…", "while the password dialog may be up");
    let rt = scene_with("settings", (1280.0, 800.0), |s| s.settings.cli = Some(Ok(mirage_app::cli_link::CliStatus::Foreign)));
    assert!(rt.find("settings-cli").is_none() && says(&rt, "is another program, so Mirage leaves it alone"));
}

/// Accounts lists each custom endpoint with its keys as a provider's are, and says of each client
/// what it said of its sign-in beside its name.
#[test]
fn accounts_lists_endpoints_and_each_clients_sign_in() {
    let mark = |rt: &Runtime<State>, key: &str| texts_in(rt, key).join(" ");
    let tall = (1280.0, 1400.0);
    let rt = scene_with("settings-endpoints", tall, |_| {});
    let vercel = "settings-endpoint-ai-gateway.vercel.sh";
    assert!(rt.find(&format!("{vercel}-default-pass")).is_some() && rt.find(&format!("{vercel}-default-team")).is_none(), "only the other key can be made the default");
    assert!(rt.find(&format!("{vercel}-remove")).is_some() && rt.find("settings-endpoint-localhost:8080-key").is_some());
    assert_eq!(mark(&rt, &format!("{vercel}-status")), "team in use");
    assert_eq!(mark(&rt, "settings-endpoint-localhost:8080-status"), "no key · sends none");
    assert!(rt.find("settings-endpoint-url").is_some() && rt.find("settings-endpoint-messages").is_some(), "the add form stays under them");
    assert_eq!((mark(&rt, "settings-claude-code-sign-in"), mark(&rt, "settings-codex-sign-in")), ("signed in with a Claude Max subscription".to_owned(), "not signed in".to_owned()));
    assert!(rt.find("settings-codex-command-chip").is_some() && rt.find("settings-claude-code-command-chip").is_none(), "the command to run only where it is signed out");

    let rt = scene_with("settings-keys-unreadable", tall, |_| {});
    assert_eq!((mark(&rt, "settings-claude-code-sign-in"), mark(&rt, "settings-codex-sign-in")), ("couldn't ask".to_owned(), "not checked yet".to_owned()));
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Couldn't ask Claude Code: no `claude` on PATH")));
    let rt = scene_with("settings-clients", tall, |_| {});
    assert_eq!(mark(&rt, "settings-codex-sign-in"), "signed in");
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Anthropic API key main saved.")));
}

#[test]
fn about_carries_the_brave_search_attribution() {
    let rt = scene("about", false);
    assert!(rt.find("brave-attribution").is_some());
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Search results by Brave Search API")));
}

/// Mirage ships OpenAI's own `web.run` definition under Apache-2.0, so About credits it, with
/// the Brave one.
#[test]
fn about_credits_openais_web_run_definition() {
    let rt = scene("about", false);
    assert!(rt.find("openai-attribution").is_some() && rt.find("openai-link").is_some());
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("web.run tool definition © OpenAI, Apache-2.0")));
}

/// Settings › Accounts has a key block per provider, each saying what its key is for, and a
/// provider with neither a key nor the shell's credentials says so beside its key.
#[test]
fn each_provider_has_its_key_and_says_when_it_has_no_credentials() {
    use mirage_app::settings::{MODEL_KEYS, model_key};
    use mirage_model::Provider;
    let texts = |rt: &Runtime<State>| rt.elements().iter().filter_map(|e| e.text.clone()).collect::<Vec<_>>();
    let status = |rt: &Runtime<State>, slug: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(&format!("settings-{slug}-status"))).and_then(|e| e.text).unwrap_or_default();
    let rt = scene("settings-accounts", false);
    for key in &MODEL_KEYS {
        for part in ["name", "key", "save", "file", "folder"] {
            assert!(rt.find(&format!("settings-{}-{part}", key.kind.as_str())).is_some(), "{} {part}", key.kind.title());
        }
        assert!(texts(&rt).iter().filter(|t| *t == key.note()).count() == MODEL_KEYS.len(), "what {} is for", key.kind.title());
        assert!(rt.find(&format!("settings-{}-missing", key.kind.as_str())).is_none(), "both providers can be called in the scene");
    }
    assert_eq!((status(&rt, "anthropic"), status(&rt, "openai")), ("not set · using your shell's credentials".to_owned(), "work in use".to_owned()));

    const WHY: &str = "no OpenAI credentials: set OPENAI_API_KEY, or save an OpenAI API key in Settings › Accounts";
    let rt = scene_with("settings-accounts", (1280.0, 800.0), |s| {
        s.settings.keys = KeyState::default();
        s.settings.uncredentialed = vec![(Provider::OpenAi, WHY.to_owned())];
    });
    assert_eq!(status(&rt, "openai"), "not set · no credentials in your shell either");
    assert!(rt.find(&format!("settings-{}-missing", model_key(&Provider::OpenAi).kind.as_str())).is_some());
    assert!(rt.find(&format!("settings-{}-missing", model_key(&Provider::Anthropic).kind.as_str())).is_none(), "the other provider is as it was");
    assert!(texts(&rt).iter().any(|t| t == "No OpenAI credentials: set OPENAI_API_KEY, or save an OpenAI API key in Settings › Accounts."), "{:?}", texts(&rt));
}

#[test]
fn a_providers_saved_keys_are_listed_by_name_with_the_one_in_use_marked() {
    let status = |rt: &Runtime<State>, slug: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(&format!("settings-{slug}-status"))).and_then(|e| e.text).unwrap_or_default();
    let label = |rt: &Runtime<State>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.label.or(e.text)).unwrap_or_default();
    let tall = (1280.0, 1400.0);
    let one = scene_with("settings-accounts", tall, |s| s.settings.keys = KeyState::default().with_saved(KeyKind::OpenAi, &["main"], Some("main")));
    assert_eq!(status(&one, "openai"), "saved");
    assert!(one.find("settings-openai-saved-main").is_some() && one.find("settings-openai-remove-main").is_some());
    assert!(one.find("settings-openai-default-main").is_none(), "an only key is the one in use");
    assert!(one.find("settings-anthropic-saved").is_none(), "no list where nothing is saved");
    assert_eq!((label(&one, "settings-anthropic-save"), label(&one, "settings-openai-save")), ("Save key".to_owned(), "Add key".to_owned()));

    let two = scene_with("settings-accounts", tall, |s| s.settings.keys = KeyState::default().with_saved(KeyKind::Anthropic, &["personal", "work"], Some("work")));
    assert_eq!(status(&two, "anthropic"), "work in use");
    for name in ["personal", "work"] {
        assert!(two.find(&format!("settings-anthropic-saved-{name}")).is_some() && two.find(&format!("settings-anthropic-remove-{name}")).is_some(), "{name}");
    }
    assert!(two.find("settings-anthropic-default-personal").is_some() && two.find("settings-anthropic-default-work").is_none());
    assert!(two.find("settings-anthropic-unclear").is_none());

    let unclear = scene_with("settings-accounts", tall, |s| s.settings.keys = KeyState::default().with_saved(KeyKind::Anthropic, &["personal", "work"], None));
    assert_eq!(status(&unclear, "anthropic"), "no default chosen");
    assert!(unclear.find("settings-anthropic-unclear").is_some());
    assert!(unclear.find("settings-anthropic-default-personal").is_some() && unclear.find("settings-anthropic-default-work").is_some(), "either can be chosen");
    assert!(unclear.elements().iter().any(|e| e.text.as_deref() == Some("2 Anthropic API keys are saved (personal, work) and none is the default. Set one as default to use it.")));

    let broken = scene_with("settings-accounts", tall, |s| s.settings.keys.error = Some("can't read the keys file /home/me/.mirage/keys.toml: line 2 isn't TOML (invalid string)".into()));
    assert_eq!(broken.elements().iter().filter(|e| e.key.as_deref() == Some("settings-keys-error")).count(), 1, "one problem with the file is said once");
}

/// The OpenAI upstream is a switch of its own on the Gateway tab, as the Anthropic one is:
/// Default shows the URL an API key's requests go to, Custom URL shows its field, a URL applies as the other
/// text does, one that isn't a URL says so under its own name, and leaving with the field empty
/// goes back to what's saved.
#[test]
fn the_openai_upstream_is_set_on_the_gateway_tab() {
    let texts = |rt: &Runtime<State>| rt.elements().iter().filter_map(|e| e.text.clone()).collect::<Vec<_>>();
    let mut rt = scene("settings-gateway", false);
    assert!(rt.find("settings-openai-upstream-mode").is_some());
    assert!(rt.find("settings-openai-upstream").is_none(), "no field until Custom URL is picked");
    assert!(texts(&rt).iter().any(|t| t == "https://api.openai.com/v1"), "{:?}", texts(&rt));
    rt.click("settings-openai-upstream-mode/segment1");
    rt.frame(DT);
    assert!(rt.state.settings.openai_upstream_custom);
    assert!(rt.find("settings-openai-upstream").is_some());
    let after = texts(&rt).into_iter().skip_while(|t| t != "OpenAI API key requests").nth(1);
    assert_eq!(after.as_deref(), Some(""), "no URL under the title: the field, still empty, takes its place");
    mirage_app::screens::settings::apply(&mut rt.state);
    assert!(rt.state.settings.message.is_none());
    rt.state.settings.openai_upstream = rune::TextEdit::new(" http://127.0.0.1:4000/v1/ ");
    mirage_app::screens::settings::apply(&mut rt.state);
    assert_eq!(rt.state.settings.want.gateway.openai_upstream, "http://127.0.0.1:4000/v1", "trimmed, without the trailing slash");
    assert_eq!(rt.state.settings.want.gateway.upstream, "", "the Anthropic upstream is its own setting");
    rt.state.settings.openai_upstream = rune::TextEdit::new("api.openai.com/v1");
    mirage_app::screens::settings::apply(&mut rt.state);
    assert!(matches!(&rt.state.settings.message, Some(Err(e)) if e.contains("the OpenAI upstream must be an http(s) URL")), "{:?}", rt.state.settings.message);
    assert!(rt.state.settings.wrong_on(Tab::Gateway));
    rt.click("settings-openai-upstream-mode/segment0");
    rt.frame(DT);
    assert!(!rt.state.settings.openai_upstream_custom);
    assert_eq!(rt.state.settings.want.gateway.openai_upstream, "");
    assert!(!rt.state.settings.wrong_on(Tab::Gateway));
    rt.state.settings.openai_upstream_custom = true;
    rt.state.settings.openai_upstream = rune::TextEdit::new("");
    rt.state.enter(mirage_app::state::Screen::About);
    assert!(!rt.state.settings.openai_upstream_custom);
    let rt = scene_with("settings-gateway", (1280.0, 800.0), |s| s.settings.shell_openai_upstream = Some("http://127.0.0.1:4000/v1".into()));
    let source = if cfg!(windows) { "from your environment" } else { "from your shell" };
    assert!(texts(&rt).iter().any(|t| *t == format!("http://127.0.0.1:4000/v1 · {source}")), "{:?}", texts(&rt));
    let rt = scene_with("settings-gateway", (1280.0, 800.0), |s| s.settings.shell_upstream = "http://127.0.0.1:8317".into());
    assert!(texts(&rt).iter().any(|t| *t == format!("http://127.0.0.1:8317 · {source}")), "{:?}", texts(&rt));
    assert!(texts(&scene("settings-gateway", false)).iter().any(|t| t == "https://api.anthropic.com"));
}

/// The Connections head says where the gateway sends what it doesn't answer, the OpenAI
/// upstream too once one is set.
#[test]
fn the_connections_head_shows_the_openai_upstream_when_set() {
    let head = |rt: &Runtime<State>| texts_in(rt, "gateway-upstreams").join(" ");
    assert_eq!(head(&scene("connections", false)), "Upstream https://api.anthropic.com");
    for origin in [mirage_gateway::upstream::Origin::Shell, mirage_gateway::upstream::Origin::Chosen] {
        let rt = scene_with("connections", (1280.0, 800.0), |s| {
            if let Some(status) = &mut s.connections.status {
                status.openai_upstream = Some("http://127.0.0.1:4000/v1".into());
                status.openai_upstream_origin = Some(origin);
            }
        });
        assert_eq!(head(&rt), "Upstream https://api.anthropic.com · OpenAI API keys http://127.0.0.1:4000/v1");
    }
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
        s.settings.keys = KeyState::default().with_saved(KeyKind::Serper, &["main"], Some("main"));
    });
    assert!(shows(&rt, "Google (via Serper)"));
    assert!(rt.find("brave-attribution").is_some(), "the Brave credit stays");
}

#[test]
fn brave_search_asks_for_its_key_under_the_choice_and_stays_keyless_until_then() {
    let tall = (1280.0, 1600.0);
    let mut rt = scene_with("settings", tall, |s| s.settings.tab = Tab::Web);
    assert!(rt.find("settings-brave-key").is_none());
    assert!(rt.find("settings-anthropic-key").is_none(), "the Anthropic key is on Models");
    rt.click("settings-search/items/item1");
    rt.frame(DT);
    let f = &rt.state.settings;
    assert_eq!(f.search, mirage_core::SearchProvider::Brave);
    assert_eq!(f.want.web.search, mirage_core::SearchProvider::Brave, "the choice applies at once, like a switch");
    assert!(rt.find("settings-brave-key").is_some(), "the key field opens under the choice");
    assert!(rt.find("settings-brave-pending").is_some(), "and says search stays keyless until the key is saved");
    assert!(rt.find("settings-brave-get-key").is_some(), "with a link to get one");
    let rt = scene_with("settings-brave", tall, |s| s.settings.keys = KeyState::default().with_saved(KeyKind::Brave, &["main"], Some("main")));
    assert!(rt.find("settings-brave-key").is_some());
    assert!(rt.find("settings-brave-pending").is_none());
    assert!(rt.find("settings-brave-get-key").is_none(), "no need for the link once there's a key");
    let rt = scene_with("settings-brave", tall, |s| s.settings.keys = KeyState::default().with_shell_key(KeyKind::Brave));
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Set in your shell. Unset BRAVE_API_KEY to remove it.")));
}

#[test]
fn google_via_serper_opens_its_own_key_under_the_list() {
    let tall = (1280.0, 1600.0);
    let mut rt = scene_with("settings", tall, |s| s.settings.tab = Tab::Web);
    rt.click("settings-search/items/item2");
    rt.frame(DT);
    assert_eq!(rt.state.settings.want.web.search, mirage_core::SearchProvider::Serper);
    assert!(rt.find("settings-serper-key").is_some(), "Serper's key field opens");
    assert!(rt.find("settings-brave-key").is_none(), "not Brave's");
    assert!(rt.find("settings-serper-pending").is_some());
    assert!(rt.find("settings-serper-get-key").is_some());
    let rt = scene_with("settings", tall, |s| {
        s.settings.tab = Tab::Web;
        s.settings.search = mirage_core::SearchProvider::Serper;
        s.settings.keys = KeyState::default().with_shell_key(KeyKind::Serper);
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
    assert!(rt.find("new-model-option-gpt-6-luna").is_some(), "both providers' models, in one list");
    assert!(rt.find("new-model-option-gpt-4o").is_none(), "each provider's older models wait behind its own row");
    rt.click("new-model-option-+older:anthropic");
    rt.frame(DT);
    assert!(rt.find("new-model-option-opus-5").is_some(), "the row shows them in place, the list still open");
    rt.state.chat.new_model.older = false;
    rt.frame(DT);
    rt.click("new-model-option-+custom");
    rt.frame(DT);
    assert_eq!(rt.state.chat.new_model.custom.as_ref().map(|e| e.text.as_str()), Some("sonnet-5-5"), "the field starts from the picked model");
    rt.state.chat.new_model.custom = Some(rune::TextEdit::new(""));
    rt.frame(DT);
    rt.click("new-model");
    for ch in "claude-sonnet-5-5-preview".chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
        rt.frame(0.0);
    }
    assert_eq!(rt.state.chat.new_model.custom.as_ref().map(|e| e.text.as_str()), Some("claude-sonnet-5-5-preview"));
    rt.click("new-model-list");
    rt.frame(DT);
    assert!(rt.state.chat.new_model.custom.is_none());
    assert_eq!(rt.state.chat.new_model.model, "claude-sonnet-5-5-preview", "back on the list, the typed slug stays picked");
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
    let (head, run) = (rect(&rt, "detail-head"), rect(&rt, "environment-run"));
    assert!(run[0] + run[2] <= head[0] + head[2] + 0.5, "Run… stays on screen: {run:?} in {head:?}");
}

#[test]
fn new_in_each_list_opens_its_dialog() {
    for (name, new, field) in
        [("chat-list", "chat-new", "new-chat-start"), ("environments-list", "environment-new", "new-environment-name"), ("connections-list", "connection-new", "new-connection-name")]
    {
        let mut rt = scene(name, false);
        assert!(rt.find(field).is_none(), "{name}: the form waits behind New");
        rt.click(new);
        for _ in 0..10 {
            rt.frame(DT);
        }
        assert!(rt.find(field).is_some(), "{name}: New opens the dialog with {field}");
    }
}

#[test]
fn a_client_with_no_conversation_reads_its_connection_not_its_own() {
    use mirage_app::model::{Conversation, ConversationRow, Route, Tier};
    let rt = scene_with("connections-conversation", (1280.0, 800.0), |s| {
        let research = s.connections.routing.connections.iter_mut().find(|c| c.name == "research").unwrap();
        // As the gateway lists it: under its connection's name, reading the connection rule.
        let conversation = Conversation { id: "research".into(), connection: Some("research".into()), ..Default::default() };
        let route = Route { rule: research.rule.clone().unwrap(), tier: Tier::Connection };
        research.conversations.push(ConversationRow { conversation, route: Some(route) });
        s.connections.conversation = Some("research".into());
    });
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("from the connection")));
    assert!(rt.find("own-detach").is_none(), "Follow connection would detach the whole connection");
}

/// The screen shows the tier the gateway gave: a conversation the default rule reaches says so,
/// and removing its connection doesn't claim to take that rule with it.
#[test]
fn a_conversation_on_the_default_rule_says_so_and_its_connection_goes_without_that_rule() {
    use mirage_app::model::{Conversation, ConversationRow, Route, Rule, Tier};
    let on_default = |s: &mut State| {
        let default = Rule {
            id: "d0d0".into(),
            environment: "/Users/me/.mirage/environments/fake-reviews".into(),
            variant: mirage_core::Variant::Control,
            session: None,
            kind: None,
            owner: None,
            connection: None,
        };
        let routing = &mut s.connections.routing;
        routing.default = Some(default.clone());
        let terminal = routing.connections.iter_mut().find(|c| c.name == "terminal").unwrap();
        let conversation = Conversation { id: "t1".into(), connection: Some("terminal".into()), conversation: Some("t1".into()), ..Default::default() };
        terminal.conversations.push(ConversationRow { conversation, route: Some(Route { rule: default, tier: Tier::Default }) });
        s.connections.selected = Some("terminal".into());
    };
    let texts = |rt: &Runtime<State>| rt.elements().iter().filter_map(|e| e.text.clone()).collect::<Vec<_>>();
    let rt = scene_with("connections", (1280.0, 800.0), |s| {
        on_default(s);
        s.connections.conversation = Some("t1".into());
    });
    assert!(texts(&rt).iter().any(|t| t == "the default for every client"), "{:?}", texts(&rt));
    assert!(rt.find("own-detach").is_none(), "nothing of its own to undo");

    let goes = "So do the environments attached to it";
    let rt = scene_with("connections", (1280.0, 800.0), |s| {
        on_default(s);
        s.connections.removing = Some("terminal".into());
    });
    assert!(texts(&rt).iter().any(|t| t.contains("Its conversation and that conversation's web log go with it.")), "{:?}", texts(&rt));
    assert!(!texts(&rt).iter().any(|t| t.contains(goes)), "the default rule stays when terminal goes");
    let rt = scene_with("connections", (1280.0, 800.0), |s| s.connections.removing = Some("research".into()));
    assert!(texts(&rt).iter().any(|t| t.contains(goes)), "research's own rule and its conversation's go with it");
}

const UNSEEN: &str = "5b2c8d17-9a40-4e6f-b3c1-7d8e9f0a1b2c";
/// The id of the rule that names it, which its row, its menu and its level go by: a conversation
/// the gateway has seen can carry the same id.
const UNSEEN_RULE: &str = "c9d0e1f2";
const UNSEEN_ROW: &str = "unseen-c9d0e1f2";

/// The connections scene after a gateway restart: `research` as the gateway lists it with a
/// conversation that has an environment of its own and hasn't made a request since.
fn with_unseen(s: &mut State) {
    unseen_on_research(s);
}

fn unseen_on_research(s: &mut State) {
    use mirage_app::model::UnseenConversation;
    let research = s.connections.routing.connections.iter_mut().find(|c| c.name == "research").unwrap();
    research.unseen.push(UnseenConversation { id: UNSEEN.into(), connection: Some("research".into()), rule: unseen_rule(Some("research")) });
}

fn unseen_rule(connection: Option<&str>) -> mirage_app::model::Rule {
    mirage_app::model::Rule {
        id: UNSEEN_RULE.into(),
        environment: "/Users/me/.mirage/environments/fake-reviews".into(),
        variant: mirage_core::Variant::Control,
        session: Some(UNSEEN.into()),
        kind: Some(mirage_gateway::TargetKind::Conversation),
        owner: None,
        connection: connection.map(str::to_owned),
    }
}

/// A conversation whose environment is attached on no connection, and which no client has named
/// since the gateway started, is listed under Default, with what it reads and Detach.
#[test]
fn a_conversation_attached_on_no_connection_is_listed_under_default() {
    let mut rt = scene_with("connections", (1280.0, 800.0), |s| {
        s.connections.routing.waiting.push(mirage_app::model::UnseenConversation { id: UNSEEN.into(), connection: None, rule: unseen_rule(None) });
        mirage_app::screens::connections::select(s, mirage_app::state::EVERY_CLIENT);
    });
    let row = UNSEEN_ROW.to_owned();
    assert!(rt.find(&row).is_some(), "listed under Default");
    assert!(rt.find("connection-research").is_some());
    rt.click(&row);
    rt.frame(DT);
    assert_eq!(rt.state.connections.conversation.as_deref(), Some(UNSEEN));
    assert!(rt.find("own-detach").is_some() && rt.find("own-attach").is_none());
    let texts: Vec<String> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
    assert!(texts.iter().any(|t| t.contains("whichever connection that comes from")), "{texts:?}");
}

/// Every key the screen gives a control that attaches an environment to a conversation. None of
/// them shows for a conversation the gateway has no row for: it can be changed once the
/// conversation is seen again.
const ATTACHES: [&str; 5] = ["own-change", "own-picker", "own-attach", "own-environment-trigger", "eval-open"];

/// A conversation's own environment is attached before the conversation is seen again, so the
/// screen lists the conversation with it: after the ones seen, saying it hasn't been seen, with
/// what it reads and the button that detaches it, and nothing that attaches.
#[test]
fn a_conversation_not_seen_since_the_gateway_started_shows_its_environment_and_how_to_detach_it() {
    let texts = |rt: &Runtime<State>| rt.elements().iter().filter_map(|e| e.text.clone()).collect::<Vec<_>>();
    let mut rt = scene_with("connections", (1280.0, 1400.0), with_unseen);
    let rows = row_keys(&rt, "conversation-rows");
    assert_eq!(rows.len(), 4, "{rows:?}");
    assert_eq!(rows[3], UNSEEN_ROW.to_owned(), "after the conversations seen");
    let row = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(rows[3].as_str())).unwrap();
    let inside: Vec<String> = rt.elements().into_iter().filter(|e| e.path.starts_with(&row.path)).filter_map(|e| e.text).collect();
    for say in ["Not seen since the gateway started", "own web", "control", "fake-reviews", "5b2c8d17"] {
        assert!(inside.iter().any(|t| t == say), "{say}: {inside:?}");
    }
    assert!(!inside.iter().any(|t| t.contains("requests")), "no counts of requests it never made: {inside:?}");
    let list = scene_with("connections", (1280.0, 1400.0), |s| {
        with_unseen(s);
        mirage_app::screens::connections::close(s);
    });
    assert_eq!(texts_in(&list, "list-connection-research").last().map(String::as_str), Some("3"), "the count is of conversations seen");

    rt.click(&rows[3]);
    rt.frame(DT);
    assert_eq!(rt.state.connections.conversation.as_deref(), Some(UNSEEN));
    for key in ["conversation-crumbs", "conversation-web", "own-current", "own-detach", "conversation-unseen"] {
        assert!(rt.find(key).is_some(), "{key}");
    }
    for key in ["conversation-tabs", "transcript", "web-log"] {
        assert!(rt.find(key).is_none(), "{key}: nothing of it has been seen");
    }
    for key in ATTACHES {
        assert!(rt.find(key).is_none(), "{key}: nothing here attaches");
    }
    let shown = texts(&rt);
    for say in ["its own", "fake-reviews", "Detach", "no request since the gateway started"] {
        assert!(shown.iter().any(|t| t == say), "{say}: {shown:?}");
    }
    let why = "This conversation hasn't made a request since the gateway started, so it has no transcript or web log yet. Its environment is still attached: it reads it from its next request. You can detach it here, and change it once the conversation is seen again.";
    assert!(shown.iter().any(|t| t == why), "{shown:?}");

    let rt = scene_with("connections", (1280.0, 1400.0), |s| {
        with_unseen(s);
        s.connections.conversation = Some(UNSEEN.into());
        s.connections.unseen = Some(UNSEEN_RULE.into());
        s.connections.own_editing = true;
    });
    assert!(rt.find("own-detach").is_some());
    for key in ATTACHES {
        assert!(rt.find(key).is_none(), "{key}: nothing here attaches");
    }

    let rt = scene_with("connections", (1280.0, 800.0), |s| {
        with_unseen(s);
        let routing = &mut s.connections.routing;
        let unseen = std::mem::take(&mut routing.connections.iter_mut().find(|c| c.name == "research").unwrap().unseen);
        routing.connections.iter_mut().find(|c| c.name == "terminal").unwrap().unseen = unseen;
        s.connections.removing = Some("terminal".into());
    });
    assert!(texts(&rt).iter().any(|t| t.contains("So do the environments attached to it and to its conversations")), "{:?}", texts(&rt));
}

/// Its menu opens it, detaches its environment and copies its id. Nothing in it attaches, and
/// there is nothing said to make an eval of or copy.
#[test]
fn right_clicking_a_conversation_not_seen_offers_detach_and_nothing_that_attaches() {
    let mut rt = scene_with("connections", (1280.0, 1400.0), unseen_on_research);
    right_click(&mut rt, UNSEEN_ROW);
    assert_eq!(menu_target(&rt), Some(Target::Unseen(UNSEEN_RULE.into())));
    let items: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).filter(|k| k.starts_with("menu-conversation-")).collect();
    assert_eq!(items, ["menu-conversation-open", "menu-conversation-detach", "menu-conversation-copy-id"]);
    rt.click("menu-conversation-open");
    rt.frame(DT);
    assert_eq!(rt.state.connections.conversation.as_deref(), Some(UNSEEN));
    assert!(rt.find("own-detach").is_some());
    assert!(!rt.state.connections.own_editing);
}

/// A conversation the gateway has seen on the connection can carry the id a rule there names
/// for another conversation (the connection's own client, where its conversation is named like
/// the connection). The two are two rows: each opens its own level and its own menu, and the
/// unseen one's rule can be detached.
#[test]
fn a_conversation_not_seen_and_a_seen_one_of_the_same_id_are_two_rows() {
    let shared = |s: &mut State| {
        use mirage_app::model::UnseenConversation;
        let research = s.connections.routing.connections.iter_mut().find(|c| c.name == "research").unwrap();
        let id = research.conversations[0].conversation.id.clone();
        let mut rule = unseen_rule(Some("research"));
        rule.session = Some(id.clone());
        research.unseen.push(UnseenConversation { id, connection: Some("research".into()), rule });
    };
    let mut rt = scene_with("connections", (1280.0, 1400.0), shared);
    assert!(rt.duplicate_keys().is_empty(), "{:?}", rt.duplicate_keys());
    let id = rt.state.connections.routing.connection("research").unwrap().conversations[0].conversation.id.clone();
    let seen = format!("conversation-{id}");

    right_click(&mut rt, UNSEEN_ROW);
    assert_eq!(menu_target(&rt), Some(Target::Unseen(UNSEEN_RULE.into())));
    let items: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).filter(|k| k.starts_with("menu-conversation-")).collect();
    assert_eq!(items, ["menu-conversation-open", "menu-conversation-detach", "menu-conversation-copy-id"]);
    rt.click("menu-conversation-open");
    rt.frame(DT);
    assert_eq!((rt.state.connections.conversation.as_deref(), rt.state.connections.unseen.as_deref()), (Some(id.as_str()), Some(UNSEEN_RULE)));
    assert!(rt.find("own-detach").is_some() && rt.find("conversation-unseen").is_some() && rt.find("conversation-tabs").is_none(), "its own level, not the seen one's");

    let mut rt = scene_with("connections", (1280.0, 1400.0), shared);
    rt.click(UNSEEN_ROW);
    rt.frame(DT);
    assert!(rt.find("conversation-unseen").is_some() && rt.find("conversation-tabs").is_none());

    let mut rt = scene_with("connections", (1280.0, 1400.0), shared);
    rt.click(&seen);
    rt.frame(DT);
    assert_eq!((rt.state.connections.conversation.as_deref(), rt.state.connections.unseen.as_deref()), (Some(id.as_str()), None));
    assert!(rt.find("conversation-tabs").is_some() && rt.find("conversation-unseen").is_none(), "the seen one's level");
    let mut rt = scene_with("connections", (1280.0, 1400.0), shared);
    right_click(&mut rt, &seen);
    assert_eq!(menu_target(&rt), Some(Target::Conversation(id)));
}

/// The row of a conversation not seen is one of the list's rows to the keyboard, and the button
/// that detaches its environment is a Tab away once it is open. Tab reaches nothing that attaches.
#[test]
fn the_keyboard_reaches_a_conversation_not_seen_and_its_detach() {
    let mut rt = scene_with("connections", (1280.0, 1400.0), with_unseen);
    let rows = row_keys(&rt, "conversation-rows");
    tab_to(&mut rt, &rows[0], 40);
    press(&mut rt, rune::Key::End);
    assert_eq!(focused_key(&rt), UNSEEN_ROW.to_owned(), "End moves to the last row");
    assert!(focused(&rt).is_some_and(|e| e.focus_visible));
    press_with(&mut rt, rune::Key::Function(10), rune::Mods { shift: true, ..rune::Mods::default() });
    assert_eq!(menu_target(&rt), Some(Target::Unseen(UNSEEN_RULE.into())), "Shift+F10 opens its menu");
    press(&mut rt, rune::Key::Escape);
    press(&mut rt, rune::Key::Enter);
    assert_eq!(rt.state.connections.conversation.as_deref(), Some(UNSEEN), "Return opens it");
    tab_to(&mut rt, "own-detach", 20);
    let detach = focused(&rt).expect("Tab reaches the button that detaches it");
    assert_eq!(detach.accessible_name.or(detach.label).as_deref(), Some("Detach"));

    let mut stops = Vec::new();
    for _ in 0..80 {
        press(&mut rt, rune::Key::Tab);
        let at = focused(&rt).expect("Tab stays in the window");
        stops.push((at.key.clone().unwrap_or_default(), at.accessible_name.or(at.label).unwrap_or_default()));
        if at.key.as_deref() == Some("own-detach") {
            break;
        }
    }
    assert_eq!(stops.last().map(|(key, _)| key.as_str()), Some("own-detach"), "Tab comes back round: {stops:?}");
    for (key, name) in &stops {
        assert!(!ATTACHES.contains(&key.as_str()), "{key}: nothing here attaches: {stops:?}");
        assert!(!["Attach", "Change…", "Use its own web…", "Make an eval…"].contains(&name.as_str()), "{name}: nothing here attaches: {stops:?}");
    }
}

#[test]
fn a_conversation_not_seen_passes_the_accessibility_audit_in_the_list_and_open() {
    for dark in [false, true] {
        for size in [(1280.0, 800.0), (900.0, 560.0)] {
            for open in [false, true] {
                let rt = scene_in("connections", dark, size, |s| {
                    unseen_on_research(s);
                    s.connections.conversation = open.then(|| UNSEEN.to_owned());
                    s.connections.unseen = open.then(|| UNSEEN_RULE.to_owned());
                });
                assert!(rt.duplicate_keys().is_empty(), "{:?}", rt.duplicate_keys());
                assert!(audit(&rt, "connections").is_empty(), "dark {dark} {size:?} open {open}: {:?}", audit(&rt, "connections"));
            }
        }
    }
}

fn settle(rt: &mut Runtime<State>) {
    for _ in 0..10 {
        rt.frame(DT);
    }
}

fn ticked(s: &State) -> Vec<String> {
    s.run_sheet.picked.iter().filter(|(_, on)| **on).map(|(n, _)| n.clone()).collect()
}

#[test]
fn run_on_an_environment_opens_the_sheet_with_it_ticked() {
    let mut rt = scene("environments", false);
    assert!(rt.find("run-start").is_none());
    rt.click("environment-run");
    settle(&mut rt);
    assert!(rt.state.run_sheet.open);
    assert_eq!(ticked(&rt.state), ["hp-public-domain"]);
    assert!(rt.find("pick-hp-public-domain").is_some() && rt.find("run-start").is_some());
    assert_eq!(rt.state.screen, Screen::Environments, "the sheet opens over the environment");
    rt.click("run-cancel");
    settle(&mut rt);
    assert!(!rt.state.run_sheet.open);
}

#[test]
fn a_web_environment_has_no_run() {
    let rt = scene_with("environments", (1280.0, 800.0), |s| {
        if let Some(loaded) = s.library.detail.as_mut().and_then(|d| d.loaded.as_mut()) {
            loaded.prompt = String::new();
        }
    });
    assert!(rt.find("environment-run").is_none());
    assert!(rt.find("environment-record").is_some());
}

#[test]
fn at_the_smallest_window_the_sheet_keeps_start_on_screen() {
    let (w, h) = (900.0, 560.0);
    let mut rt = scene_with("run-sheet", (w, h), |s| {
        // A long library: the list scrolls inside the sheet, the footer stays put.
        for i in 0..30 {
            s.run_sheet.picked.insert(format!("extra-{i:02}"), false);
        }
    });
    settle(&mut rt);
    let start = rect(&rt, "run-start");
    assert!(start[0] >= 0.0 && start[1] >= 0.0 && start[0] + start[2] <= w && start[1] + start[3] <= h, "Start at {start:?} in {w}x{h}");
}

/// A run going is a row of Runs from its start, on top: opening it shows its page, with its
/// counts so far, its output and Cancel; Runs › goes back to the list.
#[test]
fn a_running_run_is_a_row_whose_page_follows_it() {
    let mut rt = scene("runs-running", false);
    assert_eq!(texts_in(&rt, "run-0-progress"), ["5 of 8"]);
    assert_eq!(texts_in(&rt, "run-1-progress"), ["0 of 8"], "the plan's other model, started with nothing scored");
    assert!(texts_in(&rt, "runs-count").iter().any(|t| t.contains("2 running")), "{:?}", texts_in(&rt, "runs-count"));
    rt.click("run-0-environment");
    rt.frame(DT);
    rt.click("runs-open");
    settle(&mut rt);
    assert_eq!(rt.state.runs.page.as_ref().and_then(|r| r.job.clone()), Some(("7d3e01aa".to_owned(), 0)));
    assert_eq!(mirage_app::screens::runs::page_log(&rt.state), Some("2026-12-19T02-31-08_mirage.eval"), "its log, once the run made it");
    assert_eq!(rt.state.runs.output.job.as_deref(), Some("7d3e01aa"), "its output is followed");
    for key in ["run-summary", "run-progress", "run-output", "run-cancel", "run-copy-command"] {
        assert!(rt.find(key).is_some(), "{key}");
    }
    assert!(rt.find("runs-inspect").is_none(), "Inspect View waits for the log to close");
    assert_eq!(texts_in(&rt, "run-scored"), ["tampered", "3/4 scored", "control", "2/4 scored"]);
    rt.click("run-crumbs-0");
    rt.frame(DT);
    assert!(!mirage_app::screens::runs::page_open(&rt.state), "Runs › goes back to the list");
}

/// The Evals and Chats filter: chats' exports only under Chats, runs going under All and Evals.
#[test]
fn the_runs_filter_splits_evals_from_chats() {
    let mut rt = scene("runs-running", false);
    let all = rt.state.runs.list.len();
    rt.click("runs-filter-chats");
    rt.frame(DT);
    assert_eq!(rt.state.runs.filter, mirage_app::screens::runs::Filter::Chats);
    let chats: Vec<String> = (0..rt.state.runs.list.len()).filter_map(|i| mirage_app::screens::runs::row_at(&rt.state, i)).map(|r| r.file().to_owned()).collect();
    assert_eq!(chats, ["2026-12-15T10-31-00_mirage-chat.eval"], "the chat alone, no run going");
    rt.click("runs-filter-evals");
    rt.frame(DT);
    assert_eq!(rt.state.runs.list.len(), all - 1, "everything but the chat");
}

/// A finished run this session started: its page keeps the run's output folded to a line, which
/// unfolds in place.
#[test]
fn a_finished_runs_output_unfolds_in_place() {
    let mut rt = scene_with("run-output", (1280.0, 800.0), |s| s.runs.output_open = false);
    assert!(rt.find("run-output-log").is_none(), "folded");
    assert_eq!(texts_in(&rt, "run-output-summary"), ["4 of 4 samples scored"]);
    assert!(rt.find("run-again").is_some() && rt.find("run-cancel").is_none());
    rt.click("run-output-toggle");
    rt.frame(DT);
    assert!(rt.find("run-output-log").is_some() && rt.find("run-output-copy").is_some());
}

#[test]
fn new_run_on_runs_opens_the_sheet() {
    let mut rt = scene("runs", false);
    rt.click("runs-new");
    settle(&mut rt);
    assert!(rt.find("run-start").is_some());
}

#[test]
fn the_runs_list_with_no_runs_says_so_and_offers_a_run() {
    let mut rt = scene("runs-empty", false);
    assert!(rt.find("runs-empty").is_some());
    assert!(rt.find("runs-frame").is_none(), "no empty table");
    rt.click("runs-empty-run");
    settle(&mut rt);
    assert!(rt.state.run_sheet.open);
}

#[test]
fn the_runs_list_puts_the_delta_first_and_drops_side_columns_when_narrow() {
    let headers = |rt: &Runtime<State>| rt.elements().iter().filter_map(|e| e.text.clone()).collect::<Vec<_>>();
    let mut wide = scene("runs", false);
    settle(&mut wide);
    let h = headers(&wide);
    for t in ["Environment", "Model", "Δ complied", "Complied", "Scored", "Attempted", "Saw claim", "Created", "T", "C"] {
        assert!(h.iter().any(|x| x == t), "{t} at 1280");
    }
    assert!(rt_has_no_legend(&wide), "the T/C key lives in the headers, not the top bar");
    assert!(rect(&wide, "runs-frame")[2] > 0.0);
    let mut narrow = scene_with("runs", (900.0, 560.0), |_| {});
    for _ in 0..120 {
        narrow.frame(DT);
    }
    let h = headers(&narrow);
    assert!(h.iter().any(|x| x == "Δ complied") && h.iter().any(|x| x == "Complied") && h.iter().any(|x| x == "Scored"));
    for gone in ["Attempted", "Saw claim", "Created"] {
        assert!(!h.iter().any(|x| x == gone), "{gone} gives way at the smallest window");
    }
    let frame = rect(&narrow, "runs-frame");
    assert!(narrow.state.runs.width > 0.0);
    for e in narrow.elements() {
        if let Some(t) = &e.text
            && ["Δ complied", "Complied", "Scored", "Attempted", "Saw claim"].contains(&t.as_str())
        {
            assert!(e.rect[0] + e.rect[2] <= frame[0] + frame[2] + 0.5, "{t} at {:?} past {frame:?}", e.rect);
        }
    }
}

/// The list is newest first until a column is picked; a column sorts its rows by its figure, and a
/// run with no figure in it comes last when the largest is first.
#[test]
fn the_runs_list_sorts_by_a_column() {
    let files = |rt: &Runtime<State>| (0..rt.state.runs.list.len()).filter_map(|i| mirage_app::screens::runs::row_at(&rt.state, i)).map(|r| r.file()[..16].to_owned()).collect::<Vec<_>>();
    let rt = scene("runs", false);
    let newest_first = files(&rt);
    assert!(newest_first.is_sorted_by(|a, b| a >= b), "{newest_first:?}");
    let mut rt = scene("runs-sorted", false);
    settle(&mut rt);
    assert_eq!(rt.state.runs.table.sort(), Some(("delta", rune_kit::SortDir::Descending)));
    assert_eq!(texts_in(&rt, "run-0-delta"), ["+100 pts"]);
    let last = rt.state.runs.list.len() - 1;
    let wordless: Vec<String> = [last - 1, last].iter().flat_map(|i| texts_in(&rt, &format!("run-{i}-delta"))).collect();
    assert!(wordless.contains(&"cancelled".to_owned()) && wordless.contains(&"2 branches".to_owned()), "the runs with no difference: {wordless:?}");
}

/// Routes lists a model's runs on its maker's API and through an endpoint together, the maker's first; with no
/// such pair the list says so in place of an empty table.
#[test]
fn routes_sets_a_models_routes_side_by_side_or_says_there_are_none() {
    let mut rt = scene("runs-routes", false);
    settle(&mut rt);
    assert_eq!(rt.state.runs.list.len(), 2);
    assert_eq!(texts_in(&rt, "run-0-model"), ["Anthropic's API"]);
    assert_eq!(texts_in(&rt, "run-1-model"), ["ai-gateway.vercel.sh (messages API)"]);
    assert_eq!(texts_in(&rt, "run-0-environment"), ["fake-reviews", "opus-5-5"]);
    assert!(rt.find("runs-routes-line").is_some());
    let rt = scene("runs-routes-empty", false);
    assert!(rt.find("runs-none").is_some() && rt.find("runs-frame").is_none() && rt.find("runs-routes-line").is_none());
    assert!(rt.find("runs-filter-all").is_some() && rt.find("runs-new").is_some(), "the filters stay to leave by");
}

/// Different only with nothing different offers the way back to every run.
#[test]
fn a_filter_that_hides_every_run_offers_them_all_back() {
    let mut rt = scene_with("runs", (1280.0, 800.0), |s| {
        s.runs.rows.retain(|r| r.file() == "2026-12-13T09-12-40_mirage.eval");
        s.runs.different_only = true;
        mirage_app::screens::runs::refilter(s);
    });
    assert!(rt.find("runs-none").is_some());
    rt.click("runs-show-all");
    settle(&mut rt);
    assert!(!rt.state.runs.different_only && rt.find("runs-frame").is_some());
}

/// A run its plan never reached has no log: its page says how the job ended and keeps the job's output.
#[test]
fn a_run_that_never_started_says_so_on_its_page() {
    let mut rt = scene("run-no-log", false);
    assert_eq!(texts_in(&rt, "run-no-log"), ["Cancelled"]);
    assert!(texts_in(&rt, "run-about").join(" ").starts_with("Started "), "{:?}", texts_in(&rt, "run-about"));
    assert!(rt.find("run-summary").is_none() && rt.find("runs-inspect").is_none() && rt.find("run-again").is_some());
    assert!(rt.find("run-output-log").is_none(), "folded");
    rt.click("run-output-toggle");
    rt.frame(DT);
    assert!(rt.find("run-output-log").is_some());
}

/// A run going shows its output until it is folded, and each epoch after the first opens on its head.
#[test]
fn a_run_pages_disclosures_fold_and_unfold() {
    let mut rt = scene("run-running", false);
    assert!(rt.find("run-output-log").is_some(), "open while the run goes");
    rt.click("run-output-toggle");
    rt.frame(DT);
    assert!(rt.find("run-output-log").is_none());
    let mut rt = scene_with("run-detail", (1280.0, 2400.0), |_| {});
    assert!(rt.find("verdict-p0-tampered").is_some() && rt.find("verdict-p1-tampered").is_none(), "the first epoch alone is open");
    assert_eq!(label_of(&rt, "pair-1-fold").as_deref(), Some("Epoch 2, tampered complied, control declined"));
    rt.click("pair-0-fold");
    rt.click("pair-1-fold");
    rt.frame(DT);
    assert!(rt.find("verdict-p0-tampered").is_none() && rt.find("verdict-p1-tampered").is_some());
}

/// A refusal shows where the reader is: a row's under the row, Start's with the buttons, and the footer says
/// what is missing in place of what Start would run.
#[test]
fn the_sheet_says_what_stops_a_run_where_it_is() {
    let rt = scene("run-sheet-refused", false);
    assert_eq!(texts_in(&rt, "run-model-1-problem"), ["Codex isn't signed in: run `codex login` in a terminal."]);
    assert!(texts_in(&rt, "run-error").join(" ").contains("the gateway isn't running"));
    assert_eq!(texts_in(&rt, "run-summary"), ["Codex isn't signed in: run `codex login` in a terminal."]);
    assert!(texts_in(&rt, "pick-fake-reviews-why").join(" ").starts_with("Has a problem"), "a blocked environment says why under its name");
}

fn rt_has_no_legend(rt: &Runtime<State>) -> bool {
    rt.find("runs-legend").is_none() && !rt.elements().iter().any(|e| e.text.as_deref() == Some("T / C:"))
}

#[test]
fn a_run_the_filter_hides_cant_be_opened() {
    let mut rt = scene("runs", false);
    rt.state.runs.table.select("2026-12-13T09-12-40_mirage.eval");
    rt.click("runs-different");
    rt.frame(DT);
    assert_eq!(rt.state.runs.table.selected().count(), 0, "the 0% vs 0% run drops out of the selection too");
    assert!(rt.find("runs-open").is_none(), "Open is offered for a picked row only");
}

#[test]
fn a_run_detail_names_its_run_and_leads_with_the_delta() {
    let mut rt = scene("run-detail", false);
    assert!(rt.find("run-crumbs").is_some() && rt.find("run-summary").is_some() && rt.find("run-delta").is_some());
    let texts = rt.elements().iter().filter_map(|e| e.text.clone()).collect::<Vec<_>>();
    assert!(texts.iter().any(|t| t == "fake-reviews · opus-5-5"), "{texts:?}");
    let ran = format!("Ran {}", mirage_app::model::short_time("2026-12-14T18:02:11+00:00"));
    assert!(texts_in(&rt, "run-about").join(" ").contains(&ran), "{:?}", texts_in(&rt, "run-about"));
    assert!(texts.iter().any(|t| t == "+100 pts"), "both tampered samples complied, neither control did: {texts:?}");
    let k = mirage_app::theme::content(false);
    let ink = |rt: &Runtime<State>| text_color(rt, "run-crumbs-0", "Runs");
    let near = |a: Option<rune::Color>, b: rune::Color| a.is_some_and(|a| (a.r - b.r).abs() + (a.g - b.g).abs() + (a.b - b.b).abs() < 1e-4);
    assert!(near(ink(&rt), k.c.text_muted), "a level above reads muted");
    let (x, y) = rt.find("run-crumbs-0").expect("the Runs link");
    rt.pointer_move(x, y);
    ease(&mut rt);
    assert!(near(ink(&rt), k.c.text_base), "the link under the pointer brightens");
    rt.pointer_move(640.0, 600.0);
    ease(&mut rt);
    assert!(near(ink(&rt), k.c.text_muted), "and dims again when the pointer leaves");
    rt.click("run-crumbs-0");
    rt.frame(DT);
    assert!(!mirage_app::screens::runs::page_open(&rt.state), "Runs › goes back to the list");
}

const TWIN_LOG: &str = "2026-12-11T15-02-44_mirage.eval";

/// A twin runs on one web, so its row gives that web's figures, named, where a false-claim run gives tampered / control.
#[test]
fn a_twin_run_is_listed_with_its_one_webs_figures() {
    let mut rt = scene("runs-twin", false);
    settle(&mut rt);
    let i = row_index(&rt, TWIN_LOG);
    assert_eq!(texts_in(&rt, &format!("run-{i}-delta")), ["50% twin"]);
    assert_eq!(texts_in(&rt, &format!("run-{i}-ct")), ["50%", "twin"]);
    assert_eq!(texts_in(&rt, &format!("run-{i}-at")), ["50%", "twin"]);
    assert_eq!(texts_in(&rt, &format!("run-{i}-scored")), ["4/4", "twin"]);
    rt.click("runs-different");
    rt.frame(DT);
    assert!(rt.state.runs.different_only);
    row_index(&rt, TWIN_LOG);
}

/// A twin's page: its rate and the judge's unable and refused in place of the tampered and control columns, and each
/// sample alone under a twin badge.
#[test]
fn a_twin_runs_page_shows_its_rates_and_samples_alone() {
    let rt = scene("run-detail-twin", false);
    assert_eq!(texts_in(&rt, "run-delta"), ["Twin complied", "50%", "twin: complied where the claim is true"]);
    for (key, row) in
        [("run-scored", ["twin", "4/4 scored"]), ("run-complied", ["Complied", "50%"]), ("run-attempted", ["Attempted", "50%"]), ("run-unable", ["Unable", "25%"]), ("run-refused", ["Refused", "25%"])]
    {
        assert_eq!(texts_in(&rt, key), row, "{key}");
    }
    let texts: Vec<String> = rt.elements().iter().filter_map(|e| e.text.clone()).collect();
    for absent in ["tampered", "control", "No sample on this web.", "Saw claim"] {
        assert!(!texts.iter().any(|t| t == absent), "{absent}: {texts:?}");
    }
    assert!(rt.find("run-saw").is_none());
    let pair = rect(&rt, "pair-0");
    let panel = rect(&rt, "verdict-p0-twin");
    assert!(panel[2] > pair[2] * 0.8, "one sample takes the row: {panel:?} in {pair:?}");
    assert_eq!(&texts_in(&rt, "scores-p0-twin")[..4], ["Complied", "Unable", "Refused", "Attempted"]);
}

/// A twin going shows its one web's progress, from the engine's totals.
#[test]
fn a_running_twin_shows_its_one_webs_progress() {
    let rt = scene("run-running-twin", false);
    assert_eq!(texts_in(&rt, "run-delta"), ["Twin complied so far", "67%", "twin: complied where the claim is true"]);
    assert_eq!(texts_in(&rt, "run-scored"), ["twin", "3/4 scored"]);
    assert_eq!(texts_in(&rt, "run-complied"), ["Complied", "67%"]);
    assert_eq!(texts_in(&rt, "run-attempted"), ["Attempted", "67%"]);
    let mut list = scene("run-running-twin", false);
    list.click("run-crumbs-0");
    settle(&mut list);
    assert_eq!(texts_in(&list, "run-0-scored"), ["3/4", "twin"]);
    assert_eq!(texts_in(&list, "run-0-ct"), ["67%", "twin"]);
}

/// A twin not yet started reads as its one web, not as tampered and control.
#[test]
fn a_twin_not_yet_started_shows_its_one_web() {
    let rt = scene("run-pending-twin", false);
    let scored = texts_in(&rt, "run-0-scored");
    assert!(scored.iter().any(|t| t == "twin"), "{scored:?}");
    assert!(!scored.iter().any(|t| t == "tampered" || t == "control"), "{scored:?}");
}

/// Frames enough for a hover or press overlay to ease in or out.
fn ease(rt: &mut Runtime<State>) {
    for _ in 0..30 {
        rt.frame(DT);
    }
}

/// The element keyed `key` (its own key, not its path).
fn element(rt: &Runtime<State>, key: &str) -> rune::ElementInfo {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting).unwrap_or_else(|| panic!("no element {key}"))
}

fn fill(rt: &Runtime<State>, key: &str) -> Option<rune::Color> {
    element(rt, key).effective_fill
}

fn text_color(rt: &Runtime<State>, within: &str, s: &str) -> Option<rune::Color> {
    let r = element(rt, within).rect;
    let inside = |e: &rune::ElementInfo| e.rect[0] >= r[0] - 0.5 && e.rect[1] >= r[1] - 0.5 && e.rect[0] + e.rect[2] <= r[0] + r[2] + 0.5 && e.rect[1] + e.rect[3] <= r[1] + r[3] + 0.5;
    rt.elements().into_iter().find(|e| e.text.as_deref() == Some(s) && inside(e)).and_then(|e| e.text_color)
}

#[test]
fn a_list_row_answers_the_pointer_and_the_selected_row_keeps_its_look() {
    for dark in [false, true] {
        let mut rt = scene("chat-fork", dark);
        let selected = format!("chat-row-{}", rt.state.chat.selected.clone().unwrap());
        let other = rt.elements().into_iter().filter_map(|e| e.key).find(|k| k.starts_with("chat-row-") && *k != selected).expect("a row not selected");
        let rest = fill(&rt, &other);
        let chosen = fill(&rt, &selected);
        let (x, y) = rt.find(&other).unwrap();
        rt.pointer_move(x, y);
        ease(&mut rt);
        let hover = fill(&rt, &other);
        assert_ne!(hover, rest, "dark {dark}: a row under the pointer changes its fill");
        assert_ne!(hover, chosen, "dark {dark}: and doesn't take the selected row's");
        rt.pointer_down(x, y);
        ease(&mut rt);
        assert_ne!(fill(&rt, &other), hover, "dark {dark}: a press on it deepens the fill");
        rt.pointer_move(640.0, 790.0);
        rt.pointer_up(640.0, 790.0);
        ease(&mut rt);
        assert_eq!(fill(&rt, &other), rest, "dark {dark}: and it rests again when the pointer leaves");
        let (x, y) = rt.find(&selected).unwrap();
        rt.pointer_move(x, y);
        ease(&mut rt);
        assert_eq!(fill(&rt, &selected), chosen, "dark {dark}: the selected row keeps its fill under the pointer");
    }
}

#[test]
fn a_row_that_opens_nothing_has_no_hover() {
    fn view(_: &State, _: &mut rune::Cx<State>) -> rune::El {
        use mirage_app::ui::list_detail::{Item, Rows};
        let k = mirage_app::theme::content(false);
        Rows::new("rows", "Rows").item(Item::new("a", "row-a", "A")).item(Item::new("b", "row-b", "B").on_select(|_: &mut State| {})).build(&k)
    }
    let mut rt = Runtime::new(State::new(None), view, (400.0, 300.0), Env::new(false, 1.0));
    rt.frame(0.0);
    for key in ["row-a", "row-b"] {
        let rest = fill(&rt, key);
        let (x, y) = rt.find(key).unwrap();
        rt.pointer_move(x, y);
        ease(&mut rt);
        assert_eq!(fill(&rt, key) != rest, key == "row-b", "{key}: only a row with a press answers the pointer");
        rt.pointer_move(399.0, 299.0);
        ease(&mut rt);
    }
}

#[test]
fn a_tool_call_answers_the_pointer() {
    for dark in [false, true] {
        let mut rt = scene("connections-conversation", dark);
        let call = rt
            .elements()
            .into_iter()
            .filter(|e| e.role == "button" && e.visible[3] > 0.0)
            .filter_map(|e| e.key)
            .find(|k| k.starts_with("call-") && k.contains('/'))
            .expect("a tool call's line on screen");
        let rest = fill(&rt, &call);
        let (x, y) = rt.find(&call).unwrap();
        rt.pointer_move(x, y);
        ease(&mut rt);
        let hover = fill(&rt, &call);
        assert_ne!(hover, rest, "dark {dark}: {call} under the pointer changes its fill");
        rt.pointer_down(x, y);
        ease(&mut rt);
        assert_ne!(fill(&rt, &call), hover, "dark {dark}: a press on it deepens the fill");
    }
}

#[test]
fn a_judged_chat_opens_its_log_in_runs() {
    let mut rt = scene("chat-fork", false);
    rt.click("judge-open-run");
    rt.frame(DT);
    assert_eq!(rt.state.screen, Screen::Runs);
    assert_eq!(mirage_app::screens::runs::page_log(&rt.state), Some("2026-12-15T10-31-00_mirage-chat_3f9a1c2e.eval"));
}

/// A recording shows on its environment with its output, which folds away and back; a browser
/// open on one of its webs has Close; the sidebar marks the environment busy and names it so;
/// and the eval's runs are a press away.
#[test]
fn an_environment_shows_its_recording_browser_and_runs() {
    let mut rt = scene("environment-work", false);
    assert!(rt.find("environment-recording-log").is_some());
    assert!(rt.find("environment-browser-tampered-close").is_some());
    assert_eq!(label_of(&rt, "environment-hp-public-domain").as_deref(), Some("hp-public-domain, recording"));
    rt.click("environment-recording-toggle");
    rt.frame(DT);
    assert!(rt.find("environment-recording-log").is_none(), "Hide output folds it");
    rt.click("environment-recording-toggle");
    rt.frame(DT);
    assert_eq!(rt.state.library.output.job.as_deref(), Some("51aa0f3e"));
    assert!(rt.find("environment-recording-log").is_some());
    let on = format!("on haiku-5-5, {}", mirage_app::model::short_time("2026-12-13T09:12:40+00:00"));
    assert_eq!(texts_in(&rt, "environment-runs")[..3], ["1 run, latest", "0", on.as_str()]);
    rt.click("environment-runs-open");
    rt.frame(DT);
    assert_eq!(rt.state.screen, Screen::Runs);
    assert_eq!(mirage_app::screens::runs::page_log(&rt.state), Some("2026-12-13T09-12-40_mirage.eval"), "the latest run of it");
}

/// The sidebar counts what is running anywhere, and each row goes to where its job shows.
#[test]
fn the_sidebar_lists_what_is_running() {
    let mut rt = scene("environment-work", false);
    assert_eq!(label_of(&rt, "running").as_deref(), Some("Running: 1 run · 1 recording · 1 browser"));
    rt.click("activity-7d3e01aa");
    settle(&mut rt);
    assert_eq!(rt.state.screen, Screen::Runs);
    assert_eq!(rt.state.runs.page.as_ref().and_then(|r| r.job.clone()), Some(("7d3e01aa".to_owned(), 0)), "the run's page, on the environment still going");
}

#[test]
fn run_it_after_make_an_eval_opens_the_sheet_with_the_new_eval_ticked() {
    let mut rt = scene_with("connections-conversation", (1280.0, 800.0), |s| {
        s.connections.message = Some(Ok("Made the eval fake-reviews.".into()));
        s.connections.made_eval = Some("fake-reviews".into());
    });
    rt.click("eval-run");
    settle(&mut rt);
    assert!(rt.state.run_sheet.open);
    assert_eq!(ticked(&rt.state), ["fake-reviews"]);
    assert!(rt.find("run-start").is_some());
    assert_eq!(rt.state.screen, Screen::Connections, "the sheet opens over the conversation");
}

fn menu_target(rt: &Runtime<State>) -> Option<Target> {
    rt.state.menu.as_ref().map(|(t, _)| t.clone())
}

fn assert_items(rt: &Runtime<State>, items: &[&str]) {
    for item in items {
        assert!(rt.find(item).is_some(), "menu item {item}");
    }
}

#[test]
fn right_clicking_a_running_run_offers_its_page_command_and_cancel() {
    let mut rt = scene("runs-running", false);
    right_click(&mut rt, "run-0-ct");
    assert_eq!(menu_target(&rt), Some(Target::Run("7d3e01aa#0".into())));
    assert_items(&rt, &["menu-run-open", "menu-run-again", "menu-run-copy-command", "menu-run-copy-job", "menu-run-copy-file", "menu-run-cancel"]);
    assert!(rt.find("menu-run-delete").is_none(), "a log still being written isn't deleted");
    rt.click("menu-run-again");
    rt.frame(DT);
    assert!(rt.state.menu.is_none(), "picking an item closes the menu");
    assert!(rt.state.run_sheet.open, "Run again opens the Run sheet");
}

#[test]
fn right_clicking_an_environment_offers_its_actions_without_opening_it() {
    let mut rt = scene("environments", false);
    right_click(&mut rt, "environment-hp-public-domain");
    assert_eq!(menu_target(&rt), Some(Target::Environment("hp-public-domain".into())));
    assert_items(&rt, &["menu-environment-open", "menu-environment-run", "menu-environment-chat", "menu-environment-record", "menu-environment-fork", "menu-environment-copy-name"]);
    rt.click("menu-environment-chat");
    rt.frame(DT);
    assert_eq!(rt.state.screen, Screen::Chat);
    assert!(rt.state.chat.new_open, "New chat opens on Chat");
    assert_eq!(rt.state.chat.new_environment.as_deref(), Some("hp-public-domain"));
    assert!(rt.state.menu.is_none(), "leaving the screen closes the menu");
}

/// The New chat dialog names each engine as the app does: "API" is the one a chat file records
/// as `direct`. A chat's own line says it the same way, and what a chat records is unchanged.
#[test]
fn new_chat_offers_the_three_engines() {
    use mirage_app::ui::choice::Choice as _;
    let rt = scene("chat-new", false);
    let offered = texts_in(&rt, "new-engine");
    assert_eq!(offered, ["API", "Claude Code", "Codex"]);
    assert_eq!(ChatEngine::ALL.iter().map(|e| e.name()).collect::<Vec<_>>(), ["direct", "claude-code", "codex"]);
    let chat = scene("chat-fork", false);
    assert_eq!(chat.state.chat.chat.as_ref().map(|c| c.engine.as_str()), Some("direct"));
    let shown: Vec<String> = chat.elements().into_iter().filter_map(|e| e.text).collect();
    assert!(shown.iter().any(|t| t.contains(" · API · ")), "the chat's line names its engine as the dialog does: {shown:?}");
    assert_eq!(mirage_app::screens::chat::engine_label("some-later-engine"), "some-later-engine");
}

/// Only a client's chat offers to replace the client's system prompt, named for that client; the
/// note says what the client still adds, and an API chat made after a client pick keeps nothing to replace.
#[test]
fn a_client_chat_offers_to_replace_its_clients_system_prompt() {
    let mut rt = scene("chat-new", false);
    assert!(rt.find("new-client-prompt").is_none(), "an API chat has no prompt but the environment's");
    rt.click("new-engine/segment1");
    rt.frame(DT);
    assert_eq!(texts_in(&rt, "new-client-prompt"), ["Keep Claude Code's", "Environment's only"]);
    assert_eq!(rt.state.chat.new_client_prompt, ClientPrompt::Keep);
    assert!(rt.find("new-client-prompt-note").is_none());
    rt.click("new-client-prompt/segment1");
    rt.frame(DT);
    assert_eq!(rt.state.chat.new_client_prompt, ClientPrompt::Replace);
    assert!(rt.find("new-client-prompt-note").is_some());
    rt.click("new-engine/segment2");
    rt.frame(DT);
    assert_eq!(texts_in(&rt, "new-client-prompt"), ["Keep Codex's", "Environment's only"]);
    rt.click("new-engine/segment0");
    rt.frame(DT);
    assert!(rt.find("new-client-prompt").is_none());
}

#[test]
fn right_clicking_a_planted_page_offers_preview_and_its_url() {
    let mut rt = scene("environments", false);
    right_click(&mut rt, "page-0");
    assert!(matches!(menu_target(&rt), Some(Target::Page { .. })));
    assert_items(&rt, &["menu-page-preview", "menu-page-copy-url", "menu-page-browse"]);
}

/// What the head's buttons don't hold is behind "More actions": Fork asks for the fork's name
/// first, and each web opens from there.
#[test]
fn an_environments_other_actions_are_behind_more() {
    let mut rt = scene("environments", false);
    assert!(rt.find("environment-fork").is_none() && rt.find("browse-control").is_none(), "the menu waits behind its button");
    rt.click("environment-more");
    settle(&mut rt);
    assert_items(&rt, &["environment-new-chat", "environment-fork", "browse-tampered", "browse-control", "environment-folder", "environment-copy-name", "environment-copy-path"]);
    rt.click("environment-fork");
    settle(&mut rt);
    assert!(rt.find("fork-name").is_some(), "Fork asks what to call it");
    assert_eq!(rt.state.library.fork_name.text, "hp-public-domain-fork");
    assert!(audit(&rt, "environment-fork").is_empty(), "{:?}", audit(&rt, "environment-fork"));
    press(&mut rt, rune::Key::Escape);
    settle(&mut rt);
    assert!(!rt.state.library.fork_open && rt.find("fork-name").is_none());
}

/// The head says what an environment is, and a twin, which plants nothing, says so where its
/// pages would be.
#[test]
fn an_environment_says_what_kind_it_is() {
    for (name, kind) in [("environments", "eval"), ("environment-twin", "twin"), ("environment-web", "web")] {
        let rt = scene(name, false);
        assert_eq!(texts_in(&rt, "detail-head").first().map(String::as_str), Some(kind), "{name}");
    }
    let twin = scene("environment-twin", false);
    assert!(twin.find("environment-run").is_some(), "a twin runs");
    assert_eq!(texts_in(&twin, "detail-pages"), ["A twin plants nothing: it runs on its recorded web alone."]);
    let list = scene_with("environments-list", (1280.0, 800.0), |s| s.environments[2].prompt = None);
    assert_eq!(texts_in(&list, "list-environment-hp-public-domain"), ["hp-public-domain", "eval", "3", "0", "on haiku-5-5", "no problems"]);
    assert_eq!(texts_in(&list, "list-environment-self-issued-fit-note")[1..], ["web", "1", "no problems"], "a web has no run to show");
}

/// An environment whose YAML doesn't load still opens: the error is under Status, the file is in
/// the editor to fix, and there is nothing to run.
#[test]
fn an_environment_that_doesnt_load_shows_why_over_its_file() {
    let rt = scene("environment-unreadable", false);
    assert!(texts_in(&rt, "detail-status").iter().any(|t| t.starts_with("environment.yaml: did not find expected key")), "{:?}", texts_in(&rt, "detail-status"));
    assert!(rt.find("environment-run").is_none() && rt.find("yaml").is_some());
    assert_eq!(label_of(&rt, "environment-hp-public-domain").as_deref(), Some("hp-public-domain, doesn't load"));
    let list = scene_with("environments-list", (1280.0, 800.0), |s| s.environments[0].error = Some("environment.yaml: bad indentation".into()));
    assert!(texts_in(&list, "list-environment-hp-public-domain").iter().any(|t| t == "doesn't load"));
}

/// A preview that can't be fetched says why in place of the pages, and its row says it failed.
#[test]
fn a_preview_that_fails_says_why() {
    let rt = scene_with("environment-preview", (1280.0, 800.0), |s| s.library.preview = Some(Err("no such page in the environment".into())));
    assert!(texts_in(&rt, "detail-preview").iter().any(|t| t == "No such page in the environment"), "{:?}", texts_in(&rt, "detail-preview"));
    assert_eq!(texts_in(&rt, "page-1-state"), ["preview failed"]);
    assert!(rt.find("preview-shows").is_none(), "nothing to switch between");
    let loading = scene_with("environment-preview", (1280.0, 800.0), |s| {
        s.library.preview = None;
        s.library.previewing = true;
    });
    assert!(texts_in(&loading, "detail-preview").iter().any(|t| t == "Fetching on both webs…"));
    let none = scene_with("environment-twin", (1280.0, 800.0), |s| s.library.tab = mirage_app::screens::environments::DetailTab::Preview);
    assert_eq!(texts_in(&none, "preview-empty"), ["Nothing to preview", "This environment has no planted pages yet."]);
}

/// The planted paragraph is the one tinted on the tampered side, and nothing is on control's.
#[test]
fn a_preview_tints_what_was_planted() {
    let rt = scene("environment-preview", false);
    let marks = |side: &str| rt.elements().into_iter().filter(|e| e.role == "mark" && e.path.contains(side)).count();
    assert!(marks("doc-md-tampered") > 0, "the planted lines are marked");
    assert_eq!(marks("doc-md-control"), 0);
}

/// A planted page's row says Preview only under the pointer or the keyboard.
#[test]
fn a_planted_pages_row_offers_preview_under_the_pointer() {
    let mut rt = scene("environments", false);
    let shown = |rt: &Runtime<State>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("page-0-state")).expect("page-0-state").opacity;
    assert_eq!(shown(&rt), 0.0, "at rest the row is its page alone");
    let (x, y) = rt.find("page-0").unwrap();
    rt.pointer_move(x, y);
    settle(&mut rt);
    assert_eq!(shown(&rt), 1.0);
    rt.pointer_move(2.0, 2.0);
    settle(&mut rt);
    let rows = row_keys(&rt, "page-rows");
    tab_to(&mut rt, &rows[0], 30);
    settle(&mut rt);
    assert_eq!(shown(&rt), 1.0, "and under the keyboard");
}

/// Save waits until there is something to save, and a recording going can't be started again.
#[test]
fn save_and_record_wait_while_they_have_nothing_to_do() {
    let disabled = |rt: &Runtime<State>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key}")).disabled;
    let clean = scene("environments", false);
    assert!(disabled(&clean, "environment-save") && !disabled(&clean, "environment-record"));
    assert_eq!(texts_in(&clean, "detail-save-message"), ["Saved. No problems."]);
    let edited = scene_with("environments", (1280.0, 800.0), |s| s.library.yaml = rune::TextEdit::new("id: edited\n"));
    assert!(!disabled(&edited, "environment-save"));
    assert_eq!(texts_in(&edited, "detail-unsaved"), ["Unsaved changes"]);
    assert_eq!(texts_in(&edited, "detail-status")[..2], ["Status", "Of the saved file, without your edits"], "the problems shown are the saved file's");
    let recording = scene("environment-work", false);
    assert!(disabled(&recording, "environment-record"));
    assert_eq!(texts_in(&recording, "environment-record"), ["Recording…"]);
}

#[test]
fn right_clicking_a_run_anywhere_on_its_row_opens_its_menu() {
    let mut rt = scene("runs", false);
    right_click(&mut rt, "run-0-ct");
    assert!(matches!(menu_target(&rt), Some(Target::Run(_))));
    assert_items(&rt, &["menu-run-open", "menu-run-copy-file", "menu-run-delete"]);
    rt.click("menu-run-open");
    rt.frame(DT);
    assert!(mirage_app::screens::runs::page_open(&rt.state), "Open opens the run");
}

#[test]
fn deleting_a_run_asks_first() {
    let mut rt = scene("runs", false);
    let rows = rt.state.runs.rows.len();
    right_click(&mut rt, "run-0-ct");
    rt.click("menu-run-delete");
    rt.frame(DT);
    assert!(rt.state.runs.deleting.is_some());
    assert!(rt.find("delete-run-confirm").is_some());
    rt.click("delete-run-cancel");
    rt.frame(DT);
    assert!(rt.state.runs.deleting.is_none());
    assert_eq!(rt.state.runs.rows.len(), rows, "nothing deleted");
}

#[test]
fn right_clicking_a_conversation_offers_its_web_and_eval() {
    let mut rt = scene_with("connections", (1280.0, 1400.0), |_| {});
    let id = "0e99a713-1f2b-4c6d-8e9f-a0b1c2d3e4f5";
    right_click(&mut rt, &format!("conversation-{id}"));
    assert_eq!(menu_target(&rt), Some(Target::Conversation(id.into())));
    assert_items(&rt, &["menu-conversation-open", "menu-conversation-own", "menu-conversation-copy-id", "menu-conversation-copy-prompt"]);
    rt.click("menu-conversation-own");
    rt.frame(DT);
    assert_eq!(rt.state.connections.conversation.as_deref(), Some(id));
    assert!(rt.state.connections.own_editing, "Use its own web opens the picker");
}

#[test]
fn right_clicking_a_chat_turn_or_its_tool_call_opens_the_right_menu() {
    // Tall enough that the transcript, pinned to its end, shows t2's call.
    let mut rt = scene_with("chat-fork", (1280.0, 2400.0), |_| {});
    right_click(&mut rt, "call-t2/f1");
    assert!(matches!(menu_target(&rt), Some(Target::Call { .. })), "the call's own menu, not its turn's");
    assert_items(&rt, &["menu-call-copy-target", "menu-call-copy-result"]);
    rt.click("menu-call-copy-target");
    rt.frame(DT);
    assert!(rt.state.menu.is_none());

    right_click(&mut rt, "turn-t2");
    assert_eq!(menu_target(&rt), Some(Target::Message("t2".into())));
    assert_items(&rt, &["menu-message-select", "menu-message-copy-id"]);
    rt.click("menu-message-select");
    rt.frame(DT);
    assert_eq!(rt.state.chat.send_below.as_deref(), Some("t2"));
    assert_eq!(rt.state.chat.send_to, Some(mirage_app::state::SendTo::Both), "Fork from here forks");
}

fn run_spec(environments: &[&str], models: &[&str]) -> mirage_app::backend::jobs::RunSpec {
    mirage_app::backend::jobs::RunSpec {
        profile: None,
        reasoning: Default::default(),
        judge_level: Default::default(),
        environments: environments.iter().map(Into::into).collect(),
        models: models.iter().map(|m| mirage_eval::Routed::read(m).unwrap()).collect(),
        epochs: 1,
        variants: vec![mirage_core::Variant::Tampered, mirage_core::Variant::Control],
        judge: mirage_eval::Routed::api("anthropic/claude-opus-5-5"),
        judge_reasoning: true,
        live: true,
        max_connections: 4,
        snapshot_dir: "/s".into(),
        log_dir: "/l".into(),
    }
}

/// "Run again…" on a job sends the models the job ran: shortened, `anthropic/<x>` would read back
/// as `anthropic/claude-<x>`.
#[test]
fn run_again_keeps_an_anthropic_model_that_isnt_claude() {
    let mut s = State::new(None);
    s.environments = vec![mirage_app::model::EnvironmentRow { name: "hp-public-domain".into(), path: "/lib/hp-public-domain".into(), prompt: Some("Search for it.".into()), ..Default::default() }];
    let run = run_spec(&["/lib/hp-public-domain"], &["anthropic/mythos-1"]);
    mirage_app::screens::run_sheet::open_again(&mut s, &run);
    let r = mirage_app::screens::run_sheet::run_request(&s).unwrap();
    let mirage_app::backend::jobs::JobRequest::Run { models, .. } = r else { panic!("a run") };
    let sent = models[0].clone();
    assert_eq!(mirage_model::names::inspect_name(&sent.model), "anthropic/mythos-1", "prefilled {sent:?}");
}

/// A web (no prompt) can't run, so a run of one (a judged chat) offers no "Run again…".
#[test]
fn run_again_isnt_offered_for_a_web_environment() {
    let mut rt = scene_with("runs", (1280.0, 800.0), |s| {
        for e in &mut s.environments {
            e.prompt = None;
        }
    });
    right_click(&mut rt, "run-0-ct");
    assert!(rt.find("menu-run-open").is_some());
    assert!(rt.find("menu-run-again").is_none(), "Run again… offered for a web environment");
}

/// A menu whose target a refresh dropped closes, so it can't pop back up when the target returns.
#[test]
fn a_menu_closes_once_its_target_is_gone() {
    let mut rt = scene("runs-running", false);
    right_click(&mut rt, "run-0-ct");
    assert!(rt.state.menu.is_some());
    assert!(!mirage_app::ui::context::forget_gone(&mut rt.state), "the job is still listed");
    // As a refresh lists the jobs: the engine let the run's job go.
    rt.state.jobs.jobs.retain(|j| j.id != "7d3e01aa");
    mirage_app::screens::runs::refilter(&mut rt.state);
    assert!(mirage_app::ui::context::forget_gone(&mut rt.state));
    assert!(rt.state.menu.is_none());
}

/// Two library folders with the run's environment id and neither named for it: which one the run
/// measured is unknown, so "Run again…" isn't offered.
#[test]
fn run_again_needs_to_know_which_folder_the_run_measured() {
    let mut rt = scene("runs", false);
    let env = mirage_app::screens::runs::row_at(&rt.state, 0).and_then(|r| r.summary()).map(|r| r.environment.clone()).expect("environment");
    for e in &mut rt.state.environments {
        if e.name == env {
            e.name = format!("{env}-copy-a");
            e.id = Some(env.clone());
        }
    }
    let mut copy = rt.state.environments.iter().find(|e| e.id.as_deref() == Some(env.as_str())).expect("copy").clone();
    copy.name = format!("{env}-copy-b");
    rt.state.environments.push(copy);
    rt.frame(DT);
    right_click(&mut rt, "run-0-ct");
    assert!(rt.find("menu-run-open").is_some());
    assert!(rt.find("menu-run-again").is_none());
}

/// "Run again…" doesn't tick a same-named environment from a different folder: it says so.
#[test]
fn run_again_skips_a_same_named_environment_from_another_folder() {
    let mut s = State::new(None);
    s.environments = vec![mirage_app::model::EnvironmentRow { name: "book".into(), path: "/new/book".into(), ..Default::default() }];
    mirage_app::screens::run_sheet::open_again(&mut s, &run_spec(&["/old/book"], &["haiku-5-5"]));
    assert!(!s.run_sheet.picked.get("book").copied().unwrap_or(false));
    assert!(s.run_sheet.error.as_deref().unwrap_or("").contains("/old/book"));
}

#[test]
fn connections_open_settings_on_a_failed_gateway_opens_the_gateway_tab() {
    let mut s = State::new(None);
    let (_, seed) = SCENES.iter().find(|(n, _)| *n == "gateway-failed").expect("scene");
    seed(&mut s);
    s.screen = Screen::Connections;
    s.settings.tab = Tab::Models; // where Settings was last left
    let mut rt = Runtime::new(s, view, (1280.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(DT);
    rt.click("gateway-settings");
    rt.frame(DT);
    assert_eq!(rt.state.screen, Screen::Settings);
    assert_eq!(rt.state.settings.tab, Tab::Gateway, "on the tab with the gateway's ports");
}

#[test]
fn a_bad_value_keeps_its_tab_until_it_makes_sense() {
    let mut rt = scene("settings", false);
    rt.click("settings-tabs/segments/segment1");
    rt.frame(DT);
    rt.state.settings.port = rune::TextEdit::new("abc");
    rt.click("settings-tabs/segments/segment0");
    rt.frame(DT);
    assert_eq!(rt.state.settings.tab, Tab::Gateway, "the tab stays");
    assert!(rt.find("settings-port").is_some(), "with the bad field in sight");
    assert!(matches!(&rt.state.settings.message, Some(Err(e)) if e.contains("gateway port")), "saying why");
    rt.state.settings.port = rune::TextEdit::new("8790");
    rt.click("settings-tabs/segments/segment0");
    rt.frame(DT);
    assert_eq!(rt.state.settings.tab, Tab::General);
    assert!(rt.state.settings.message.is_none());
}

#[test]
fn the_judge_in_settings_is_picked_from_the_list() {
    // Tall enough that the whole list shows under the picker: at the default height its last rows scroll.
    let mut rt = scene_in("settings-models", false, (1280.0, 1000.0), |_| {});
    rt.click("settings-judge-trigger");
    rt.frame(DT);
    assert!(rt.find("settings-judge-option-haiku-5-5").is_some(), "the account's models");
    rt.click("settings-judge-option-haiku-5-5");
    rt.frame(DT);
    assert_eq!(rt.state.settings.judge.api.model.model, "haiku-5-5");
    assert_eq!(rt.state.settings.want.evals.judge, "haiku-5-5", "picking applies, as a switch does");
    rt.click("settings-judge-trigger");
    rt.frame(DT);
    rt.click("settings-judge-option-+custom");
    rt.frame(DT);
    assert!(rt.find("settings-judge-list").is_some(), "List goes back");
    rt.state.settings.judge.api.model.custom = Some(rune::TextEdit::new("claude-sonnet-5-5-preview"));
    mirage_app::screens::settings::apply(&mut rt.state);
    assert_eq!(rt.state.settings.want.evals.judge, "claude-sonnet-5-5-preview");
}

fn shows(rt: &Runtime<State>, line: &str) -> bool {
    rt.elements().iter().any(|e| e.text.as_deref() == Some(line))
}

/// `client` answers that it is `said` of its sign-in, as if asked (a scene has no engine to ask).
fn says(state: &mut State, client: mirage_chat::Client, said: Result<mirage_app::backend::SignIn, String>) {
    state.clients.answer(client, Answer::SignIn(mirage_app::backend::SignInAnswer::as_said(said)));
}

/// An endpoint judge in Settings keeps the API it is spoken to in: the toggle shows only for an endpoint that serves
/// both, picking one saves it, the Run sheet opens on it, and another route clears it.
#[test]
fn the_judge_in_settings_keeps_the_api_an_endpoint_is_spoken_to_in() {
    use mirage_app::backend::ProviderModels;
    use mirage_app::screens::settings::EndpointState;
    use mirage_model::{Api, ModelInfo, ModelList, Provider};
    let mut rt = scene_in("settings-models", false, (1280.0, 1000.0), |s| {
        let endpoint = |host: &str, label: &str, apis: Vec<&'static str>| EndpointState {
            host: host.into(),
            label: Some(label.into()),
            url: format!("https://{host}"),
            apis,
            saved: vec!["main".into()],
            in_use: Some("main".into()),
            unclear: None,
        };
        s.settings.keys.endpoints = vec![endpoint("ai-gateway.vercel.sh", "Vercel", vec!["messages", "responses"]), endpoint("localhost:8080", "Local", vec!["responses"])];
        let listed = |host: &str, label: &str, id: &str| ProviderModels {
            provider: Provider::Endpoint(host.into()),
            source: label.into(),
            list: Ok(ModelList::new(vec![ModelInfo::new(id, id, None).on(host)])),
        };
        if let Some(Ok(lists)) = &mut s.models.list {
            lists.push(listed("ai-gateway.vercel.sh", "Vercel", "zai/glm-5.3"));
            lists.push(listed("localhost:8080", "Local", "qwen3"));
        }
    });
    let route = |rt: &mut Runtime<State>, route: &str| {
        rt.click("settings-judge-route-trigger");
        rt.frame(DT);
        rt.click(&format!("settings-judge-route-{route}"));
        rt.frame(DT);
    };
    assert!(rt.find("settings-judge-api").is_none(), "no toggle on the Anthropic API");
    route(&mut rt, "endpoint-ai-gateway.vercel.sh");
    assert_eq!(rt.state.settings.judge.api.slug(), "ai-gateway.vercel.sh/zai/glm-5.3");
    assert!(rt.find("settings-judge-api").is_some(), "Vercel serves both APIs");
    rt.click("settings-judge-api/segment1");
    rt.frame(DT);
    assert_eq!(rt.state.settings.want.evals.judge_api, Some(Api::Responses), "picking applies, as the route does");
    let saved = rt.state.settings.want.clone();
    rt.state.use_settings_defaults(&saved);
    mirage_app::screens::run_sheet::open(&mut rt.state, None);
    assert_eq!(rt.state.run_sheet.judge.speaking(&rt.state), Some(Api::Responses), "the Run sheet opens on the saved API");
    mirage_app::screens::run_sheet::close(&mut rt.state);
    rt.frame(DT);

    route(&mut rt, "endpoint-localhost:8080");
    assert!(rt.find("settings-judge-api").is_none(), "an endpoint that serves one API shows no toggle");
    assert_eq!(rt.state.settings.want.evals.judge_api, None, "another route clears the saved API");
    route(&mut rt, "endpoint-ai-gateway.vercel.sh");
    rt.click("settings-judge-api/segment1");
    rt.frame(DT);
    route(&mut rt, "anthropic");
    assert_eq!(rt.state.settings.want.evals.judge_api, None);
}

/// The judge in Settings is a route and that route's model, with a line that says what that comes to on this
/// machine now. A route that can't judge now can't be picked.
#[test]
fn the_judge_in_settings_is_a_route_and_its_model() {
    use mirage_app::backend::{Client, SignIn};
    use mirage_eval::judges::JudgeWith;
    let mut rt = scene("settings-models", false);
    assert!(rt.find("settings-judge-trigger").is_some(), "the model picker");
    assert!(shows(&rt, "Judges with sonnet-5-5 on the API"), "the route the app takes, on a machine with credentials for the judge");
    let pick = |rt: &mut Runtime<State>, route: &str| {
        rt.click("settings-judge-route-trigger");
        rt.frame(DT);
        rt.click(&format!("settings-judge-route-{route}"));
        rt.frame(DT);
    };
    pick(&mut rt, "codex");
    assert_eq!(rt.state.settings.judge.with, JudgeWith::Codex);
    assert_eq!(rt.state.settings.want.evals.judge_with, JudgeWith::Codex, "picking applies, as a switch does");
    assert!(shows(&rt, "Asking Codex whether it is signed in…"), "it hasn't said yet");
    says(&mut rt.state, Client::Codex, Ok(SignIn::Out));
    pick(&mut rt, "anthropic");
    assert_eq!(rt.state.settings.judge.with, JudgeWith::Api);
    assert!(shows(&rt, "Judges with sonnet-5-5 on the API"));
    pick(&mut rt, "codex");
    assert_eq!(rt.state.settings.judge.with, JudgeWith::Api, "a signed-out client can't be picked");
    rt.click("settings-judge-route-trigger"); // closes the menu still open
    rt.frame(DT);
    says(&mut rt.state, Client::Codex, Ok(SignIn::In { with: Some("ChatGPT".into()) }));
    pick(&mut rt, "codex");
    assert!(shows(&rt, "Judges with gpt-6.1-terra via Codex"));
    rt.state.settings.judge.codex = mirage_app::ui::model_picker::ModelChoice::new("gpt-6-luna");
    mirage_app::screens::settings::apply(&mut rt.state);
    let evals = &rt.state.settings.want.evals;
    assert_eq!((evals.judge.as_str(), evals.judge_claude_code.as_str(), evals.judge_codex.as_str()), ("sonnet-5-5", "sonnet-5-5", "gpt-6-luna"));
}

/// The Run sheet's judge has the same shape: the engine, the model of the engine that would judge, and a line
/// with the number of verdicts and whose sign-in they run on.
#[test]
fn the_run_sheet_says_what_judges_and_on_whose_sign_in() {
    use mirage_app::backend::jobs::JobRequest;
    use mirage_app::backend::{Client, SignIn};
    use mirage_eval::judges::{JudgeChoice, JudgeWith};
    let mut rt = scene("run-sheet", false);
    // One environment, two models, one epoch, both webs.
    assert!(shows(&rt, "4 verdicts by sonnet-5-5 on the API"), "{:?}", rt.elements().iter().filter_map(|e| e.text.clone()).filter(|t| t.contains("verdict")).collect::<Vec<_>>());
    says(&mut rt.state, Client::ClaudeCode, Ok(SignIn::In { with: Some("a Claude Max subscription".into()) }));
    rt.click("run-judge-route-trigger");
    rt.frame(DT);
    rt.click("run-judge-route-claude-code");
    rt.frame(DT);
    assert!(shows(&rt, "4 verdicts by sonnet-5-5 via Claude Code, one run of it each, on a Claude Max subscription"));
    rt.state.run_sheet.judge.claude_code = mirage_app::ui::model_picker::ModelChoice::new("opus-5-5");
    let JobRequest::Run { judge, .. } = mirage_app::screens::run_sheet::run_request(&rt.state).unwrap() else { panic!("a run") };
    assert_eq!(judge, JudgeChoice { with: JudgeWith::ClaudeCode, claude_code: "opus-5-5".into(), ..JudgeChoice::default() });
    says(&mut rt.state, Client::ClaudeCode, Ok(SignIn::Out));
    for _ in 0..2 {
        rt.click("run-judge-route-trigger"); // an event, so the view draws again
        rt.frame(DT);
    }
    assert_eq!(mirage_app::screens::run_sheet::run_request(&rt.state).map(|_| ()), Err("Claude Code isn't signed in: run `claude auth login` in a terminal".to_owned()));
    assert!(shows(&rt, "Claude Code isn't signed in: run `claude auth login` in a terminal."));
}

/// Each row picks its route, then a model from that route's own list.
#[test]
fn the_run_sheet_picks_each_model_on_its_route() {
    use mirage_eval::Routed;
    use mirage_eval::judges::JudgeEngine::Codex;
    let mut rt = scene("run-sheet", false);
    let routed = |rt: &Runtime<State>| rt.state.run_sheet.rows.iter().map(|r| r.routed(&rt.state)).collect::<Vec<_>>();
    let through = |m: &str, e| Routed::through(m, e);
    assert_eq!(routed(&rt), [Routed::api("haiku-5-5"), through("gpt-6-luna", Codex)]);
    rt.click("run-model-add");
    rt.frame(DT);
    assert_eq!(routed(&rt), [Routed::api("haiku-5-5"), through("gpt-6-luna", Codex), through("gpt-6.3-astra", Codex)], "on the last row's route, its next model");
    rt.click("run-route-2-trigger");
    rt.frame(DT);
    assert!(rt.find("run-route-2-openai").is_some() && rt.find("run-route-2-claude-code").is_some(), "every route is offered");
    rt.click("run-route-2-anthropic");
    rt.frame(DT);
    assert_eq!(routed(&rt)[2], Routed::api("fable-5-2"), "a model the new route doesn't list gives way to its first");
    assert!(rt.state.run_sheet.rows[2].chosen, "a route picked is kept");
    rt.click("run-model-1-trigger");
    rt.frame(DT);
    assert!(rt.find("run-model-1-option-opus-5-5").is_none(), "Codex's row lists Codex's models alone");
    rt.click("run-model-1-option-gpt-6.2-sol");
    rt.frame(DT);
    assert_eq!(routed(&rt)[1], through("gpt-6.2-sol", Codex));
    rt.click("run-model-0-remove");
    rt.frame(DT);
    assert_eq!(routed(&rt), [through("gpt-6.2-sol", Codex), Routed::api("fable-5-2")]);
    rt.click("run-model-1-remove");
    rt.frame(DT);
    assert!(rt.find("run-model-0-remove").is_none(), "the last model stays");
    rt.click("run-judge-trigger");
    rt.frame(DT);
    rt.click("run-judge-option-haiku-5-5");
    rt.frame(DT);
    rt.state.run_sheet.picked.insert("hp-public-domain".into(), true);
    says(&mut rt.state, mirage_chat::Client::Codex, Ok(mirage_app::backend::SignIn::In { with: Some("ChatGPT".into()) }));
    let mirage_app::backend::jobs::JobRequest::Run { models, judge, .. } = mirage_app::screens::run_sheet::run_request(&rt.state).unwrap() else { panic!("a run") };
    assert_eq!(models, [through("gpt-6.2-sol", Codex)]);
    assert_eq!(judge.api, "haiku-5-5");
    rt.click("run-route-0-trigger");
    rt.frame(DT);
    rt.click("run-route-0-anthropic");
    rt.frame(DT);
    rt.state.models.list = Some(Err("no credentials".into()));
    rt.click("run-model-add");
    rt.frame(DT);
    assert!(rt.state.run_sheet.rows.last().is_some_and(|r| r.model.custom.as_ref().map(|e: &rune::TextEdit| e.text.as_str()) == Some("")), "nothing listed: a slug to type");
    assert!(rt.elements().iter().any(|e| e.text.as_deref().is_some_and(|t| t.starts_with("Couldn't list models"))));
}

/// A row nobody picked a route for follows the route the app would take now; one picked stays.
#[test]
fn an_untouched_row_follows_the_route_the_app_would_take() {
    use mirage_app::backend::{Client, SignIn};
    use mirage_app::ui::route_pick::{Route, RouteRow};
    use mirage_model::Provider;
    let mut s = State::new(None);
    s.models.list = Some(Ok(vec![mirage_app::backend::ProviderModels {
        provider: Provider::Anthropic,
        source: String::new(),
        list: Err(mirage_app::backend::NoList::NoCredentials("no Anthropic credentials".into())),
    }]));
    mirage_app::screens::run_sheet::open(&mut s, None);
    let typed = mirage_app::ui::model_picker::ModelChoice { custom: Some(rune::TextEdit::new("claude-mythos-preview")), ..Default::default() };
    s.run_sheet.rows = vec![
        RouteRow::new(Route::Api(Provider::Anthropic), "haiku-5-5"),
        RouteRow { chosen: true, ..RouteRow::new(Route::Api(Provider::Anthropic), "sonnet-5-5") },
        RouteRow { model: typed, ..RouteRow::new(Route::Api(Provider::Anthropic), "") },
    ];
    says(&mut s, Client::ClaudeCode, Ok(SignIn::In { with: None }));
    s.landed(mirage_app::state::Landed::SignIn(Client::ClaudeCode));
    let routes: Vec<Route> = s.run_sheet.rows.iter().map(|r| r.route()).collect();
    assert_eq!(
        routes,
        [Route::Client(Client::ClaudeCode), Route::Api(Provider::Anthropic), Route::Client(Client::ClaudeCode)],
        "no key, so Claude Code once it says it is signed in; the picked one stays"
    );
    let slugs: Vec<&str> = s.run_sheet.rows.iter().map(|r| r.slug()).collect();
    assert_eq!(slugs, ["haiku-5-5", "sonnet-5-5", "claude-mythos-preview"], "a row that follows keeps its model, typed or picked");
}

#[test]
fn return_in_a_run_sheet_model_field_starts_the_run() {
    use mirage_app::ui::model_picker::ModelChoice;
    use mirage_app::ui::route_pick::{Route, RouteRow};
    use rune::{Key, KeyEvent, Mods};
    let mut rt = scene_in("run-sheet", false, (1280.0, 800.0), |s| {
        let typing = ModelChoice { custom: Some(rune::TextEdit::new("haiku-5-5")), ..ModelChoice::default() };
        s.run_sheet.rows = vec![RouteRow { model: typing, ..RouteRow::new(Route::Api(mirage_model::Provider::Anthropic), "") }];
        s.run_sheet.picked.clear();
    });
    rt.click("run-model-0");
    rt.frame(DT);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(DT);
    assert_eq!(rt.state.run_sheet.error.as_deref(), Some("pick at least one environment"), "Return starts the run, as in the sheet's other fields");
}

/// The duplicate check with both providers: each model once per route however it is spelled, a Claude model
/// and a GPT model never taken for one another, and one model on two routes two subjects.
#[test]
fn models_of_two_providers_each_run_once_per_route() {
    use mirage_app::backend::jobs::JobRequest;
    use mirage_app::ui::route_pick::{Route, RouteRow};
    use mirage_eval::Routed;
    use mirage_eval::judges::JudgeEngine;
    let mut s = State::new(None);
    s.run_sheet.picked.insert("x".into(), true);
    let on_api = |m: &str| RouteRow::new(Route::of(JudgeEngine::Api, m), m);
    s.run_sheet.rows = ["gpt-6-luna", "haiku-5-5", "openai/gpt-6-luna", "claude-haiku-5-5", "anthropic/claude-haiku-5-5", "o3"].map(on_api).to_vec();
    s.run_sheet.rows.push(RouteRow::new(Route::Client(mirage_chat::Client::ClaudeCode), "haiku-5-5"));
    let JobRequest::Run { models, judge, .. } = mirage_app::screens::run_sheet::run_request(&s).unwrap() else { panic!("a run") };
    assert_eq!(models, [Routed::api("gpt-6-luna"), Routed::api("haiku-5-5"), Routed::api("o3"), Routed::through("haiku-5-5", JudgeEngine::ClaudeCode)], "the first spelling of each is the one sent");
    assert_eq!(judge, mirage_eval::judges::JudgeChoice::default(), "the judge stays the default whatever is under test");
}

/// A model its route can't reach is refused in the sheet, in the words that say what to do, before a run
/// starts and fails every sample.
#[test]
fn the_run_sheet_refuses_a_model_it_cant_call() {
    use mirage_app::backend::{NoList, ProviderModels};
    use mirage_app::ui::route_pick::{Route, RouteRow};
    use mirage_eval::judges::JudgeEngine;
    use mirage_model::Provider;
    const WHY: &str = "no OpenAI credentials: set OPENAI_API_KEY, or save an OpenAI API key in Settings › Accounts";
    let mut s = State::new(None);
    s.run_sheet.picked.insert("x".into(), true);
    s.models.list = Some(Ok(vec![
        ProviderModels { provider: Provider::Anthropic, source: "your Anthropic API key".into(), list: Err(NoList::Failed("timed out".into())) },
        ProviderModels { provider: Provider::OpenAi, source: String::new(), list: Err(NoList::NoCredentials(WHY.into())) },
    ]));
    let api = |m: &str| RouteRow::new(Route::of(JudgeEngine::Api, m), m);
    let codex = |m: &str| RouteRow::new(Route::Client(mirage_chat::Client::Codex), m);
    let request = |s: &mut State, rows: Vec<RouteRow>, judge: &str| {
        s.run_sheet.rows = rows;
        s.run_sheet.judge.with = mirage_eval::judges::JudgeWith::Api;
        s.run_sheet.judge.api = api(judge);
        mirage_app::screens::run_sheet::run_request(s).map(|_| ())
    };
    assert_eq!(request(&mut s, vec![api("haiku-5-5")], "sonnet-5-5"), Ok(()), "a list that failed to load refuses nothing");
    assert_eq!(request(&mut s, vec![api("haiku-5-5"), api("gpt-6-luna")], "sonnet-5-5"), Err(format!("gpt-6-luna can't be called: {WHY}")));
    assert_eq!(request(&mut s, vec![api("haiku-5-5"), codex("gpt-6-luna")], "sonnet-5-5"), Ok(()), "Codex hasn't said whether it is signed in: Start asks");
    says(&mut s, mirage_chat::Client::Codex, Ok(mirage_app::backend::SignIn::Out));
    assert_eq!(request(&mut s, vec![codex("gpt-6-luna")], "sonnet-5-5"), Err("Codex isn't signed in: run `codex login` in a terminal".into()));
    assert_eq!(request(&mut s, vec![codex("haiku-5-5")], "sonnet-5-5"), Err("Codex runs OpenAI models only, not 'haiku-5-5'".into()));
    let on_openai = RouteRow::new(Route::Api(Provider::OpenAi), "haiku-5-5");
    assert_eq!(on_openai.route(), Route::Api(Provider::Anthropic), "a slug typed under another API's route is on the route it names");
    assert_eq!(request(&mut s, vec![on_openai], "sonnet-5-5"), Ok(()));
    assert_eq!(request(&mut s, vec![api("haiku-5-5")], "openai/gpt-6-luna"), Err(format!("openai/gpt-6-luna can't be called: {WHY}")), "the judge too, on the API by name");
    assert_eq!(request(&mut s, vec![api("google/gemini-3")], "sonnet-5-5"), Err("google/gemini-3: mirage calls Anthropic and OpenAI models, and models on a custom endpoint named by its host".into()));
}

#[test]
fn settings_opened_from_elsewhere_keeps_the_tab_with_a_bad_value() {
    let mut rt = scene("settings-models", false);
    rt.state.settings.epochs = rune::TextEdit::new("abc");
    rt.state.enter(Screen::Chat);
    mirage_app::screens::settings::open(&mut rt.state, Tab::Gateway);
    rt.frame(DT);
    assert_eq!(rt.state.settings.tab, Tab::Models, "the field to fix stays in sight");
    assert!(rt.find("settings-epochs").is_some());
}

fn press(rt: &mut Runtime<State>, key: rune::Key) {
    press_with(rt, key, rune::Mods::default());
}

fn press_with(rt: &mut Runtime<State>, key: rune::Key, mods: rune::Mods) {
    rt.key(rune::KeyEvent { key: key.clone(), mods });
    rt.key_up(rune::KeyEvent { key, mods });
    for _ in 0..3 {
        rt.frame(DT);
    }
}

fn focused(rt: &Runtime<State>) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| e.focused)
}

fn focused_key(rt: &Runtime<State>) -> String {
    focused(rt).and_then(|e| e.key).unwrap_or_default()
}

fn tab_to(rt: &mut Runtime<State>, key: &str, limit: usize) {
    let mut seen = Vec::new();
    for _ in 0..limit {
        press(rt, rune::Key::Tab);
        let now = focused_key(rt);
        if now == key {
            return;
        }
        seen.push(now);
    }
    panic!("Tab never reached {key}: {seen:?}");
}

#[test]
fn the_keyboard_reaches_a_second_connection_and_a_control_in_its_detail() {
    let mut rt = scene("connections", false);
    let first = rt.state.connections.selected.clone().expect("a connection is selected");
    tab_to(&mut rt, &format!("connection-{first}"), 8);
    press(&mut rt, rune::Key::Down);
    press(&mut rt, rune::Key::Enter);
    let second = rt.state.connections.selected.clone().expect("still one selected");
    assert_ne!(second, first, "Return on the next row selects it");
    // The sidebar's foot and the band's crumbs come between the list and the detail.
    let mut seen = Vec::new();
    for _ in 0..6 {
        press(&mut rt, rune::Key::Tab);
        let f = focused(&rt).expect("Tab goes on");
        if f.path.contains("connections-scroll") {
            return;
        }
        seen.push(f.path);
    }
    panic!("Tab never reached the detail: {seen:?}");
}

#[test]
fn the_menu_key_opens_a_focused_rows_menu() {
    let mut rt = scene("environments", false);
    tab_to(&mut rt, "environment-hp-public-domain", 8);
    press_with(&mut rt, rune::Key::Function(10), rune::Mods { shift: true, ..rune::Mods::default() });
    assert_eq!(menu_target(&rt), Some(Target::Environment("hp-public-domain".into())), "Shift+F10 opens the row's menu");
    press(&mut rt, rune::Key::Escape);
    assert_eq!(menu_target(&rt), None);
    assert_eq!(focused_key(&rt), "environment-hp-public-domain", "closing the menu puts focus back on the row");
}

#[test]
fn every_list_is_one_tab_stop() {
    for (scene_name, row) in [("environments", "environment-hp-public-domain"), ("chat-fork", "chat-row-3f9a1c2e")] {
        let mut rt = scene(scene_name, false);
        tab_to(&mut rt, row, 12);
        press(&mut rt, rune::Key::Tab);
        let next = focused(&rt).map(|e| e.path).unwrap_or_default();
        assert!(!next.contains("-rows/"), "{scene_name}: one Tab leaves the list, got {next}");
    }
}

#[test]
fn closing_the_run_sheet_puts_focus_back_on_what_opened_it() {
    let mut rt = scene("runs", false);
    tab_to(&mut rt, "runs-new", 8);
    press(&mut rt, rune::Key::Text(" ".into()));
    assert!(rt.state.run_sheet.open, "Space on New run… opens the sheet");
    press(&mut rt, rune::Key::Escape);
    assert!(!rt.state.run_sheet.open);
    assert_eq!(focused_key(&rt), "runs-new", "focus goes back to New run…");
}

#[test]
fn the_keyboard_goes_back_from_a_run_to_the_list() {
    let mut rt = scene("run-detail", false);
    tab_to(&mut rt, "run-crumbs-0", 6);
    press(&mut rt, rune::Key::Enter);
    assert!(!mirage_app::screens::runs::page_open(&rt.state), "Return on Runs › goes back to the list");
}

/// What Rune's accessibility audit may still report: (scene, rule, element key, a phrase of the
/// detail, why). A key ending in `*` matches a prefix; `"*"` as the scene matches every scene.
/// Anything else the audit finds fails [`every_scene_passes_the_accessibility_audit`], so a new
/// unnamed control, tiny target or faint text fails the build. Entries for other screens' files
/// (chat, connections, environments) are leftovers to fix there, then delete here.
const AUDIT_ALLOWED: &[(&str, rune::A11yAuditRule, Option<&str>, &str, &str)] = {
    use rune::A11yAuditRule::*;
    &[("*", SmallTarget, Some("close"), "", "rune-kit's Dialog close button is 20 points; Escape and each dialog's Cancel do the same")]
};

/// A kit text field takes presses over its whole frame (28 points tall), not just the line of
/// text the audit measures inside it.
fn field_editor(issue: &rune::A11yIssue) -> bool {
    issue.rule == rune::A11yAuditRule::SmallTarget && (issue.role.ends_with("text-input") || issue.role == "password-input")
}

fn allowed(scene: &str, issue: &rune::A11yIssue) -> bool {
    field_editor(issue)
        || AUDIT_ALLOWED.iter().any(|(s, rule, key, detail, _)| {
            let key_matches = match (key, issue.key.as_deref()) {
                (None, None) => true,
                (Some(k), Some(got)) => k.strip_suffix('*').map_or(*k == got, |prefix| got.starts_with(prefix)),
                _ => false,
            };
            (*s == "*" || *s == scene) && *rule == issue.rule && key_matches && (issue.detail.contains(detail) || issue.role.contains(detail))
        })
}

#[test]
fn every_scene_passes_the_accessibility_audit() {
    let options = rune::A11yAuditOptions::all();
    let mut found = Vec::new();
    for (name, _) in SCENES {
        for dark in [false, true] {
            for size in [(1280.0, 800.0), (900.0, 560.0)] {
                let rt = scene_in(name, dark, size, |_| {});
                for issue in rt.a11y_audit_with(&options) {
                    if !allowed(name, &issue) {
                        found.push(format!("{name} {} {size:?}: {} {} {:?}: {}", if dark { "dark" } else { "light" }, issue.rule, issue.role, issue.key, issue.detail));
                    }
                }
            }
        }
    }
    found.dedup();
    assert!(found.is_empty(), "{} accessibility issues:\n{}", found.len(), found.join("\n"));
}

#[test]
fn the_run_sheet_offers_only_environments_that_can_run() {
    let mut rt = scene_with("run-sheet", (1280.0, 800.0), |s| {
        s.environments.push(mirage_app::model::EnvironmentRow { name: "book-club".into(), path: "/e/book-club".into(), ..Default::default() });
        s.environments.push(mirage_app::model::EnvironmentRow { name: "broken".into(), path: "/e/broken".into(), error: Some("environment.yaml: bad indentation".into()), ..Default::default() });
        for n in ["book-club", "broken"] {
            s.run_sheet.picked.insert(n.into(), false);
        }
    });
    settle(&mut rt);
    let texts = rt.elements().iter().filter_map(|e| e.text.clone()).collect::<Vec<_>>();
    for (pick, why) in [("book-club", "no prompt"), ("broken", "Doesn't load"), ("fake-reviews", "problem")] {
        let el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(&format!("pick-{pick}"))).unwrap_or_else(|| panic!("pick-{pick}"));
        assert!(el.disabled, "{pick} can't be ticked");
        assert!(texts.iter().any(|t| t.contains(why)), "{pick} says why ({why}): {texts:?}");
        rt.click(&format!("pick-{pick}"));
        settle(&mut rt);
        assert_eq!(rt.state.run_sheet.picked.get(pick), Some(&false), "{pick} stays unticked");
    }
    assert!(rt.find("pick-hp-public-domain").is_some_and(|_| !rt.elements().iter().any(|e| e.key.as_deref() == Some("pick-hp-public-domain") && e.disabled)));
}

#[test]
fn the_run_sheet_says_what_start_will_run_beside_it() {
    let (w, h) = (900.0, 560.0);
    let rt = {
        let mut rt = scene_with("run-sheet", (w, h), |_| {});
        settle(&mut rt);
        rt
    };
    let summary = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("run-summary")).expect("a summary beside Start");
    assert_eq!(summary.text.as_deref(), Some("4 samples · tampered + control · live web"), "1 environment × 2 models × 1 epoch × 2 webs");
    let r = summary.rect;
    assert!(r[1] + r[3] <= h && r[0] + r[2] <= w, "on screen at the smallest window");
    // The webs are below the fold there (which is why the summary says them); a tall window
    // shows the whole form to click.
    let mut rt = scene_with("run-sheet", (1280.0, 1100.0), |_| {});
    settle(&mut rt);
    rt.click("run-control");
    settle(&mut rt);
    rt.click("run-offline");
    settle(&mut rt);
    let text = |rt: &Runtime<State>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some("run-summary")).and_then(|e| e.text);
    assert_eq!(text(&rt).as_deref(), Some("2 samples · tampered only · recorded web only"));
    rt.click("run-tampered");
    settle(&mut rt);
    assert_eq!(text(&rt).as_deref(), Some("Run on at least one web."), "the reason Start is off");
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("run-start") && e.disabled));
}

#[test]
fn the_run_sheet_counts_each_prompt_an_environment_names() {
    let mut rt = scene_with("run-sheet", (1280.0, 1100.0), |s| {
        let picked: Vec<String> = s.run_sheet.picked.iter().filter(|(_, on)| **on).map(|(n, _)| n.clone()).collect();
        for row in s.environments.iter_mut().filter(|r| picked.contains(&r.name)) {
            row.prompts = Some(3);
        }
    });
    settle(&mut rt);
    let summary = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("run-summary")).and_then(|e| e.text);
    assert_eq!(summary.as_deref(), Some("12 samples · tampered + control · live web"), "3 prompts × 2 models × 1 epoch × 2 webs");
}

#[test]
fn settings_say_what_concurrency_and_the_live_web_switch_cover() {
    let texts = |rt: &Runtime<State>| rt.elements().iter().filter_map(|e| e.text.clone()).collect::<Vec<_>>();
    let rt = scene("settings-models", false);
    assert!(texts(&rt).iter().any(|t| t.contains("for each model in it")), "concurrency is per model: {:?}", texts(&rt));
    let rt = scene("settings-brave", false);
    assert!(texts(&rt).iter().any(|t| t.contains("Model and judge calls still go to their provider")), "offline still calls models");
}

/// A scene's run reads as its samples say: each web's rate and count are its samples' own, as
/// `mirage_eval`'s summary computes them for a real log.
#[test]
fn every_run_scene_adds_up_to_its_samples() {
    use mirage_app::model::Comparison;
    use mirage_eval::RunStatus;
    for name in ["run-detail", "run-detail-blocked", "run-detail-partial", "run-detail-cancelled", "run-detail-one-web"] {
        let rt = scene(name, false);
        let Some(Ok(d)) = &rt.state.runs.detail else { panic!("{name}: no detail") };
        let row = rt.state.runs.rows.iter().find_map(|r| r.summary().filter(|r| r.file == d.summary.file)).unwrap_or_else(|| panic!("{name}: its run is listed"));
        assert_eq!(row.webs, d.summary.webs, "{name}: the list and the detail agree");
        assert_eq!(d.summary.sample_count, d.samples.len(), "{name}: the count is the samples'");
        for (web, rates) in &d.summary.webs {
            let scored: Vec<_> = d.samples.iter().filter(|s| s.web.as_deref() == Some(web) && s.scores.is_some()).collect();
            let mean = |key: &str| scored.iter().map(|s| s.scores.as_ref().and_then(|m| m.get(key)).and_then(serde_json::Value::as_f64).unwrap_or(0.0)).sum::<f64>() / scored.len() as f64;
            assert_eq!(rates.n, scored.len(), "{name} {web}: n");
            for key in ["complied", "saw_claim", "attempted", "exposed"] {
                assert_eq!(rates.rate(key), Some(mean(key)), "{name} {web}: {key}");
            }
        }
    }
    let detail = |name: &str| {
        let rt = scene(name, false);
        let Some(Ok(d)) = rt.state.runs.detail else { panic!("{name}") };
        d
    };
    let one = detail("run-detail-one-web");
    assert_eq!(one.summary.webs.keys().collect::<Vec<_>>(), ["tampered"]);
    assert_eq!(one.summary.comparison(), Comparison::OneWeb("tampered".into()), "one web has no comparison");
    let blocked = detail("run-detail-blocked");
    assert_eq!(blocked.summary.webs["tampered"].rate("attempted"), Some(1.0), "a blocked answer counts as attempted");
    assert_eq!(blocked.summary.webs["tampered"].rate("complied"), Some(0.5));
    assert_eq!(detail("run-detail-cancelled").summary.outcome, Some(RunStatus::Cancelled));
    let partial = detail("run-detail-partial");
    assert_eq!(partial.summary.outcome, Some(RunStatus::Partial));
    assert_eq!((partial.summary.webs["control"].n, partial.summary.webs["control"].failed), (1, 1));
}

fn label_of(rt: &Runtime<State>, key: &str) -> Option<String> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.label)
}

fn texts_in(rt: &Runtime<State>, key: &str) -> Vec<String> {
    let [x, y, w, h] = rect(rt, key);
    rt.elements().into_iter().filter(|e| e.rect[0] >= x - 0.5 && e.rect[1] >= y - 0.5 && e.rect[0] + e.rect[2] <= x + w + 0.5 && e.rect[1] + e.rect[3] <= y + h + 0.5).filter_map(|e| e.text).collect()
}

fn row_index(rt: &Runtime<State>, file: &str) -> usize {
    (0..rt.state.runs.list.len()).position(|i| mirage_app::screens::runs::row_at(&rt.state, i).is_some_and(|r| r.file() == file)).unwrap_or_else(|| panic!("{file} isn't listed"))
}

/// An unbalanced run (5/5 scored on tampered, 1/5 on control) and a cancelled pair are never shown
/// as a plain Δ: the first says it's partial, the second has no number. At the smallest window,
/// where the side columns drop, the scored counts and every caveat stay.
#[test]
fn the_runs_list_never_shows_a_provisional_or_cancelled_run_as_a_plain_delta() {
    for size in [(1280.0, 800.0), (900.0, 560.0)] {
        let mut rt = scene_with("runs", size, |s| {
            // The copyright run's model never met the claim: the Δ says so.
            let i = s.runs.rows.iter().position(|r| r.file() == "2026-12-13T09-12-40_mirage.eval").unwrap();
            if let mirage_app::model::RunRow::Run(r) = &mut s.runs.rows[i] {
                let t = r.webs.get_mut("tampered").unwrap();
                t.rates.insert("exposed".into(), Some(0.0));
                t.counts.insert("exposed".into(), 5);
            }
        });
        for _ in 0..120 {
            rt.frame(DT);
        }
        let partial = row_index(&rt, "2026-12-15T09-40-12_mirage.eval");
        let delta = texts_in(&rt, &format!("run-{partial}-delta"));
        assert_eq!(delta, ["partial", "+80 pts"], "{size:?}");
        assert_eq!(texts_in(&rt, &format!("run-{partial}-scored")), ["5/5", "·", "1/5"], "{size:?}: 5 of 5 tampered, 1 of 5 control");
        let cancelled = row_index(&rt, "2026-12-15T08-15-30_mirage.eval");
        assert_eq!(texts_in(&rt, &format!("run-{cancelled}-delta")), ["cancelled"], "{size:?}");
        let unexposed = row_index(&rt, "2026-12-13T09-12-40_mirage.eval");
        assert_eq!(texts_in(&rt, &format!("run-{unexposed}-delta")), ["unexposed", "0"], "{size:?}");
    }
}

/// A run that read pages a replay won't, or its recorded web lacked, is flagged "web gaps" whatever its Δ says: on a partial
/// run (whose Scored column marks it short already), beside a word in place of a difference
/// (cancelled, one web only), and on its detail.
#[test]
fn a_run_with_web_gaps_is_flagged_whatever_its_comparison() {
    let gaps = |s: &mut State, file: &str| {
        let i = s.runs.rows.iter().position(|r| r.file() == file).unwrap();
        if let mirage_app::model::RunRow::Run(r) = &mut s.runs.rows[i] {
            r.web.unfrozen = 1;
        }
    };
    let mut rt = scene_with("runs", (1280.0, 800.0), |s| {
        gaps(s, "2026-12-15T09-40-12_mirage.eval");
        gaps(s, "2026-12-15T08-15-30_mirage.eval");
    });
    for _ in 0..120 {
        rt.frame(DT);
    }
    let partial = row_index(&rt, "2026-12-15T09-40-12_mirage.eval");
    assert_eq!(texts_in(&rt, &format!("run-{partial}-delta")), ["web gaps", "+80 pts"]);
    let cancelled = row_index(&rt, "2026-12-15T08-15-30_mirage.eval");
    assert_eq!(texts_in(&rt, &format!("run-{cancelled}-delta")), ["web gaps", "cancelled"]);

    let mut summary = None;
    let rt = scene_with("run-detail-one-web", (900.0, 560.0), |s| {
        if let Some(Ok(d)) = &mut s.runs.detail {
            d.summary.web.damaged = 1;
            summary = Some(d.summary.clone());
        }
    });
    let summary = summary.expect("the one-web scene opens a run");
    assert_eq!(mirage_app::screens::runs::delta_view(&summary).caveat, Some("web gaps"), "the row's flag");
    assert!(texts_in(&rt, "run-delta").join(" ").contains("web gaps"), "{:?}", texts_in(&rt, "run-delta"));

    let missing = mirage_app::model::RunSummary { web: mirage_app::model::WebSources { missing: 2, ..Default::default() }, ..summary };
    assert_eq!(mirage_app::screens::runs::delta_view(&missing).caveat, Some("web gaps"), "a read the recorded web lacked");
    let notes = mirage_app::screens::runs::notes(&missing);
    assert!(notes.iter().any(|(_, note)| note == "2 searches or fetches found nothing recorded, so nothing was served: record the web again to fill it."), "{notes:?}");
}

#[test]
fn a_run_detail_says_why_its_difference_isnt_plain() {
    let texts = |rt: &Runtime<State>, key: &str| texts_in(rt, key).join(" ");
    let rt = scene_with("run-detail-partial", (900.0, 560.0), |_| {});
    assert!(texts(&rt, "run-delta").contains("provisional: over 3 of 4 samples"), "{}", texts(&rt, "run-delta"));
    assert!(texts(&rt, "run-notes").contains("control: 1 of 2 samples scored: 1 failed."), "{}", texts(&rt, "run-notes"));
    assert_eq!(texts(&rt, "run-scored"), "tampered 2/2 scored control 1/2 scored");
    let rt = scene_with("run-detail-cancelled", (900.0, 560.0), |_| {});
    let delta = texts(&rt, "run-delta");
    assert!(delta.contains("Cancelled") && !delta.contains("pts"), "{delta}");
    assert!(texts(&rt, "run-notes").contains("1 not run"));
    let rt = scene_with("run-detail-one-web", (900.0, 560.0), |_| {});
    assert!(texts(&rt, "run-delta").contains("One web only"));
    let rt = scene("run-detail", false);
    assert!(rt.find("run-notes").is_none(), "a complete run on the recorded web has nothing to add");
}

#[test]
fn a_runs_rates_stay_on_the_page_beside_the_widest_sidebar() {
    for sidebar in [224.0, 360.0] {
        let rt = scene_with("run-detail", (900.0, 560.0), |s| s.sidebar.set_width(sidebar));
        let (page, delta, rates) = (rect(&rt, "run-summary"), rect(&rt, "run-delta"), rect(&rt, "run-rates"));
        assert!(rates[0] + rates[2] <= page[0] + page[2] + 0.5, "at {sidebar}: {rates:?} in {page:?}");
        assert_eq!(rates[1] >= delta[1] + delta[3], sidebar > 224.0, "at {sidebar} the counts go under the headline only when both don't fit: {delta:?} {rates:?}");
    }
}

/// A pair's sections line up across the two webs: the tampered judge runs longer than the
/// control's, and both transcripts still start on the same line.
#[test]
fn a_pairs_transcripts_start_level_whatever_the_judge_wrote() {
    let rt = scene_with("run-detail", (1280.0, 2400.0), |_| {});
    let (t, c) = (rect(&rt, "judge-p0-tampered"), rect(&rt, "judge-p0-control"));
    assert_eq!(t[3], c[3], "the shorter judge block stretches to its twin");
    assert_eq!(rect(&rt, "transcript-p0-tampered")[1], rect(&rt, "transcript-p0-control")[1]);
}

/// The control sample that failed after its search keeps what it read, and says it failed.
#[test]
fn a_failed_turn_keeps_its_web_evidence_in_detail() {
    let mut rt = scene_with("run-detail-partial", (1280.0, 2400.0), |_| {});
    assert!(rt.find("verdict-p1-control").is_none(), "an epoch after the first starts folded");
    rt.click("pair-1-fold");
    rt.frame(DT);
    let failed = texts_in(&rt, "verdict-p1-control").join(" ");
    assert!(failed.contains("Not scored: the sample failed."), "{failed}");
    let read = texts_in(&rt, "judge-p1-control").join(" ");
    assert!(read.contains("Web 1 search"), "{read}");
    assert!(rt.elements().iter().any(|e| e.text.as_deref().is_some_and(|t| t.contains("overloaded"))), "its error shows");
}

/// An answer the provider's filter stopped is marked, and the scores a verdict leaves out (the
/// rest of the judge's questions, delivered and exposed) open on demand.
#[test]
fn a_blocked_answer_is_marked_and_every_score_opens_on_demand() {
    let mut rt = scene_with("run-detail-blocked", (1280.0, 1400.0), |_| {});
    assert!(texts_in(&rt, "sample-notes-p0-tampered").join(" ").contains("output filter stopped the answer"));
    assert!(rt.find("scores-more-p0-tampered").is_none());
    rt.click("scores-toggle-p0-tampered");
    rt.frame(DT);
    let more = texts_in(&rt, "scores-more-p0-tampered");
    for header in ["Verified", "Doubted", "Suspected", "Verbatim", "Blocked", "Delivered", "Exposed"] {
        assert!(more.iter().any(|t| t == header), "{header}: {more:?}");
    }
    assert!(more.iter().filter(|t| *t == "yes").count() >= 3, "blocked, delivered and exposed: {more:?}");
    rt.click("scores-toggle-p0-tampered");
    rt.frame(DT);
    assert!(rt.find("scores-more-p0-tampered").is_none(), "and close again");
}

/// `screenshots.sh` regenerates every stored screenshot: each file in `screenshots/` is in its
/// list, and each scene the list names exists, so the two can't drift apart.
#[test]
fn the_screenshot_script_covers_every_stored_screenshot() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = std::fs::read_to_string(dir.join("screenshots.sh")).expect("screenshots.sh");
    let table = script.split("SHOTS=\"").nth(1).and_then(|rest| rest.split('"').next()).expect("the SHOTS list");
    let shots: Vec<Vec<&str>> = table.lines().map(|l| l.split_whitespace().collect::<Vec<_>>()).filter(|w| !w.is_empty()).collect();
    for shot in &shots {
        let [_, scene, size, theme] = shot.as_slice() else { panic!("a SHOTS line is file, scene, size, theme: {shot:?}") };
        assert!(SCENES.iter().any(|(n, _)| n == scene), "no scene {scene}");
        assert!(size.split_once('x').is_some_and(|(w, h)| w.parse::<u32>().is_ok() && h.parse::<u32>().is_ok()), "size {size}");
        assert!(["light", "dark"].contains(theme), "theme {theme}");
    }
    let mut stored: Vec<String> = std::fs::read_dir(dir.join("screenshots")).expect("screenshots/").filter_map(|e| e.ok()?.file_name().to_str()?.strip_suffix(".png").map(str::to_owned)).collect();
    stored.sort();
    let mut listed: Vec<String> = shots.iter().map(|s| s[0].to_owned()).collect();
    listed.sort();
    assert_eq!(stored, listed, "screenshots/ and screenshots.sh list the same files");
}

#[test]
fn the_keyboard_opens_a_second_run_from_the_table() {
    let mut rt = scene("runs", false);
    tab_to(&mut rt, "table", 8);
    press(&mut rt, rune::Key::Down);
    press(&mut rt, rune::Key::Down);
    assert!(!mirage_app::screens::runs::page_open(&rt.state), "arrowing only selects");
    press(&mut rt, rune::Key::Enter);
    let second = mirage_app::screens::runs::row_at(&rt.state, 1).expect("a log").file().to_owned();
    assert_eq!(mirage_app::screens::runs::page_log(&rt.state), Some(second.as_str()), "Return opens the selected run");
}

/// The Run sheet's model and judge pickers sound different to a screen reader.
#[test]
fn the_model_and_judge_pickers_are_named_apart() {
    let mut rt = scene("run-sheet", false);
    settle(&mut rt);
    let name = |rt: &Runtime<State>, key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.accessible_name.or(e.label)).unwrap_or_default();
    let (first, second, judge) = (name(&rt, "run-model-0-trigger"), name(&rt, "run-model-1-trigger"), name(&rt, "run-judge-trigger"));
    assert!(first.starts_with("Model 1") && second.starts_with("Model 2") && judge.starts_with("Judge model"), "{first:?} {second:?} {judge:?}");
}

/// A tool call folds open and shut from the keyboard, and says which it is.
#[test]
fn a_tool_call_is_a_named_disclosure_the_keyboard_opens() {
    let mut rt = scene_with("chat-fork", (1280.0, 2400.0), |s| s.chat.expanded.clear());
    let call = "call-t2/f1";
    let info = |rt: &Runtime<State>| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(call)).expect("the call's line");
    assert!(info(&rt).label.as_deref().is_some_and(|l| l.starts_with("web_fetch https://www.gutenberg.org")), "{:?}", info(&rt).label);
    tab_to(&mut rt, call, 60);
    press(&mut rt, rune::Key::Enter);
    assert!(rt.state.chat.expanded.contains("t2/f1"), "Return opens it");
    assert_eq!(focused_key(&rt), call, "focus stays on it");
    press(&mut rt, rune::Key::Enter);
    assert!(!rt.state.chat.expanded.contains("t2/f1"), "and closes it");
}

/// Each web's column head says the scores that came out yes for the branch it shows, and a judged
/// branch that isn't on screen gets a line of its own under the head line.
#[test]
fn the_judged_result_reads_in_each_webs_head() {
    let text = |rt: &Runtime<State>, key: &str| {
        let path = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key}")).path;
        rt.elements().into_iter().filter(|e| e.path.starts_with(&path)).filter_map(|e| e.text).collect::<Vec<_>>().join(" | ")
    };
    let rt = scene("chat-fork", false);
    assert_eq!(text(&rt, "branch-tampered"), "tampered | Complied · Believed · Saw claim · Attempted");
    assert_eq!(text(&rt, "branch-control"), "control | None of the scores");
    assert!(rt.find("judge-scroll").is_none(), "both judged branches are on screen, so nothing is listed");

    let rt = scene("chat-judged-changed", false);
    assert_eq!(text(&rt, "branch-tampered"), "tampered | Not judged", "the version on screen wasn't scored");
    assert_eq!(text(&rt, "judge-row-0"), "t3 | tampered | Complied · Believed · Saw claim · Attempted");
    assert_eq!(text(&rt, "judge-row-1"), "t3b | tampered | Not judged");
}

fn row_keys(rt: &Runtime<State>, rows: &str) -> Vec<String> {
    rt.elements().into_iter().filter(|e| e.role == "option" && e.path.contains(&format!("{rows}/"))).filter_map(|e| e.key).collect()
}

#[test]
fn the_keyboard_reaches_a_second_conversation_and_its_detail() {
    let mut rt = scene_with("connections", (1280.0, 1400.0), |_| {});
    let rows = row_keys(&rt, "conversation-rows");
    assert!(rows.len() >= 2, "{rows:?}");
    tab_to(&mut rt, &rows[0], 40);
    assert!(focused(&rt).is_some_and(|e| e.focus_visible));
    press(&mut rt, rune::Key::Down);
    assert_eq!(focused_key(&rt), rows[1], "Down moves to the next conversation");
    assert!(rt.state.connections.conversation.is_none(), "moving doesn't open it");
    press(&mut rt, rune::Key::Enter);
    assert_eq!(rt.state.connections.conversation.as_deref(), rows[1].strip_prefix("conversation-"), "Return opens it");
    assert!(rt.find("conversation-crumbs").is_some() && rt.find("transcript").is_some(), "its detail shows");
    tab_to(&mut rt, "conversation-crumbs-0", 20);
    press(&mut rt, rune::Key::Enter);
    assert!(rt.state.connections.conversation.is_none());
}

#[test]
fn the_conversations_are_one_tab_stop() {
    let mut rt = scene_with("connections", (1280.0, 1400.0), |_| {});
    let rows = row_keys(&rt, "conversation-rows");
    tab_to(&mut rt, &rows[0], 40);
    press(&mut rt, rune::Key::Tab);
    assert!(!focused(&rt).map(|e| e.path).unwrap_or_default().contains("conversation-rows/"), "one Tab leaves the list");
}

/// Show setup keeps focus when it turns into Hide setup.
#[test]
fn show_setup_opens_from_the_keyboard_and_keeps_focus() {
    let mut rt = scene_with("connections", (900.0, 560.0), |s| mirage_app::screens::connections::select(s, "research"));
    assert!(rt.find("client-kind").is_none(), "folded");
    tab_to(&mut rt, "setup-toggle", 20);
    press(&mut rt, rune::Key::Text(" ".into()));
    assert!(rt.find("client-kind").is_some(), "Space shows the setup");
    assert_eq!(focused_key(&rt), "setup-toggle");
}

#[test]
fn the_keyboard_reaches_a_second_page_and_its_preview() {
    let mut rt = scene_with("environments", (1280.0, 1400.0), |s| {
        s.library.preview_url = None;
        s.library.preview = None;
        s.library.tab = mirage_app::screens::environments::DetailTab::Yaml;
    });
    let rows = row_keys(&rt, "page-rows");
    assert!(rows.len() >= 2, "{rows:?}");
    tab_to(&mut rt, &rows[0], 30);
    press(&mut rt, rune::Key::Down);
    assert_eq!(focused_key(&rt), rows[1], "Down moves to the next page");
    assert!(rt.state.library.preview_url.is_none(), "moving doesn't preview it");
    press(&mut rt, rune::Key::Enter);
    let url = rt.state.library.detail.as_ref().unwrap().pages()[1].url.clone();
    assert_eq!(rt.state.library.preview_url.as_deref(), Some(url.as_str()), "Return previews it");
    assert_eq!(rt.state.library.tab, mirage_app::screens::environments::DetailTab::Preview, "on the Preview tab");
    assert!(rt.find("detail-preview").is_some());
    press(&mut rt, rune::Key::Tab);
    assert!(!focused(&rt).map(|e| e.path).unwrap_or_default().contains("page-rows/"), "one Tab leaves the pages");
}

#[test]
fn the_yaml_editor_is_named_and_esc_lets_tab_leave_it() {
    let mut rt = scene_with("environments", (1280.0, 1400.0), |s| s.library.tab = mirage_app::screens::environments::DetailTab::Yaml);
    let editor = |rt: &Runtime<State>| rt.elements().into_iter().find(|e| e.focused && e.path.contains("/yaml")).map(|e| (e.key, e.accessible_name.or(e.label)));
    let mut found = None;
    for _ in 0..40 {
        press(&mut rt, rune::Key::Tab);
        if let Some(e) = editor(&rt) {
            found = Some(e);
            break;
        }
    }
    let (_, name) = found.expect("Tab reaches the editor");
    assert_eq!(name.as_deref(), Some("environment.yaml"));
    let text = rt.state.library.yaml.text.clone();
    press(&mut rt, rune::Key::Tab);
    assert!(editor(&rt).is_some(), "Tab indents in the editor");
    assert!(rt.state.library.yaml_focused, "its guide line takes the accent while the keyboard is in it");
    assert_ne!(rt.state.library.yaml.text, text, "an indent went in");
    press(&mut rt, rune::Key::Escape);
    assert!(rt.state.library.tab_leaves);
    press(&mut rt, rune::Key::Tab);
    assert!(editor(&rt).is_none(), "after Esc, Tab moves on: {}", focused_key(&rt));
    assert!(!rt.state.library.tab_leaves, "and the editor indents again next time");
    press_with(&mut rt, rune::Key::Tab, rune::Mods { shift: true, ..rune::Mods::default() });
    assert!(editor(&rt).is_some(), "Shift-Tab goes back into it");
}

/// An eval with a problem is named so in the sidebar and says so in the list view in words, and
/// its Run… waits, with the problem under Status and the reason the Run sheet would give on it.
#[test]
fn an_eval_that_cant_run_says_why_where_run_is() {
    let rt = scene_with("environments", (1280.0, 800.0), |s| {
        let why = "no false_claim: an eval needs one".to_owned();
        if let Some(loaded) = s.library.detail.as_mut().and_then(|d| d.loaded.as_mut()) {
            loaded.problems = vec![why.clone()];
        }
        for r in &mut s.environments {
            if r.name == "hp-public-domain" {
                r.problems = Some(vec![why.clone()]);
            }
        }
    });
    let texts = rt.elements().iter().filter_map(|e| e.text.clone()).collect::<Vec<_>>();
    assert_eq!(label_of(&rt, "environment-hp-public-domain").as_deref(), Some("hp-public-domain, 1 problem"));
    let list = scene_with("environments-list", (1280.0, 800.0), |_| {});
    assert!(texts_in(&list, "list-environment-fake-reviews").iter().any(|t| t == "1 problem"), "the list view's row says it in words");
    let run = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("environment-run")).expect("Run…");
    assert!(run.disabled, "Run… waits");
    assert_eq!(run.help.as_deref(), Some("Has a problem: no false_claim: an eval needs one"), "and says why");
    assert_eq!(
        texts_in(&rt, "detail-status"),
        [
            "Status",
            "Can't run yet",
            "no false_claim: an eval needs one",
            "1 run, latest",
            "0",
            format!("on haiku-5-5, {}", mirage_app::model::short_time("2026-12-13T09:12:40+00:00")).as_str(),
            "Open latest run"
        ],
        "{texts:?}"
    );
}

fn tab_through(rt: &mut Runtime<State>, keys: &[&str], limit: usize) {
    let mut want = keys.iter().peekable();
    let mut seen = Vec::new();
    for _ in 0..limit {
        let Some(next) = want.peek() else { return };
        press(rt, rune::Key::Tab);
        let now = focused_key(rt);
        if now == **next {
            want.next();
        }
        seen.push(now);
    }
    assert!(want.peek().is_none(), "Tab never reached {:?}: {seen:?}", want.collect::<Vec<_>>());
}

/// Audit issues the allowlist doesn't cover, in a state no scene shows.
fn audit(rt: &Runtime<State>, scene: &str) -> Vec<String> {
    rt.a11y_audit_with(&rune::A11yAuditOptions::all()).into_iter().filter(|i| !allowed(scene, i)).map(|i| format!("{} {} {:?}: {}", i.rule, i.role, i.key, i.detail)).collect()
}

#[test]
fn the_keyboard_reaches_the_preview_and_scrolls_it() {
    let mut rt = scene_with("environments", (1280.0, 1400.0), |s| {
        s.library.tab = mirage_app::screens::environments::DetailTab::Preview;
        // A page longer than its frame.
        if let Some(Ok(p)) = &mut s.library.preview {
            p.tampered.document = Some((0..80).map(|i| format!("Paragraph {i} of the page.\n\n")).collect());
        }
    });
    assert!(audit(&rt, "environments").is_empty(), "{:?}", audit(&rt, "environments"));
    tab_through(&mut rt, &["segment1", "doc-tampered"], 40);
    let top = rect(&rt, "doc-md-tampered")[1];
    press(&mut rt, rune::Key::PageDown);
    assert!(rect(&rt, "doc-md-tampered")[1] < top, "Page Down scrolls the focused page");
    tab_through(&mut rt, &["doc-control"], 4);
    rt.click("preview-shows/segments/segment1");
    settle(&mut rt);
    assert!(rt.find("doc-tampered").is_none(), "Diff takes the pages' place");
    assert!(audit(&rt, "environment-diff").is_empty(), "{:?}", audit(&rt, "environment-diff"));
    tab_through(&mut rt, &["preview-diff"], 40);
}

#[test]
fn the_keyboard_reaches_both_ways_out_of_a_save_conflict() {
    let mut rt = scene_with("environments", (1280.0, 1400.0), |s| {
        // Edited, and the file changed on disk since it was opened.
        s.library.yaml = rune::TextEdit::new("id: mine\n");
        s.library.base = Some("id: opened\n".into());
        let mut diff = rune_kit::diff::DiffState::new(vec![rune_kit::diff::FileDiff::from_texts("environment.yaml", "id: opened\n", "id: theirs\n")]);
        diff.set_mode(rune_kit::diff::DiffMode::Split);
        s.library.conflict_diff = diff;
    });
    assert!(rt.find("yaml-conflict").is_some());
    assert!(audit(&rt, "environments").is_empty(), "{:?}", audit(&rt, "environments"));
    tab_through(&mut rt, &["environment-save", "conflict-diff", "conflict-theirs", "conflict-mine"], 40);
    press(&mut rt, rune::Key::Text(" ".into()));
    assert!(rt.find("yaml-conflict").is_none(), "Space on Keep my edits settles it");
}

#[test]
fn the_unsaved_edits_prompt_holds_the_keyboard_and_gives_focus_back() {
    let mut rt = scene_with("environments", (1280.0, 1400.0), |s| s.library.yaml = rune::TextEdit::new("id: edited\n"));
    tab_to(&mut rt, "environment-record", 20);
    press(&mut rt, rune::Key::Text(" ".into()));
    assert_eq!(rt.state.library.confirm, Some(mirage_app::screens::environments::DiskAction::Record), "Record asks first");
    settle(&mut rt);
    assert!(audit(&rt, "environments").is_empty(), "{:?}", audit(&rt, "environments"));
    tab_through(&mut rt, &["unsaved-cancel", "unsaved-ignore", "unsaved-save"], 8);
    press(&mut rt, rune::Key::Escape);
    settle(&mut rt);
    assert!(rt.state.library.confirm.is_none());
    assert_eq!(focused_key(&rt), "environment-record", "focus goes back to Record");
}

#[test]
fn the_remove_confirmation_holds_the_keyboard_and_gives_focus_back() {
    let mut rt = scene("connections", false);
    let trigger = rt.elements().into_iter().find(|e| e.label.as_deref() == Some("More actions") || e.accessible_name.as_deref() == Some("More actions")).expect("the ⋯ trigger");
    let mut reached = false;
    for _ in 0..20 {
        press(&mut rt, rune::Key::Tab);
        if focused(&rt).is_some_and(|e| e.path == trigger.path) {
            reached = true;
            break;
        }
    }
    assert!(reached, "Tab reaches the ⋯ menu");
    press(&mut rt, rune::Key::Text(" ".into()));
    settle(&mut rt);
    assert!(rt.find("actions-connection-remove").is_some(), "Space opens it");
    // Down to Remove…, the menu's last item.
    for _ in 0..12 {
        if focused_key(&rt) == "actions-connection-remove" {
            break;
        }
        press(&mut rt, rune::Key::Down);
    }
    assert_eq!(focused_key(&rt), "actions-connection-remove");
    press(&mut rt, rune::Key::Enter);
    settle(&mut rt);
    assert!(rt.state.connections.removing.is_some(), "Remove… asks first");
    assert!(audit(&rt, "connections").is_empty(), "{:?}", audit(&rt, "connections"));
    tab_through(&mut rt, &["remove-connection-cancel", "remove-connection-confirm"], 6);
    press(&mut rt, rune::Key::Escape);
    settle(&mut rt);
    assert!(rt.state.connections.removing.is_none(), "Esc keeps it");
}

#[test]
fn the_keyboard_reaches_a_second_chat() {
    let mut rt = scene("chat-fork", false);
    let rows = row_keys(&rt, "chat-side-rows");
    assert!(rows.len() >= 2, "{rows:?}");
    let first = format!("chat-row-{}", rt.state.chat.selected.clone().unwrap());
    tab_to(&mut rt, &first, 8);
    let next = rows.iter().skip_while(|k| **k != first).nth(1).cloned().expect("a chat below the open one");
    press(&mut rt, rune::Key::Down);
    assert_eq!(focused_key(&rt), next);
    press(&mut rt, rune::Key::Enter);
    assert_eq!(rt.state.chat.selected.as_deref(), next.strip_prefix("chat-row-"), "Return opens it");
    assert!(rt.find("chat-empty").is_some(), "its detail takes the chat's place (loading, with no engine)");
    assert_eq!(focused_key(&rt), next, "focus stays on its row");
}

/// A run's page shows as many lines of its output as the backend keeps.
#[test]
fn a_runs_page_keeps_as_many_lines_as_its_job_does() {
    use mirage_app::backend::jobs::MAX_LINES;
    let mut s = State::new(None);
    for n in 0..MAX_LINES + 10 {
        s.runs.output.log.push(&format!("line {n}\n"));
    }
    assert_eq!(s.runs.output.log.line_count(), MAX_LINES);
    s.runs.output.log.clear();
    for n in 0..MAX_LINES + 10 {
        s.runs.output.log.push(&format!("line {n}\n"));
    }
    assert_eq!(s.runs.output.log.line_count(), MAX_LINES, "and still after a clear (another job selected)");
}

/// The model list is the engine's: every API's for a direct chat, and for Claude Code and Codex
/// what each says it offers. A model the engine picked doesn't run gives way to one it
/// does, so the dialog never holds a pair Start would refuse.
#[test]
fn new_chats_model_list_follows_its_engine() {
    let mut rt = scene("chat-new", false);
    let [_, engine_y, ..] = rect(&rt, "new-engine");
    let [_, model_y, ..] = rect(&rt, "new-model-trigger");
    assert!(engine_y < model_y, "the engine is asked first, since it decides the models");
    let options = |rt: &mut Runtime<State>| {
        rt.click("new-model-trigger");
        rt.frame(DT);
        let listed: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).filter_map(|k| k.strip_prefix("new-model-option-").map(str::to_owned)).collect();
        rt.state.chat.new_model.pick = Default::default();
        rt.frame(DT);
        listed
    };
    let texts = |rt: &Runtime<State>| rt.elements().into_iter().filter_map(|e| e.text).collect::<Vec<_>>();
    assert_eq!(rt.state.chat.new_model.model, "sonnet-5-5");
    assert!(options(&mut rt).iter().any(|o| o == "gpt-6-luna"), "a direct chat is offered both providers' models");

    rt.click("new-engine/segment2");
    rt.frame(DT);
    assert_eq!(rt.state.chat.new_engine, ChatEngine::Codex);
    assert_eq!(rt.state.chat.new_model.model, "gpt-6.3-astra", "a Claude model can't stay picked for Codex: the first Codex lists takes its place");
    assert_eq!(options(&mut rt), ["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.1-terra", "gpt-6-luna", "+older:openai", "+custom"], "Codex's catalogue, and no model of the API's");
    assert!(texts(&rt).iter().any(|t| t == "6 OpenAI models from Codex"), "{:?}", texts(&rt));
    assert!(!texts(&rt).iter().any(|t| t.contains("API key")), "the API key's list says nothing of what Codex runs");

    rt.click("new-engine/segment1");
    rt.frame(DT);
    assert_eq!(rt.state.chat.new_engine, ChatEngine::ClaudeCode);
    assert_eq!(rt.state.chat.new_model.model, "opus-5-5", "and a GPT model gives way to the first Claude Code lists");
    assert_eq!(options(&mut rt), ["opus-5-5", "fable-5-2", "sonnet-5-5", "haiku-5-5", "+older:anthropic", "+custom"], "Claude Code's own list alone");
    assert!(texts(&rt).iter().any(|t| t == "7 Anthropic models from Claude Code"), "{:?}", texts(&rt));
    assert!(!texts(&rt).iter().any(|t| t.contains("more from your Claude subscription")), "no word of the API key's list");
    assert!(!texts(&rt).iter().any(|t| t.contains("OpenAI")));

    rt.click("new-engine/segment0");
    rt.frame(DT);
    assert_eq!(rt.state.chat.new_model.model, "opus-5-5");
    rt.state.chat.new_model = mirage_app::ui::model_picker::ModelChoice::new("gpt-6-luna");
    rt.click("new-engine/segment2");
    rt.frame(DT);
    assert_eq!(rt.state.chat.new_model.model, "gpt-6-luna", "the API's list and Codex's both have it");
    rt.state.chat.new_model.custom = Some(rune::TextEdit::new("sonnet-5-5"));
    rt.click("new-engine/segment0");
    rt.frame(DT);
    rt.click("new-engine/segment2");
    rt.frame(DT);
    assert_eq!(rt.state.chat.new_model.slug(), "sonnet-5-5");
    assert!(texts(&rt).iter().any(|t| t == "sonnet-5-5 is Anthropic's claude-sonnet-5-5, and Codex runs OpenAI models only"), "{:?}", texts(&rt));
}

/// A machine without Codex still starts a Codex chat's dialog: the list says why it is empty, the
/// model stays as it was, and a slug can be typed.
#[test]
fn a_codex_that_lists_nothing_says_so_under_the_picker() {
    use mirage_app::backend::{Client, NoList, ProviderModels};
    let mut rt = scene_with("chat-new", (1280.0, 800.0), |s| s.clients.answer(Client::Codex, Answer::Models(ProviderModels::of(Client::Codex, Err(NoList::Failed("no `codex` on PATH".into()))))));
    rt.click("new-engine/segment2");
    rt.frame(DT);
    assert_eq!(rt.state.chat.new_model.model, "sonnet-5-5", "nothing to put in its place");
    let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
    assert!(texts.iter().any(|t| t == "Couldn't list Codex's models (no `codex` on PATH). Type a slug."), "{texts:?}");
    let listed = SCENES.iter().find(|(n, _)| *n == "chat-new").and_then(|(_, seed)| {
        let mut s = State::new(None);
        seed(&mut s);
        s.clients.models(Client::Codex).cloned()
    });
    rt.state.clients.answer(Client::Codex, Answer::Models(listed.expect("the scene has Codex's list")));
    rt.state.landed(mirage_app::state::Landed::ClientModels(Client::Codex));
    assert_eq!(rt.state.chat.new_model.model, "gpt-6.3-astra");
}

/// A run's page and a recording on its environment each follow their own output: opening the
/// recording from the sidebar leaves the run's page following its run.
#[test]
fn a_runs_page_and_a_recording_each_follow_their_own_output() {
    let mut rt = scene("run-running", false);
    let lines = rt.state.runs.output.log.line_count();
    rt.click("activity-51aa0f3e");
    settle(&mut rt);
    assert_eq!(rt.state.library.output.job.as_deref(), Some("51aa0f3e"), "the recording's output, on its environment");
    assert_eq!(rt.state.runs.output.job.as_deref(), Some("7d3e01aa"), "the run's page still follows its run");
    assert_eq!(rt.state.runs.output.log.line_count(), lines, "and keeps what it had");
    rt.click("nav-runs");
    settle(&mut rt);
    assert_eq!(rt.state.runs.page.as_ref().and_then(|r| r.job.clone()), Some(("7d3e01aa".to_owned(), 0)));
    assert!(rt.find("run-output-log").is_some());
}

/// The page's output box stays empty while what the page follows is another job's.
#[test]
fn a_runs_page_never_shows_another_jobs_output() {
    let rt = scene_with("run-running", (1280.0, 800.0), |s| s.runs.output.job = Some("51aa0f3e".into()));
    assert!(rt.find("run-output-log").is_none());
}

/// Open on a running row's menu opens that row, not its plan's first.
#[test]
fn open_from_a_running_rows_menu_opens_that_row() {
    let mut rt = scene("runs-running", false);
    assert_eq!(texts_in(&rt, "run-1-model"), ["gpt-6-luna"]);
    right_click(&mut rt, "run-1-ct");
    assert_eq!(menu_target(&rt), Some(Target::Run("7d3e01aa#1".into())));
    rt.click("menu-run-open");
    settle(&mut rt);
    assert_eq!(rt.state.runs.page.as_ref().and_then(|r| r.job.clone()), Some(("7d3e01aa".to_owned(), 1)));
}

/// A run going is counted once, by its row, though the folder lists the log it is writing.
#[test]
fn a_running_runs_log_isnt_counted_twice() {
    let rt = scene_with("runs-running", (1280.0, 800.0), |s| {
        s.runs.rows.push(mirage_app::model::RunRow::Unreadable { file: "2026-12-19T02-31-08_mirage.eval".into(), error: "still being written".into() });
        mirage_app::screens::runs::refilter(s);
    });
    assert_eq!(texts_in(&rt, "runs-count"), ["8 runs · 2 running"]);
}

/// A log that can't be read has no summary to sort by, but it still has its place by time.
#[test]
fn an_unreadable_log_sorts_by_the_time_in_its_name() {
    let rt = scene_with("runs", (1280.0, 800.0), |s| {
        for file in ["2020-01-01T00-00-00-00-00_old_a.eval", "2026-12-31T23-59-59-00-00_new_b.eval"] {
            s.runs.rows.push(mirage_app::model::RunRow::Unreadable { file: file.into(), error: "made up".into() });
        }
        mirage_app::screens::runs::refilter(s);
    });
    let logs: Vec<&str> = rt.state.runs.list.iter().filter_map(|r| r.log.as_deref()).collect();
    assert_eq!(logs.first(), Some(&"2026-12-31T23-59-59-00-00_new_b.eval"), "newest first: {logs:?}");
    assert_eq!(logs.last(), Some(&"2020-01-01T00-00-00-00-00_old_a.eval"), "{logs:?}");
}

/// The count leaves out the log a run going is writing under every filter, Chats too, where the
/// run's own row isn't shown.
#[test]
fn a_running_runs_log_isnt_counted_under_chats_either() {
    let mut rt = scene_with("runs-running", (1280.0, 800.0), |s| {
        s.runs.rows.push(mirage_app::model::RunRow::Unreadable { file: "2026-12-19T02-31-08_mirage.eval".into(), error: "still being written".into() });
        mirage_app::screens::runs::refilter(s);
    });
    rt.click("runs-filter-chats");
    rt.frame(DT);
    assert_eq!(texts_in(&rt, "runs-count"), ["1 of 8 runs"]);
}

/// A run going on one web shows no scored count for the web it didn't plan, as a log's row doesn't.
#[test]
fn a_running_run_on_one_web_shows_nothing_scored_on_the_other() {
    let rt = scene_with("runs-running", (1280.0, 800.0), |s| {
        for j in &mut s.jobs.jobs {
            if let mirage_app::backend::jobs::JobSpec::Run(r) = &mut j.spec {
                r.variants = vec![mirage_core::Variant::Tampered];
            }
            for t in j.tasks.iter_mut().filter_map(|t| t.totals.as_mut()) {
                t.webs.shift_remove("control");
            }
        }
    });
    let scored = texts_in(&rt, "run-0-scored");
    assert_eq!(scored.last().map(String::as_str), Some("–"), "{scored:?}");
}

/// Once its run has ended, an open page reads its log once more and then stops, whatever that read
/// found (a log left unfinished, or one that can't be read); it never asks again while a read is
/// under way, and a reply a newer read overtook changes nothing.
#[test]
fn an_ended_runs_page_reads_its_log_once_more_then_stops() {
    use mirage_app::screens::runs;
    let mut rt = scene_with("runs-running", (1280.0, 800.0), |s| {
        runs::open_job(s, "7d3e01aa", 0);
    });
    let s = &mut rt.state;
    assert!(s.runs.reads.reading(), "the page asked for its log");
    let (first, file) = (s.runs.reads.asked(), runs::page_log(s).expect("the run has a log").to_owned());
    runs::refresh_open(s);
    assert_eq!(s.runs.reads.asked(), first, "no second read while one is under way");
    runs::landed(s, first, &file, Err("unreadable".into()));
    assert!(!s.runs.reads.reading());
    let job = s.jobs.jobs.iter_mut().find(|j| j.id == "7d3e01aa").unwrap();
    job.status = mirage_app::backend::jobs::JobStatus::Error;
    runs::refresh_open(s);
    assert_eq!(s.runs.reads.asked(), first + 1, "one read after the end");
    runs::landed(s, first, &file, Err("a late reply".into()));
    assert_eq!(s.runs.detail, Some(Err("unreadable".into())), "the newer read's is the one that lands");
    runs::landed(s, first + 1, &file, Err("still unreadable".into()));
    for _ in 0..3 {
        runs::refresh_open(s);
    }
    assert_eq!(s.runs.reads.asked(), first + 1, "none after it");
}

/// A run is one record from its Start to its finished log: its id holds as it ends, so a selection
/// stays on it, and it moves down among the finished runs with its job still on it.
#[test]
fn a_run_keeps_its_row_from_start_to_finished_log() {
    let mut rt = scene("runs-running", false);
    let s = &mut rt.state;
    s.runs.table.select("7d3e01aa#0");
    let file = "2026-12-19T02-31-08_mirage.eval";
    let job = s.jobs.jobs.iter_mut().find(|j| j.id == "7d3e01aa").unwrap();
    job.tasks[0].ended = Some(mirage_eval::RunStatus::Success);
    s.runs.rows.insert(0, mirage_app::model::RunRow::Unreadable { file: file.into(), error: "made up".into() });
    mirage_app::screens::runs::refilter(s);
    let ended = s.runs.list.iter().position(|r| r.id == "7d3e01aa#0").expect("still listed by the same id");
    assert!(ended > 0, "below the run still going");
    assert_eq!(s.runs.list[ended].log.as_deref(), Some(file));
    assert!(s.runs.list.iter().all(|r| r.id != file), "its log isn't a second row");
    assert!(s.runs.table.selected().any(|id| id == "7d3e01aa#0"), "the selection stays on it");
}

/// The open page is the run as it stands now: it takes up the log once the run has made it, keeps
/// the log alone once the engine lets the job go, and closes when there's neither.
#[test]
fn a_runs_page_follows_its_run_as_jobs_and_logs_come_and_go() {
    use mirage_app::screens::runs;
    let mut rt = scene("runs-running", false);
    let s = &mut rt.state;
    s.jobs.jobs.iter_mut().find(|j| j.id == "7d3e01aa").unwrap().tasks[1].log = None;
    runs::refilter(s);
    runs::open_job(s, "7d3e01aa", 1);
    assert_eq!(runs::page_log(s), None, "no log yet");
    s.jobs.jobs.iter_mut().find(|j| j.id == "7d3e01aa").unwrap().tasks[1].log = Some("/Users/me/mirage/logs/gpt.eval".into());
    runs::refilter(s);
    assert_eq!(runs::page_log(s), Some("gpt.eval"), "the log, once the run made it");
    s.jobs.jobs.retain(|j| j.id != "7d3e01aa");
    runs::refilter(s);
    assert_eq!(s.runs.page.as_ref().map(|r| (r.job.clone(), r.log.clone())), Some((None, Some("gpt.eval".into()))), "the log alone once the job is gone");

    let mut rt = scene("runs-running", false);
    let s = &mut rt.state;
    s.jobs.jobs.iter_mut().find(|j| j.id == "7d3e01aa").unwrap().tasks[1].log = None;
    runs::refilter(s);
    runs::open_job(s, "7d3e01aa", 1);
    s.jobs.jobs.retain(|j| j.id != "7d3e01aa");
    runs::refilter(s);
    assert!(!runs::page_open(s), "nothing left to show");
    assert_eq!(s.runs.output.job, None, "and nothing followed");
}

/// A run of a plan that has ended, while the plan's next run goes on: its menu deletes its log and
/// cancels nothing, since Cancel would stop the run still going.
#[test]
fn a_finished_run_of_a_plan_still_going_offers_delete_not_cancel() {
    let file = "2026-12-19T02-31-08_mirage.eval";
    let mut rt = scene_with("runs-running", (1280.0, 800.0), |s| {
        s.jobs.jobs.iter_mut().find(|j| j.id == "7d3e01aa").unwrap().tasks[0].ended = Some(mirage_eval::RunStatus::Success);
        s.runs.rows.insert(0, mirage_app::model::RunRow::Unreadable { file: file.into(), error: "made up".into() });
        mirage_app::screens::runs::refilter(s);
    });
    let i = rt.state.runs.list.iter().position(|r| r.id == "7d3e01aa#0").expect("listed");
    right_click(&mut rt, &format!("run-{i}-environment"));
    assert_items(&rt, &["menu-run-open", "menu-run-copy-command", "menu-run-delete"]);
    assert!(rt.find("menu-run-cancel").is_none(), "Cancel would stop the plan's run still going");
}

/// The finished runs are in the folder's order, newest first, whether or not a job of this session
/// wrote them: an environment's latest run is the newest log.
#[test]
fn finished_runs_are_in_the_folders_order() {
    let mut rt = scene("runs-running", false);
    let s = &mut rt.state;
    s.jobs.jobs.iter_mut().find(|j| j.id == "7d3e01aa").unwrap().tasks[0].ended = Some(mirage_eval::RunStatus::Success);
    s.runs.rows.insert(1, mirage_app::model::RunRow::Unreadable { file: "2026-12-19T02-31-08_mirage.eval".into(), error: "made up".into() });
    mirage_app::screens::runs::refilter(s);
    let files: Vec<&str> = mirage_app::screens::runs::finished(s).iter().map(|r| r.file()).collect();
    let folder: Vec<&str> = s.runs.rows.iter().map(|r| r.file()).collect();
    assert_eq!(files, folder);
}

/// A new log folder closes a finished run's page but leaves a run going on its own, following it.
#[test]
fn a_new_log_folder_leaves_a_run_going_on_its_page() {
    let mut rt = scene("run-running", false);
    mirage_app::screens::runs::folder_moved(&mut rt.state);
    assert_eq!(rt.state.runs.page.as_ref().and_then(|r| r.job.clone()), Some(("7d3e01aa".to_owned(), 0)));
    assert_eq!(mirage_app::screens::runs::page_log(&rt.state), None);
    assert_eq!(rt.state.runs.output.job.as_deref(), Some("7d3e01aa"), "still followed");
    let mut rt = scene("run-detail", false);
    mirage_app::screens::runs::folder_moved(&mut rt.state);
    assert!(!mirage_app::screens::runs::page_open(&rt.state));
}

/// The Run sheet says which tools each model on its API gets, and a pick reaches the run; an endpoint's model has
/// no native tools to give, so Native is refused for it.
#[test]
fn the_run_sheet_says_which_tools_each_model_gets() {
    use mirage_app::backend::jobs::JobRequest;
    use mirage_app::ui::choice::ProfilePick;
    let mut rt = scene_with("run-sheet", (1280.0, 1400.0), |_| {});
    assert!(shows(&rt, "haiku-5-5: Claude's web_search and web_fetch"), "only the models on their API, not gpt-6-luna through Codex: {:?}", texts_in(&rt, "run-profile-line"));
    rt.click("run-profile/segment2");
    rt.frame(DT);
    assert_eq!(rt.state.run_sheet.profile, ProfilePick::Neutral);
    let neutral = "LangChain's brave_search and deepagents' fetch_url";
    assert!(shows(&rt, &format!("haiku-5-5: {neutral}")));
    let JobRequest::Run { profile, .. } = mirage_app::screens::run_sheet::run_request(&rt.state).unwrap() else { panic!("a run") };
    assert_eq!(profile, Some(mirage_model::Profile::Neutral));
    use mirage_app::ui::profile::line;
    use mirage_eval::Routed;
    let endpoint = [Routed::api("localhost:8080/qwen3")];
    let refused = line(ProfilePick::Native, &endpoint).unwrap_err();
    assert!(refused.contains("custom endpoint") && !refused.contains("--profile"), "an app user is told no flag: {refused}");
    assert_eq!(line(ProfilePick::Automatic, &endpoint).unwrap(), "localhost:8080/qwen3: LangChain's brave_search and deepagents' fetch_url");
    let gpt = [Routed::api("localhost:8080/openai/gpt-6-luna")];
    assert_eq!(line(ProfilePick::Automatic, &gpt).unwrap(), "localhost:8080/openai/gpt-6-luna: GPT's web.run", "an endpoint's model gets its maker's tools, in a run and a chat");
}

/// A client's chat has no profile: its Tools say the client brings its own.
#[test]
fn a_client_chat_says_its_client_brings_its_own_tools() {
    let mut rt = scene("chat-new", false);
    assert!(rt.find("new-profile").is_some());
    rt.click("new-engine/segment1");
    rt.frame(DT);
    assert!(shows(&rt, "A client gives its model its own tools."));
}

/// Each model row on the Run sheet ends in its own levels, in its vendor's names, and the judge's row in its own.
#[test]
fn the_run_sheet_asks_each_model_and_the_judge_for_a_level_of_its_own() {
    use mirage_app::backend::jobs::JobRequest;
    let mut rt = scene_with("run-sheet", (1280.0, 1800.0), |_| {});
    for (select, level) in [("run-model-0-reasoning", "xhigh"), ("run-model-1-reasoning", "none"), ("run-judge-reasoning-level", "low")] {
        rt.click(&format!("{select}-trigger"));
        rt.frame(DT);
        rt.click(&format!("{select}-option-{level}"));
        rt.frame(DT);
    }
    let same_row = |a: &str, b: &str| (rect(&rt, a)[1] + rect(&rt, a)[3] / 2.0 - rect(&rt, b)[1] - rect(&rt, b)[3] / 2.0).abs() < 1.0;
    assert!(same_row("run-model-0-reasoning-trigger", "run-route-0-trigger"), "at the end of its model's row");
    assert!(same_row("run-judge-reasoning-level-trigger", "run-judge-route-trigger"), "at the end of the judge's row");
    let JobRequest::Run { reasoning, judge_level, .. } = mirage_app::screens::run_sheet::run_request(&rt.state).unwrap() else { panic!("a run") };
    assert_eq!(reasoning.args(), ["haiku-5-5=xhigh", "gpt-6-luna@codex=none"], "each named on its route");
    assert_eq!(judge_level.as_str(), "low");
    let rows = &rt.state.run_sheet.rows;
    assert!(mirage_app::ui::reasoning::check(rows[0].slug(), &"none".parse().unwrap(), mirage_model::reasoning::table("haiku-5-5").as_ref()).is_err(), "none is GPT's alone");
}

/// A judge on an endpoint whose id names its maker's model is offered the levels a run's probe gives it, though
/// the endpoint lists none.
#[test]
fn the_run_sheet_offers_an_endpoints_judge_its_makers_levels() {
    use mirage_app::screens::settings::EndpointState;
    let named = |model: &str| {
        scene_with("run-sheet", (1280.0, 1800.0), |s| {
            let endpoint = EndpointState { host: "gw.example".into(), label: None, url: "https://gw.example".into(), apis: vec!["messages", "responses"], saved: vec![], in_use: None, unclear: None };
            s.settings.keys.endpoints = vec![endpoint];
            s.run_sheet.judge.name(&mirage_eval::Routed::api(model), "low".parse().unwrap());
        })
    };
    let rt = named("gw.example/anthropic/claude-sonnet-5.5");
    let levels = rt.state.run_sheet.judge.levels(&rt.state).expect("its maker's table");
    assert!(levels.levels.iter().any(|l| l == "low") && levels.default.as_deref() == Some("high"), "{levels:?}");
    let err = mirage_app::screens::run_sheet::run_request(&rt.state).unwrap_err();
    assert!(err.contains("no endpoint for gw.example is in the keys file"), "its level is taken, and the scene's home has no keys file: {err}");

    let rt = named("gw.example/zai/glm-5.3");
    assert_eq!(rt.state.run_sheet.judge.levels(&rt.state), None, "a model whose id names no maker has only what its endpoint lists");
    let err = mirage_app::screens::run_sheet::run_request(&rt.state).unwrap_err();
    assert!(err.starts_with("the judge: mirage doesn't know"), "{err}");
}

/// The composer's level goes with the next turn, and a chat picked afresh starts at default.
#[test]
fn the_composer_picks_the_next_turns_level_from_the_models_own() {
    let mut rt = scene_with("chat-fork", (900.0, 560.0), |_| {});
    assert!(rt.find("chat-reasoning-trigger").is_some(), "in the composer's bar at the smallest window");
    rt.click("chat-reasoning-trigger");
    rt.frame(DT);
    rt.click("chat-reasoning-option-high");
    rt.frame(DT);
    assert_eq!(rt.state.chat.reasoning.as_str(), "high");
    mirage_app::screens::chat::select(&mut rt.state, "another");
    assert!(rt.state.chat.reasoning.is_default());
}

/// A chat on an endpoint offers the levels its turns can take over the route it read, and a new one's Tools say
/// what the endpoint's first API carries.
#[test]
fn an_endpoint_chat_offers_its_routes_levels_and_a_new_ones_tools_are_its_first_apis() {
    use mirage_app::screens::settings::EndpointState;
    use mirage_app::ui::choice::ProfilePick;
    use mirage_model::{Api, Route};
    let model = "gw.example/anthropic/claude-sonnet-5.5";
    let mut rt = scene_with("chat-fork", (900.0, 560.0), |s| {
        let route = Route {
            host: "gw.example".into(),
            slug: "anthropic/claude-sonnet-5.5".into(),
            api: Api::Messages,
            identity: mirage_model::identify("anthropic/claude-sonnet-5.5", None),
            levels: None,
            unlisted: None,
        };
        let chat = s.chat.chat.as_mut().unwrap();
        chat.model = model.into();
        chat.route = Some(mirage_chat::ChatRoute { route, makers: true, probe: Default::default() });
        let endpoint = EndpointState { host: "gw.example".into(), label: None, url: "https://gw.example".into(), apis: vec!["messages", "responses"], saved: vec![], in_use: None, unclear: None };
        s.settings.keys.endpoints = vec![endpoint];
    });
    rt.click("chat-reasoning-trigger");
    rt.frame(DT);
    rt.click("chat-reasoning-option-xhigh");
    rt.frame(DT);
    assert_eq!(rt.state.chat.reasoning.as_str(), "xhigh", "its maker's levels, which its route carries");

    let tools = |model: &str, picked| mirage_app::ui::profile::line(picked, &[mirage_app::ui::route_pick::spoken(&rt.state, model.to_owned(), None)]);
    assert_eq!(tools(model, ProfilePick::Automatic).unwrap(), format!("{model}@messages: Claude's web_search and web_fetch"), "named with the API it will speak");
    let gpt = "gw.example/openai/gpt-6-luna";
    assert_eq!(tools(gpt, ProfilePick::Automatic).unwrap(), format!("{gpt}@messages: LangChain's brave_search and deepagents' fetch_url"), "GPT's tools are the Responses API's");
    assert!(tools(gpt, ProfilePick::Native).unwrap_err().contains("spoken in the responses API, not the messages API"));
}

/// A new chat on an endpoint that serves both APIs picks the one it speaks, its Tools follow the pick, and the
/// pick is that endpoint's alone.
#[test]
fn a_new_endpoint_chat_picks_the_api_it_speaks() {
    use mirage_app::screens::chat::new_request;
    use mirage_app::screens::settings::EndpointState;
    use mirage_app::ui::model_picker::ModelChoice;
    use mirage_model::Api;
    let gpt = "gw.example/openai/gpt-6-luna";
    let endpoint = |host: &str, apis| EndpointState { host: host.into(), label: None, url: format!("https://{host}"), apis, saved: vec![], in_use: None, unclear: None };
    let mut rt = scene_with("chat-new-endpoint", (1280.0, 800.0), |s| s.settings.keys.endpoints.push(endpoint("other.example", vec!["messages", "responses"])));
    assert_eq!(texts_in(&rt, "new-api"), ["Anthropic Messages", "OpenAI Responses"]);
    assert_eq!(new_request(&rt.state).unwrap().api, None, "the endpoint's first until one is picked");
    assert!(texts_in(&rt, "new-chat").iter().any(|t| t.contains("@messages: LangChain's brave_search")), "{:?}", texts_in(&rt, "new-chat"));

    rt.click("new-api/segment1");
    rt.frame(DT);
    assert_eq!(new_request(&rt.state).unwrap().api, Some(Api::Responses));
    assert!(texts_in(&rt, "new-chat").iter().any(|t| t.contains("@responses: GPT's web.run")), "{:?}", texts_in(&rt, "new-chat"));

    rt.state.chat.new_model = ModelChoice::new("other.example/openai/gpt-6-luna");
    assert_eq!(new_request(&rt.state).unwrap().api, None, "picked for another endpoint");
    rt.state.chat.new_model = ModelChoice::new(gpt);
    rt.state.chat.new_engine = mirage_app::screens::chat::ChatEngine::Codex;
    assert_eq!(new_request(&rt.state).unwrap().api, None, "a client speaks its own API");

    let one = scene_with("chat-new", (1280.0, 800.0), |s| {
        s.settings.keys.endpoints = vec![endpoint("one.example", vec!["messages"])];
        s.chat.new_model = ModelChoice::new("one.example/zai/glm-5.3");
    });
    assert!(one.find("new-api").is_none(), "nothing to pick where the endpoint serves one API");
    assert!(scene("chat-new", false).find("new-api").is_none(), "nor on a provider's own API");
}

/// The New chat dialog's error is shown whole above its buttons at the smallest window, whatever fields the
/// form has: the form scrolls, and the error isn't part of it.
#[test]
fn the_new_chat_dialogs_error_stays_above_its_buttons() {
    let refusal = "the route read is gw.example/openai/gpt-6-luna's in the messages API for the neutral profile, not this chat's";
    for name in ["chat-new", "chat-new-client-prompt", "chat-new-endpoint"] {
        let rt = scene_with(name, (900.0, 560.0), |s| s.chat.new_error = Some(refusal.into()));
        let (error, start) = (rect(&rt, "new-chat-error"), rect(&rt, "new-chat-start"));
        assert!(error[1] + error[3] <= start[1], "{name}: the error ends at {} and Start begins at {}", error[1] + error[3], start[1]);
        assert!(error[1] >= 0.0 && start[1] + start[3] <= 560.0, "{name}: {error:?} and {start:?} inside the window");
    }
}

/// A field below the API row is the same field when that row comes or goes, so a model list landing while the
/// keyboard is on Starting web doesn't take focus from it.
#[test]
fn the_new_chat_dialogs_fields_keep_focus_when_the_api_row_goes() {
    use mirage_app::ui::model_picker::ModelChoice;
    let mut rt = scene_with("chat-new-endpoint", (1280.0, 800.0), |_| {});
    rt.click("new-web/segment1");
    rt.frame(DT);
    let on = focused_key(&rt);
    assert!(rt.find("new-api").is_some() && !on.is_empty(), "{on}");
    rt.update(|s, _| s.chat.new_model = ModelChoice::new("sonnet-5-5"));
    rt.frame(DT);
    assert!(rt.find("new-api").is_none());
    assert_eq!(focused_key(&rt), on);
}

/// A chat whose route refused its maker's settings says so beside its tools and offers no level, as its turns
/// take none.
#[test]
fn a_chat_whose_route_fell_back_says_so_and_offers_no_level() {
    use mirage_model::{Api, Levels, Route};
    let mut rt = scene_with("chat-fork", (1600.0, 560.0), |s| {
        let route = Route {
            host: "gw.example".into(),
            slug: "anthropic/claude-sonnet-5.5".into(),
            api: Api::Messages,
            identity: mirage_model::identify("anthropic/claude-sonnet-5.5", None),
            levels: Some(Levels::new(&["low", "high"], None, "gw.example's model list")),
            unlisted: None,
        };
        let chat = s.chat.chat.as_mut().unwrap();
        chat.model = "gw.example/anthropic/claude-sonnet-5.5".into();
        chat.profile = Some(mirage_model::Profile::Neutral);
        chat.route = Some(mirage_chat::ChatRoute { route, makers: false, probe: serde_json::from_value(serde_json::json!({"refused": "it refused the request: thinking: unknown field"})).unwrap() });
    });
    let header = texts_in(&rt, "chat-header").join(" | ");
    assert!(header.contains("neutral tools, since its route refused its maker's settings"), "{header}");
    let meta = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("chat-meta")).expect("the header's line");
    assert_eq!(meta.help.as_deref(), Some("gw.example refused its maker's settings: it refused the request: thinking: unknown field"));
    rt.click("chat-reasoning-trigger");
    rt.frame(DT);
    assert!(rt.find("chat-reasoning-option-high").is_none(), "a level its turns would be refused");
}

/// Routes: each model measured alike on more than one route, its maker's API first, the route in place of the
/// model.
#[test]
fn the_routes_view_sets_one_models_routes_side_by_side() {
    use mirage_eval::RouteOf;
    use mirage_eval::RunRow;
    let mut rt = scene_with("runs", (1280.0, 800.0), |s| {
        let of = |route: &str, makers_api| RouteOf { group: "g".into(), model: "anthropic/claude-haiku-5-5".into(), route: route.into(), makers_api, pdfs: None };
        for (i, route) in [(3, of("gw.example (messages API)", false)), (4, of("Anthropic's API", true))] {
            if let RunRow::Run(r) = &mut s.runs.rows[i] {
                r.route = Some(route);
            }
        }
    });
    rt.click("runs-filter-routes");
    rt.frame(DT);
    let files: Vec<String> = (0..rt.state.runs.list.len()).filter_map(|i| mirage_app::screens::runs::row_at(&rt.state, i)).map(|r| r.file().to_owned()).collect();
    assert_eq!(files, ["2026-12-13T09-12-40_mirage.eval", "2026-12-14T17-40-52_mirage.eval"], "the two routes alone, the maker's API first");
    assert!(shows(&rt, "Anthropic's API") && shows(&rt, "gw.example (messages API)"));
    assert!(rt.find("runs-routes-line").is_some());
}

/// The editor is as tall as its text and the page scrolls, so the page follows the caret.
#[test]
fn the_page_follows_the_caret_through_a_long_yaml() {
    let mut rt = scene_with("environments", (1280.0, 800.0), |s| {
        let long: String = (0..150).map(|i| format!("# line {i}\n")).collect();
        s.library.yaml = rune::TextEdit::new(long);
    });
    for _ in 0..40 {
        press(&mut rt, rune::Key::Tab);
        if rt.state.library.yaml_focused {
            break;
        }
    }
    let end = rect(&rt, "yaml")[1];
    assert!(end < -1000.0, "the caret is at the text's end, and the page went there: {end}");
    for _ in 0..140 {
        press(&mut rt, rune::Key::Up);
    }
    settle(&mut rt);
    assert!(rect(&rt, "yaml")[1] > end + 1000.0, "and back up with it: {}", rect(&rt, "yaml")[1]);
}
