//! The keyboard layer on the app as it runs, with its key hooks: the palette, the shortcuts, the
//! keycaps and the theme setting. Scenes, no engine.

use mirage_app::app::build;
use mirage_app::commands::Command;
use mirage_app::scenes::SCENES;
use mirage_app::settings::Appearance;
use mirage_app::state::{Screen, State};
use rune::{ElementInfo, Env, Key, KeyEvent, Mods, Runtime, TextEdit};

const DT: f64 = 1.0 / 60.0;

fn app(scene: &str) -> Runtime<State> {
    app_in(scene, false, |_| {})
}

fn app_in(scene: &str, dark: bool, edit: impl FnOnce(&mut State) + 'static) -> Runtime<State> {
    let mut rt = build(None).headless_runtime((1280.0, 800.0), Env::new(dark, 1.0));
    rt.frame(0.0);
    let (_, seed) = SCENES.iter().find(|(n, _)| *n == scene).expect("scene");
    rt.update(move |s, _| {
        seed(s);
        edit(s);
    });
    frames(&mut rt, 4);
    rt
}

fn frames(rt: &mut Runtime<State>, n: usize) {
    for _ in 0..n {
        rt.frame(DT);
    }
}

fn press_with(rt: &mut Runtime<State>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key: key.clone(), mods });
    rt.key_up(KeyEvent { key, mods });
    frames(rt, 3);
}

fn press(rt: &mut Runtime<State>, key: Key) {
    press_with(rt, key, Mods::default());
}

fn letters(rt: &mut Runtime<State>, text: &str) {
    for ch in text.chars() {
        press(rt, Key::Text(ch.to_string()));
    }
}

/// The platform's main modifier with a letter: ⌘K on a Mac, Ctrl+K elsewhere.
fn command(rt: &mut Runtime<State>, letter: char) {
    press_with(rt, Key::Command(letter), Mods::CMD);
}

fn element(rt: &Runtime<State>, key: &str) -> ElementInfo {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting).unwrap_or_else(|| panic!("{key} isn't drawn"))
}

fn focused(rt: &Runtime<State>) -> Option<ElementInfo> {
    rt.elements().into_iter().find(|e| e.focused)
}

fn focused_path(rt: &Runtime<State>) -> String {
    focused(rt).map(|e| e.path).unwrap_or_default()
}

fn focus(rt: &mut Runtime<State>, key: &'static str) {
    rt.update(move |_, tx| tx.focus(key, true));
    frames(rt, 3);
    assert!(focused_path(rt).contains(key), "{key} takes focus: {}", focused_path(rt));
}

fn texts_in(rt: &Runtime<State>, key: &str) -> Vec<String> {
    let [x, y, w, h] = element(rt, key).rect;
    rt.elements().into_iter().filter(|e| e.rect[0] >= x - 0.5 && e.rect[1] >= y - 0.5 && e.rect[0] + e.rect[2] <= x + w + 0.5 && e.rect[1] + e.rect[3] <= y + h + 0.5).filter_map(|e| e.text).collect()
}

/// The first row's label with `query` typed.
fn first_row(rt: &Runtime<State>) -> String {
    element(rt, "palette-row-0").label.unwrap_or_default()
}

#[test]
fn the_palette_opens_filters_runs_a_command_and_gives_focus_back() {
    let mut rt = app("runs");
    focus(&mut rt, "runs-refresh");
    command(&mut rt, 'k');
    assert!(rt.state.palette.is_some(), "its keys open it");
    assert!(focused_path(&rt).contains("palette-input"), "and typing goes to its field: {}", focused_path(&rt));
    assert_eq!(first_row(&rt), "Go to: Chat", "at rest it starts with where a jump goes: nothing is open here");
    letters(&mut rt, "abo");
    assert_eq!(rt.state.palette.as_ref().unwrap().query.text, "abo");
    assert_eq!(first_row(&rt), "Go to: About");
    assert!(rt.find("palette-row-1").is_none(), "only what holds the words is left");
    press(&mut rt, Key::Escape);
    assert!(rt.state.palette.is_none() && rt.find("palette-input").is_none(), "Escape closes it");
    assert_eq!(rt.state.screen, Screen::Runs, "and runs nothing");
    assert!(focused_path(&rt).contains("runs-refresh"), "focus is back where it was: {}", focused_path(&rt));

    command(&mut rt, 'k');
    letters(&mut rt, "abo");
    press(&mut rt, Key::Enter);
    assert!(rt.state.palette.is_none(), "Return runs the chosen row and closes it");
    assert_eq!(rt.state.screen, Screen::About);
}

#[test]
fn the_palette_moves_with_the_arrows_and_its_own_keys_close_it() {
    let mut rt = app("palette");
    let at = |rt: &Runtime<State>| rt.state.palette.as_ref().map(|p| p.at);
    assert_eq!(first_row(&rt), "Here: Judge every branch", "what can be done here comes first");
    assert_eq!(at(&rt), Some(0));
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Down);
    assert_eq!(at(&rt), Some(2));
    frames(&mut rt, 40);
    assert!(element(&rt, "palette-row-2").fill.a > 0.0 && element(&rt, "palette-row-0").fill.a == 0.0, "the chosen row carries the fill");
    press(&mut rt, Key::Up);
    press(&mut rt, Key::Up);
    press(&mut rt, Key::Up);
    assert_eq!(at(&rt), Some(0), "the list stops at its first row");
    rt.click("palette-row-3");
    frames(&mut rt, 3);
    assert!(rt.state.palette.is_none(), "a press runs a row too");
    assert_eq!(rt.state.screen, Screen::Environments, "the third of Go to");
    command(&mut rt, 'k');
    assert!(rt.state.palette.is_some());
    command(&mut rt, 'k');
    assert!(rt.state.palette.is_none(), "the keys that open it close it");
}

#[test]
fn a_command_that_cant_run_says_why_and_doesnt_run() {
    let mut rt = app("palette-blocked");
    let rows: Vec<String> = (0..4).map(|i| element(&rt, &format!("palette-row-{i}")).label.unwrap_or_default()).collect();
    assert_eq!(rows, ["Do: New run…", "Do: New chat…", "Do: New connection…", "Do: New environment…"]);
    let blocked = element(&rt, "palette-row-2");
    assert!(blocked.disabled, "with the gateway paused there is no connection to make");
    assert!(texts_in(&rt, "palette-row-2").iter().any(|t| t == "The gateway isn't running"), "{:?}", texts_in(&rt, "palette-row-2"));
    press(&mut rt, Key::Down);
    press(&mut rt, Key::Down);
    assert_eq!(rt.state.palette.as_ref().map(|p| p.at), Some(3), "the arrows step over it");
    rt.click("palette-row-2");
    frames(&mut rt, 3);
    assert!(rt.state.palette.is_some() && !rt.state.connections.new_open && rt.state.screen == Screen::Chat, "and a press on it does nothing");
    assert_eq!(Command::NewConnection.blocked(&rt.state).as_deref(), Some("The gateway isn't running"));
    // The same command's button isn't there either: a paused gateway has no list of connections.
    let mut paused = app("connections-paused");
    assert!(paused.find("connection-new").is_none());
    letters(&mut paused, "n");
    assert!(!paused.state.connections.new_open, "so its key does nothing");
}

#[test]
fn a_sequence_goes_to_its_screen_and_lapses_after_a_moment() {
    let mut rt = app("runs");
    for (second, screen) in [("c", Screen::Chat), ("n", Screen::Connections), ("e", Screen::Environments), ("r", Screen::Runs), ("s", Screen::Settings), ("a", Screen::About)] {
        letters(&mut rt, "g");
        letters(&mut rt, second);
        assert_eq!(rt.state.screen, screen, "G {second}");
    }
    letters(&mut rt, "g");
    frames(&mut rt, 90);
    letters(&mut rt, "c");
    assert_eq!(rt.state.screen, Screen::About, "a second key that comes too late starts nothing");
    letters(&mut rt, "g");
    letters(&mut rt, "x");
    letters(&mut rt, "c");
    assert_eq!(rt.state.screen, Screen::About, "and a wrong second key ends the sequence");
}

/// What a key does is what its button does: each pair starts from the same scene, one pressing the
/// key and one the button, and both end in the same place.
#[test]
fn each_single_key_does_what_its_button_does() {
    type Read = fn(&State) -> String;
    let new_run: Read = |s| format!("{} {:?}", s.run_sheet.open, s.run_sheet.picked.iter().filter(|(_, on)| **on).map(|(n, _)| n.clone()).collect::<Vec<_>>());
    let page: Read = |s| format!("{:?}", s.runs.page.as_ref().map(|r| r.id.clone()));
    let pairs: [(&str, &str, &str, Read); 9] = [
        ("runs", "n", "runs-new", new_run),
        ("chat-list", "n", "chat-new", |s| s.chat.new_open.to_string()),
        ("connections-list", "n", "connection-new", |s| s.connections.new_open.to_string()),
        ("environments-list", "n", "environment-new", |s| s.library.new_open.to_string()),
        ("environments", "r", "environment-run", new_run),
        ("run-detail", "r", "run-again", new_run),
        ("run-detail", "j", "crumb-next", page),
        ("run-detail", "k", "crumb-previous", page),
        ("run-running", "c", "run-copy-command", |s| s.runs.page.is_some().to_string()),
    ];
    for (scene, key, button, read) in pairs {
        let mut keyed = app(scene);
        let before = read(&keyed.state);
        let mut pressed = app(scene);
        assert!(!element(&pressed, button).disabled || key == "k" || key == "j", "{scene}: {button} can be pressed");
        letters(&mut keyed, key);
        pressed.click(button);
        frames(&mut pressed, 3);
        assert_eq!(read(&keyed.state), read(&pressed.state), "{scene}: {key} and {button}");
        if !element(&app(scene), button).disabled && key != "c" {
            assert_ne!(read(&keyed.state), before, "{scene}: {key} did something");
        }
    }
}

#[test]
fn a_key_whose_button_is_disabled_does_nothing() {
    // The first run in the list has none before it.
    let mut rt = app_in("run-detail", false, |s| {
        let first = s.runs.list.first().cloned().expect("a run");
        mirage_app::screens::runs::open(s, first);
    });
    assert!(element(&rt, "crumb-previous").disabled);
    let page = rt.state.runs.page.as_ref().map(|r| r.id.clone());
    letters(&mut rt, "k");
    assert_eq!(rt.state.runs.page.as_ref().map(|r| r.id.clone()), page);
    // Save waits for an edit, and so do its keys.
    let mut rt = app("environments");
    assert!(element(&rt, "environment-save").disabled);
    command(&mut rt, 's');
    assert!(!rt.state.library.saving);
    rt.update(|s, _| s.library.yaml = TextEdit::new("id: changed\n"));
    frames(&mut rt, 3);
    assert!(!element(&rt, "environment-save").disabled);
    command(&mut rt, 's');
    assert!(rt.state.library.saving, "with an edit to save, the keys save it");
}

#[test]
fn a_chat_left_with_a_message_unsent_has_it_when_opened_again() {
    let mut rt = app("chat-single");
    let id = rt.state.chat.selected.clone().expect("a chat is open");
    rt.update(|s, _| s.chat.composer = TextEdit::new("half a thought"));
    frames(&mut rt, 3);
    press(&mut rt, Key::Escape);
    assert!(rt.state.chat.selected.is_none() && rt.state.chat.composer.text.is_empty(), "Escape goes up to the list");
    rt.update(move |s, _| mirage_app::screens::chat::select(s, &id));
    assert_eq!(rt.state.chat.composer.text, "half a thought");
}

#[test]
fn a_run_the_filter_hides_is_still_found_and_says_why_it_cant_be_stepped() {
    use mirage_app::screens::runs::{self, Filter};
    let mut rt = app_in("run-detail", false, |s| {
        s.runs.filter = Filter::Chats;
        runs::refilter(s);
    });
    assert!(rt.state.runs.page.is_some(), "the open run stays open");
    for step in [Command::Next, Command::Previous] {
        assert_eq!(step.blocked(&rt.state).as_deref(), Some("The list doesn't show this one"));
    }
    command(&mut rt, 'k');
    letters(&mut rt, "fake");
    let found = mirage_app::ui::palette::rows(&rt.state).into_iter().any(|r| matches!(r.command, Command::OpenRun(_)));
    assert!(found, "the palette names every run, not the filter's");
}

#[test]
fn return_in_the_palette_runs_the_row_shown_as_chosen() {
    let mut rt = app("runs");
    command(&mut rt, 'k');
    letters(&mut rt, "abo");
    // The rows changed under the choice, as when a list read again comes back shorter.
    rt.update(|s, _| s.palette.as_mut().expect("open").at = 40);
    frames(&mut rt, 3);
    press(&mut rt, Key::Enter);
    assert_eq!(rt.state.screen, Screen::About, "the last row, which is the one filled");
}

#[test]
fn escape_goes_up_a_level_once_nothing_nearer_takes_it() {
    let mut rt = app("run-detail");
    press(&mut rt, Key::Escape);
    assert!(rt.state.runs.page.is_none(), "from a run to the list");
    press(&mut rt, Key::Escape);
    assert_eq!(rt.state.screen, Screen::Runs, "and no further");

    let mut rt = app("connections-conversation");
    assert!(rt.find("conversation-crumbs").is_some());
    press(&mut rt, Key::Escape);
    assert!(rt.find("conversation-crumbs").is_none() && rt.state.connections.selected.is_some(), "from a conversation to its connection");
    press(&mut rt, Key::Escape);
    assert!(rt.state.connections.selected.is_none(), "then to the list");

    // A turn is running, so Escape is its Cancel's, as the keycap on it says; the chat stays open.
    let mut rt = app("chat-fork");
    assert!(texts_in(&rt, "composer-cancel").iter().any(|t| t == "Esc"), "{:?}", texts_in(&rt, "composer-cancel"));
    assert_eq!(element(&rt, "chat-crumbs-0").help.as_deref(), Some("Back"), "so the link up doesn't claim the key");
    press(&mut rt, Key::Escape);
    assert!(rt.state.chat.selected.is_some());

    let mut rt = app("chat-single");
    assert_eq!(element(&rt, "chat-crumbs-0").help.as_deref(), Some("Back Esc"));
    press(&mut rt, Key::Escape);
    assert!(rt.state.chat.selected.is_none(), "with nothing running it goes up");

    // An edit is stopped first, from the composer too.
    let mut rt = app("chat-error");
    assert!(rt.state.chat.editing.is_some() && texts_in(&rt, "edit-stop").iter().any(|t| t == "Esc"));
    rt.click("composer-input");
    frames(&mut rt, 3);
    press(&mut rt, Key::Escape);
    assert!(rt.state.chat.editing.is_none() && rt.state.chat.selected.is_some());
}

#[test]
fn no_key_fires_while_typing() {
    let typed = "gcnrjk";
    let mut rt = app("chat-single");
    rt.click("composer-input");
    frames(&mut rt, 3);
    letters(&mut rt, typed);
    assert_eq!(rt.state.chat.composer.text, typed, "the composer takes every letter");
    assert!(rt.state.screen == Screen::Chat && rt.state.chat.selected.is_some() && !rt.state.chat.new_open);

    let mut rt = app("environments");
    let before = rt.state.library.yaml.text.clone();
    rt.click("yaml");
    frames(&mut rt, 3);
    assert!(rt.state.library.yaml_focused, "the editor has the keyboard");
    letters(&mut rt, typed);
    assert_eq!(rt.state.library.yaml.text.len(), before.len() + typed.len(), "the YAML editor takes every letter");
    assert!(rt.state.screen == Screen::Environments && !rt.state.run_sheet.open && !rt.state.library.new_open);
    command(&mut rt, 's');
    assert!(rt.state.library.saving, "its Save keys still work from inside it");

    let mut rt = app("environment-new");
    rt.click("new-environment-name");
    frames(&mut rt, 3);
    letters(&mut rt, typed);
    assert_eq!(rt.state.library.new_name.text, typed, "a dialog's field takes every letter");
    assert!(rt.state.screen == Screen::Environments && !rt.state.run_sheet.open);
}

#[test]
fn a_dialog_or_a_menu_keeps_the_shortcuts_out() {
    // Focus on a dialog's button, where a letter types nothing.
    let mut rt = app("environment-new");
    focus(&mut rt, "new-environment-cancel");
    letters(&mut rt, "gc");
    letters(&mut rt, "r");
    command(&mut rt, 'k');
    assert!(rt.state.screen == Screen::Environments && !rt.state.run_sheet.open && rt.state.palette.is_none() && rt.state.library.new_open);
    // Return is the dialog's main action from anywhere in it, as its keycap says.
    assert!(texts_in(&rt, "new-environment").len() == 1 && rt.state.library.new_error.is_none());
    press(&mut rt, Key::Enter);
    assert!(rt.state.library.new_error.is_some(), "Create ran, and refused an empty name");

    // As a dialog opens, before anything in it is touched: Escape is the dialog's, not the screen's.
    let mut rt = app("chat-new");
    let open = rt.state.chat.selected.clone();
    letters(&mut rt, "gr");
    letters(&mut rt, "n");
    assert!(rt.state.screen == Screen::Chat && rt.state.chat.new_open);
    press(&mut rt, Key::Escape);
    assert!(!rt.state.chat.new_open && rt.state.chat.selected == open, "Escape closed the dialog and went no further");

    let mut rt = app("run-sheet");
    letters(&mut rt, "gc");
    letters(&mut rt, "n");
    assert!(rt.state.screen == Screen::Environments && rt.state.run_sheet.open && !rt.state.library.new_open);
    assert!(!rt.state.run_sheet.starting);
    press_with(&mut rt, Key::Enter, Mods::CMD);
    assert!(rt.state.run_sheet.starting, "the Run sheet's Start has its own keys");

    let mut rt = app("runs");
    let (x, y) = rt.find("run-0-ct").expect("a run's row");
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    frames(&mut rt, 30);
    assert!(rt.state.menu.is_some(), "a run's menu is open");
    letters(&mut rt, "n");
    assert!(!rt.state.run_sheet.open, "an open menu keeps the letter");
}

#[test]
fn buttons_and_tooltips_show_the_keys_that_run_them() {
    let caps = |rt: &Runtime<State>, key: &str| -> Vec<String> { texts_in(rt, key).into_iter().skip(1).collect() };
    let rt = app("runs");
    assert_eq!(caps(&rt, "runs-new"), ["N"]);
    assert_eq!(texts_in(&rt, "palette-open"), [vec!["Search or jump".to_owned()], Command::Palette.caps().into_iter().filter(|c| c.chars().all(char::is_alphanumeric)).collect()].concat());
    assert_eq!(element(&rt, "nav-chat").help.as_deref(), Some("Go to Chat G C"));
    let rt = app("run-detail");
    assert_eq!(caps(&rt, "run-again"), ["R"]);
    assert_eq!(element(&rt, "crumb-next").help.as_deref(), Some("Next J"));
    assert_eq!(element(&rt, "crumb-previous").help.as_deref(), Some("Previous K"));
    assert_eq!(element(&rt, "run-crumbs-0").help.as_deref(), Some("Back Esc"));
    assert_eq!(caps(&app("run-running"), "run-copy-command"), ["C"]);
    let rt = app("environments");
    assert_eq!(caps(&rt, "environment-run"), ["R"]);
    assert_eq!(caps(&rt, "environment-save").last().map(String::as_str), Some("S"));
    assert!(caps(&rt, "environment-record").is_empty(), "a command with no keys shows none");
    let rt = app("about");
    assert_eq!(caps(&rt, "about-settings"), ["G", "S"]);
    // On another screen N is that screen's New, so the palette's New run… row shows no key there.
    let rt = app("palette-blocked");
    assert!(texts_in(&rt, "palette-row-0").iter().all(|t| t != "N") && texts_in(&rt, "palette-row-1").iter().any(|t| t == "N"));
}

#[test]
fn the_theme_setting_draws_at_once_and_the_palette_switches_it() {
    let ground = |rt: &Runtime<State>| element(rt, "nav-settings").effective_fill;
    let (light, dark) = (ground(&app_in("settings", false, |_| {})), ground(&app_in("settings", true, |_| {})));
    assert_ne!(light, dark);
    let mut rt = app("settings");
    assert_eq!(rt.state.settings.appearance, Appearance::System, "the system's theme unless one is picked");
    assert_eq!(ground(&rt), light);
    rt.click("settings-appearance/segment2");
    frames(&mut rt, 40);
    assert_eq!(rt.state.settings.appearance, Appearance::Dark);
    assert_eq!(rt.state.settings.want.general.appearance, Appearance::Dark, "and it is what gets saved");
    assert_eq!(ground(&rt), dark, "the window is drawn dark on a light system");
    command(&mut rt, 'k');
    letters(&mut rt, "light theme");
    assert_eq!(first_row(&rt), "Do: Switch to light theme");
    press(&mut rt, Key::Enter);
    frames(&mut rt, 40);
    assert_eq!(rt.state.settings.appearance, Appearance::Light);
    assert_eq!(ground(&rt), light);
    // A scene keeps the theme it is asked for while the setting is System.
    assert_eq!(ground(&app_in("settings", true, |s| s.settings.appearance = Appearance::Light)), light);
}
