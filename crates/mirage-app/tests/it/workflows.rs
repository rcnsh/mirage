//! Workflows that depend on when engine replies land: the app driven headlessly on a real engine
//! whose calls wait in a [`Held`] until the test runs them. Nothing reaches the network or a
//! model: [`offline`] stands in for every part of the [`Outside`], so no exported variable changes
//! what the tests reach.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use mirage_app::app::view;
use mirage_app::backend::testing::offline;
use mirage_app::backend::{Backend, Client, ModelCalls, Options, Outside};
use mirage_app::bridge::{Bridge, Held, Update};
use mirage_app::screens::{chat, connections, environments, settings};
use mirage_app::settings::Settings;
use mirage_app::state::{Screen, State};
use rune::{Env, Runtime};

use crate::common::{DT, element, frames, scene_with};

struct App {
    rt: Runtime<State>,
    held: Held,
    inbox: Arc<Mutex<Vec<Update>>>,
    backend: Backend,
    _home: tempfile::TempDir,
}

impl App {
    fn new(settings: Settings, size: (f32, f32), screen: Screen) -> App {
        App::on(offline(), settings, size, screen)
    }

    fn on(outside: Outside, mut settings: Settings, size: (f32, f32), screen: Screen) -> App {
        let home = tempfile::tempdir().unwrap();
        settings.gateway.start_on_open = false;
        settings.web.record = false;
        let options = Options { home: home.path().to_path_buf(), repo: None, settings: Some(settings) };
        let backend = Backend::start(options, outside).unwrap();
        assert!(backend.wait_started(std::time::Duration::from_secs(10)), "startup didn't finish");
        let inbox: Arc<Mutex<Vec<Update>>> = Arc::default();
        let sink = inbox.clone();
        let (bridge, held) = Bridge::held(backend.clone(), move |u| sink.lock().unwrap().push(u));
        let mut s = State::new(Some(bridge));
        s.screen = screen;
        let mut rt = Runtime::new(s, view, size, Env::new(false, 1.0));
        rt.frame(0.0);
        rt.frame(DT);
        let mut app = App { rt, held, inbox, backend, _home: home };
        app.rt.update(move |s, _| s.enter(screen));
        app.run_all();
        app
    }

    fn deliver(&mut self) {
        loop {
            let posted: Vec<Update> = std::mem::take(&mut *self.inbox.lock().unwrap());
            if posted.is_empty() {
                break;
            }
            for u in posted {
                self.rt.update(move |s, tx| {
                    u(s, tx);
                });
            }
        }
        self.rt.frame(DT);
        self.rt.frame(DT);
    }

    fn run(&mut self, i: usize) {
        self.held.run(i);
        self.deliver();
    }

    fn run_all(&mut self) {
        while !self.held.is_empty() {
            self.run(0);
        }
        self.deliver();
    }

    fn act<R>(&mut self, f: impl FnOnce(&mut State) -> R) {
        self.rt.update(move |s, _| {
            f(s);
        });
        self.rt.frame(DT);
        self.rt.frame(DT);
    }

    fn click(&mut self, key: &str) {
        assert!(self.rt.find(key).is_some(), "{key} isn't drawn");
        self.rt.click(key);
        self.rt.frame(DT);
        self.rt.frame(DT);
    }

    fn right_click(&mut self, key: &str) {
        let (x, y) = self.rt.find(key).unwrap_or_else(|| panic!("{key} isn't drawn"));
        self.rt.secondary_down(x, y);
        self.rt.secondary_up(x, y);
        frames(&mut self.rt, 30);
    }

    fn texts(&self) -> Vec<String> {
        self.rt.elements().iter().filter_map(|e| e.text.clone()).collect()
    }

    /// The texts once a change of engine has settled: the lines it replaced fade out first.
    fn settled(&mut self) -> Vec<String> {
        frames(&mut self.rt, 120);
        self.texts()
    }

    fn wait_for(&mut self, secs: u64, what: &str, done: impl Fn(&State) -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        while std::time::Instant::now() < deadline {
            self.deliver();
            if done(&self.rt.state) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("waited {secs}s for {what}");
    }

    fn home(&self) -> &Path {
        self._home.path()
    }

    fn rect(&self, key: &str) -> [f32; 4] {
        element(&self.rt, key).rect
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.backend.shutdown();
    }
}

fn library(dir: &Path, name: &str) -> PathBuf {
    let lib = dir.join(name);
    mirage_core::testing::recall_in(&lib.join("recall"));
    lib
}

fn on_library(lib: &Path) -> Settings {
    let mut s = Settings::default();
    s.folders.environments = lib.display().to_string();
    s
}

fn environments_app(size: (f32, f32)) -> (App, tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let lib = library(dir.path(), "lib");
    let mut app = App::new(on_library(&lib), size, Screen::Environments);
    app.act(|s| environments::open(s, "recall"));
    app.run_all();
    assert!(app.rt.state.library.detail.is_some(), "{:?}", app.rt.state.library.error);
    (app, dir, lib)
}

fn yaml_of(lib: &Path) -> String {
    yaml_of_named(lib, "recall")
}

fn yaml_of_named(lib: &Path, name: &str) -> String {
    std::fs::read_to_string(lib.join(name).join("environment.yaml")).unwrap()
}

#[test]
fn check_reads_the_editor_text_not_the_saved_file() {
    let (mut app, _dir, lib) = environments_app((1280.0, 800.0));
    app.act(|s| s.library.yaml = rune::TextEdit::new("prompt: [unclosed\n"));
    app.click("environment-check");
    app.run_all();
    let checked = app.rt.state.library.checked.clone().expect("Check answered");
    assert!(matches!(&checked.result, Err(e) if e.contains("doesn't load")), "an invalid draft over a valid file: {checked:?}");
    assert!(app.rt.find("detail-check-message").is_some());
    app.act(|s| s.library.yaml = rune::TextEdit::new(yaml_of(&lib).replace("now: 2026-12-15", "now: 1999-01-01")));
    assert!(app.texts().iter().any(|t| t.starts_with("Checked an earlier version")), "{:?}", app.texts());
    app.click("environment-check");
    app.run_all();
    assert!(matches!(&app.rt.state.library.checked.as_ref().unwrap().result, Ok(p) if p.iter().any(|p| p.contains("1999-01-01"))));
    assert!(!yaml_of(&lib).contains("1999"), "Check never saves");
}

#[test]
fn actions_that_read_the_saved_file_ask_about_unsaved_edits() {
    let (mut app, _dir, lib) = environments_app((1280.0, 800.0));
    let edited = yaml_of(&lib).replace("now: 2026-12-15", "now: 2026-12-14");
    app.act(|s| s.library.yaml = rune::TextEdit::new(edited.clone()));
    app.click("environment-more");
    app.click("environment-fork");
    assert_eq!(app.rt.state.library.confirm, Some(environments::DiskAction::Fork));
    assert!(app.held.is_empty(), "nothing forks before the answer");
    app.click("unsaved-save");
    app.run_all();
    assert_eq!(yaml_of(&lib), edited, "saved first");
    assert_eq!(app.rt.state.library.fork_name.text, "recall-fork", "then Fork asks its name, with a free one in the field");
    app.act(|s| s.library.fork_name = rune::TextEdit::new("recall"));
    app.click("fork-create");
    app.run_all();
    assert!(app.rt.state.library.fork_error.is_some() && app.rt.find("fork-name").is_some(), "a name that is taken says so in the dialog");
    app.act(|s| s.library.fork_name = rune::TextEdit::new("recall-mine"));
    app.click("fork-create");
    app.run_all();
    assert!(app.rt.find("fork-name").is_none());
    assert_eq!(app.rt.state.library.selected.as_deref(), Some("recall-mine"), "the fork opens");
    assert!(yaml_of_named(&lib, "recall-mine").contains("base: ../recall"), "built on the one that was open");
}

#[test]
fn a_fork_from_a_cancelled_dialog_leaves_the_next_one_alone() {
    let (mut app, _dir, lib) = environments_app((1280.0, 800.0));
    app.click("environment-more");
    app.click("environment-fork");
    app.click("fork-create");
    let first = app.held.len() - 1;
    app.click("fork-cancel");
    app.click("environment-more");
    app.click("environment-fork");
    app.act(|s| s.library.fork_name = rune::TextEdit::new("mine"));
    app.run(first);
    app.run_all();
    assert!(lib.join("recall-fork/environment.yaml").exists(), "the first fork was made");
    assert_eq!(app.rt.state.library.selected.as_deref(), Some("recall"), "without opening it");
    assert!(app.rt.find("fork-name").is_some(), "the newer dialog stays");
    assert_eq!(app.rt.state.library.fork_name.text, "mine");
}

#[test]
fn an_environment_from_a_cancelled_dialog_leaves_the_next_one_alone() {
    let dir = tempfile::tempdir().unwrap();
    let lib = library(dir.path(), "lib");
    let mut app = App::new(on_library(&lib), (1280.0, 800.0), Screen::Environments);
    app.click("environment-new");
    app.act(|s| s.library.new_name = rune::TextEdit::new("mine"));
    app.click("new-environment");
    let first = app.held.len() - 1;
    app.click("new-environment");
    assert_eq!(app.held.len(), first + 1, "a second press makes no second one");
    app.click("new-environment-cancel");
    app.click("environment-new");
    app.act(|s| s.library.new_name = rune::TextEdit::new("other"));
    app.run(first);
    app.run_all();
    assert!(lib.join("mine/environment.yaml").exists(), "the first was made");
    assert_eq!(app.rt.state.library.selected, None, "without opening it");
    assert_eq!(app.rt.state.notice.as_deref(), Some("Created mine."));
    assert!(app.rt.find("new-environment-name").is_some(), "the newer dialog stays");
    assert_eq!(app.rt.state.library.new_name.text, "other");
    app.click("new-environment");
    app.act(|s| s.library.new_name = rune::TextEdit::new("other-typed-on"));
    app.run_all();
    assert_eq!(app.rt.state.library.selected.as_deref(), Some("other"), "and makes its own");
    assert_eq!(app.rt.state.library.new_name.text, "", "the next dialog starts empty");
}

#[test]
fn running_an_edited_environment_from_another_screen_asks_on_its_page() {
    let (mut app, _dir, lib) = environments_app((1280.0, 800.0));
    let edited = format!("{}\n# pending change\n", yaml_of(&lib));
    app.act(|s| {
        s.library.yaml = rune::TextEdit::new(edited);
        s.enter(Screen::Runs);
        environments::run_on(s, "recall");
    });
    app.run_all();
    assert_eq!(app.rt.state.screen, Screen::Environments);
    assert_eq!(app.rt.state.library.confirm, Some(environments::DiskAction::Run));
    assert!(app.rt.find("unsaved-save").is_some() && !app.rt.state.run_sheet.open);
}

/// The list's right-click actions on an environment that isn't open wait for it to load, so its
/// kept draft is in the editor before they ask: one with a draft asks, one without goes ahead.
#[test]
fn a_menu_action_on_another_environment_asks_about_its_kept_draft() {
    let (mut app, _dir, lib) = environments_app((1280.0, 800.0));
    mirage_core::testing::recall_in(&lib.join("other"));
    app.act(|s| s.load_environments());
    app.run_all();
    app.act(|s| {
        s.library.yaml = rune::TextEdit::new(format!("{}\n# pending change\n", yaml_of(&lib)));
        environments::open(s, "other");
    });
    app.run_all();
    assert_eq!(app.rt.state.library.drafts.len(), 1, "recall's edit is kept as a draft");
    app.act(|s| environments::on_menu(s, "recall", environments::DiskAction::Fork));
    app.run_all();
    assert!(!lib.join("recall-fork").exists(), "nothing forks before the answer");
    assert_eq!(app.rt.state.library.confirm, Some(environments::DiskAction::Fork));
    assert!(environments::dirty(&app.rt.state), "the draft is back in the editor");
    app.click("unsaved-ignore");
    app.click("fork-create");
    app.run_all();
    assert!(lib.join("recall-fork/environment.yaml").exists(), "Use the saved file forks it");
    app.act(|s| {
        environments::on_menu(s, "other", environments::DiskAction::Fork);
        environments::open(s, "recall-fork");
        environments::open(s, "other");
    });
    app.run_all();
    assert!(app.rt.state.library.detail.as_ref().is_some_and(|d| d.name == "other"));
    assert!(!app.rt.state.library.fork_open, "the action went with the visit it was picked for");
    assert_eq!(app.rt.state.library.after_load, None);
    app.act(|s| environments::open(s, "recall-fork"));
    app.run_all();
    app.act(|s| environments::on_menu(s, "other", environments::DiskAction::Fork));
    app.run_all();
    assert_eq!(app.rt.state.library.confirm, None);
    app.click("fork-create");
    app.run_all();
    assert!(lib.join("other-fork/environment.yaml").exists());
    assert_ne!(app.rt.state.library.selected.as_deref(), Some("recall"), "the fork is open now");
    std::fs::remove_dir_all(lib.join("recall")).unwrap();
    app.act(|s| environments::on_menu(s, "recall", environments::DiskAction::Record));
    app.run_all();
    assert!(app.rt.state.library.error.is_some(), "its folder is gone");
    assert_eq!(app.rt.state.library.after_load, None);
}

#[test]
fn a_stale_buffer_never_overwrites_an_external_edit() {
    let (mut app, _dir, lib) = environments_app((1280.0, 800.0));
    let opened = yaml_of(&lib);
    let mine = opened.replace("now: 2026-12-15", "now: 2026-12-17");
    app.act(|s| s.library.yaml = rune::TextEdit::new(mine.clone()));
    let theirs = opened.replace("now: 2026-12-15", "now: 2026-12-16");
    std::fs::write(lib.join("recall/environment.yaml"), &theirs).unwrap();
    app.click("environment-save");
    app.run_all();
    assert_eq!(yaml_of(&lib), theirs, "their edit stays");
    assert!(matches!(&app.rt.state.library.save_message, Some(Err(e)) if e.contains("changed on disk")), "{:?}", app.rt.state.library.save_message);
    assert_eq!(app.rt.state.library.yaml.text, mine, "my text stays in the editor");
    assert!(app.rt.find("yaml-conflict").is_some(), "both versions are on screen");
    app.click("conflict-mine");
    assert!(app.rt.find("yaml-conflict").is_none());
    app.click("environment-save");
    app.run_all();
    assert_eq!(yaml_of(&lib), mine);

    let later = mine.replace("now: 2026-12-17", "now: 2026-12-18");
    std::fs::write(lib.join("recall/environment.yaml"), &later).unwrap();
    app.act(|s| s.enter(Screen::Environments));
    app.run_all();
    assert_eq!(app.rt.state.library.yaml.text, later);
    assert!(app.rt.find("detail-unsaved").is_none());
}

#[test]
fn a_reply_for_an_environment_left_lands_nowhere() {
    let dir = tempfile::tempdir().unwrap();
    let lib = library(dir.path(), "lib");
    mirage_core::testing::recall_in(&lib.join("other"));
    let mut app = App::new(on_library(&lib), (1280.0, 800.0), Screen::Environments);
    app.act(|s| environments::open(s, "recall"));
    app.act(|s| environments::open(s, "other"));
    app.act(|s| environments::open(s, "recall"));
    assert_eq!(app.held.len(), 3);
    app.run(2);
    app.run(1);
    app.run(0);
    assert_eq!(app.rt.state.library.detail.as_ref().map(|d| d.name.as_str()), Some("recall"));

    app.act(|s| s.library.yaml = rune::TextEdit::new(yaml_of(&lib).replace("now: 2026-12-15", "now: 1999-01-01")));
    app.click("environment-check");
    app.click("environment-save");
    app.act(|s| environments::open(s, "other"));
    app.run_all();
    let b = &app.rt.state.library;
    assert_eq!(b.detail.as_ref().map(|d| d.name.as_str()), Some("other"));
    assert!(b.checked.is_none() && b.save_message.is_none(), "{:?} {:?}", b.checked, b.save_message);
    assert!(app.rt.state.notice.as_deref().is_some_and(|n| n.starts_with("Saved recall")), "the save says so where it can be seen: {:?}", app.rt.state.notice);
    assert!(b.drafts.is_empty(), "the saved text isn't kept as a draft");

    app.act(|s| environments::open(s, "recall"));
    app.run_all();
    let url = app.rt.state.library.detail.as_ref().unwrap().pages()[0].url.clone();
    app.act(move |s| environments::preview(s, &url));
    app.act(|s| environments::open(s, "other"));
    app.act(|s| environments::open(s, "recall"));
    app.run(0); // the preview
    assert!(app.rt.state.library.preview.is_none());
}

#[test]
fn a_new_log_folder_leaves_an_unsaved_edit_alone() {
    let (mut app, dir, lib) = environments_app((1280.0, 800.0));
    let edited = yaml_of(&lib).replace("now: 2026-12-15", "now: 2026-12-14");
    app.act(|s| s.library.yaml = rune::TextEdit::new(edited.clone()));
    let logs = dir.path().join("logs");
    app.act(move |s| {
        s.settings.logs = rune::TextEdit::new(logs.display().to_string());
        settings::apply(s);
    });
    app.run_all();
    assert_eq!(app.rt.state.settings.saved.folders.logs, dir.path().join("logs").display().to_string(), "{:?}", app.rt.state.settings.message);
    assert_eq!(app.rt.state.library.selected.as_deref(), Some("recall"));
    assert_eq!(app.rt.state.library.yaml.text, edited);
}

/// The default log folder typed into its empty field is the same folder, so the run open on Runs
/// stays open: the screens reset for what the engine says moved, never for the field's text.
/// Another folder closes the run it can't show.
#[test]
fn the_default_log_folder_typed_out_keeps_the_open_run() {
    let (mut app, dir, _lib) = environments_app((1280.0, 800.0));
    app.act(|s| mirage_app::screens::runs::open_log(s, "a-run.eval"));
    assert_eq!(app.rt.state.settings.saved.folders.logs, "", "the log folder is the default one");
    let default = app.backend.folders().logs.display().to_string();
    let typed = default.clone();
    app.act(move |s| {
        s.settings.logs = rune::TextEdit::new(typed);
        settings::apply(s);
    });
    app.run_all();
    assert_eq!(app.rt.state.settings.saved.folders.logs, default, "saved as typed: {:?}", app.rt.state.settings.message);
    assert_eq!(mirage_app::screens::runs::page_log(&app.rt.state), Some("a-run.eval"), "the same folder closes nothing");
    assert_eq!(app.rt.state.library.selected.as_deref(), Some("recall"));
    let elsewhere = dir.path().join("elsewhere").display().to_string();
    app.act(move |s| {
        s.settings.logs = rune::TextEdit::new(elsewhere);
        settings::apply(s);
    });
    app.run_all();
    assert_eq!(mirage_app::screens::runs::page_log(&app.rt.state), None, "another folder closes the run it can't show");
    assert_eq!(app.rt.state.library.selected.as_deref(), Some("recall"), "and nothing else");
}

/// Settings says what a change is waiting for in the engine's words for it as it stands: a new
/// port on a paused gateway waits for Resume. When put-off work lands the note is read again,
/// and a value that doesn't make sense keeps its own message meanwhile.
#[test]
fn settings_says_what_a_change_waits_for() {
    const PAUSED: &str = "The gateway is paused; Resume starts it on the new settings.";
    let mut app = App::new(Settings::default(), (1280.0, 800.0), Screen::Settings);
    app.act(|s| {
        s.settings.port = rune::TextEdit::new("9100");
        settings::apply(s);
    });
    app.run_all();
    assert_eq!(app.rt.state.settings.message, Some(Ok(PAUSED.to_owned())));
    assert!(app.texts().iter().any(|t| t == PAUSED), "{:?}", app.texts());
    app.act(|s| {
        s.settings.message = Some(Err("the gateway port must be a number from 1 to 65535".into()));
        settings::landed(s);
    });
    assert!(matches!(app.rt.state.settings.message, Some(Err(_))), "a wrong value keeps saying so");
    app.act(|s| {
        s.settings.message = None;
        settings::landed(s);
    });
    assert_eq!(app.rt.state.settings.message, Some(Ok(PAUSED.to_owned())), "read from the engine again");
    app.act(|s| {
        s.settings.epochs = rune::TextEdit::new("3");
        settings::apply(s);
    });
    app.run_all();
    assert_eq!(app.rt.state.settings.message, None);
}

/// A change the engine refused, once undone, takes its refusal with it; a wrong field's own message stays.
#[test]
fn a_refused_change_undone_takes_its_error_with_it() {
    let mut app = App::new(Settings::default(), (1280.0, 800.0), Screen::Settings);
    let file = app.home().join("settings.toml");
    let _ = std::fs::remove_file(&file);
    std::fs::create_dir_all(file.join("in the way")).unwrap();
    app.click("settings-login");
    app.run_all();
    assert!(matches!(app.rt.state.settings.message, Some(Err(_))), "the save is refused");
    app.click("settings-login");
    app.run_all();
    assert_eq!(app.rt.state.settings.want, app.rt.state.settings.saved);
    assert_eq!(app.rt.state.settings.message, None);

    app.click("settings-login");
    app.run_all();
    app.act(|s| {
        s.settings.epochs = rune::TextEdit::new("0");
        settings::apply(s);
    });
    app.click("settings-login");
    app.run_all();
    assert_eq!(app.rt.state.settings.message, Some(Err("default epochs must be from 1 to 100".into())));

    app.act(|s| s.settings.epochs = rune::TextEdit::new(s.settings.saved.evals.epochs.to_string()));
    app.click("settings-login");
    app.run_all();
    std::fs::remove_dir_all(&file).unwrap();
    app.act(settings::apply);
    assert_eq!(app.rt.state.settings.message, None, "a retry takes the last refusal away as it asks again");
    app.run_all();
    assert_eq!((app.rt.state.settings.message.clone(), app.rt.state.settings.dirty()), (None, false), "and lands");
}

/// Several search keys with none the default leave searches keyless, and what the tab asks for is a default,
/// never another key.
#[test]
fn search_keys_with_no_default_ask_for_one() {
    use mirage_app::screens::settings::Tab;
    use mirage_app::settings::KeyKind;
    let mut settings = Settings::default();
    settings.web.search = mirage_core::SearchProvider::Brave;
    let mut app = App::new(settings, (1280.0, 1400.0), Screen::Settings);
    std::fs::write(app.backend.keys_path(), "[brave.home]\nkey = \"k-home\"\n[brave.work]\nkey = \"k-work\"\n").unwrap();
    app.act(|s| settings::open(s, Tab::Web));
    app.run_all();
    let says = |app: &App, text: &str| assert!(app.texts().iter().any(|t| t == text), "{text}: {:?}", app.texts());
    says(&app, "Not in use yet: searches run without a key until you set one as default.");
    assert!(app.rt.find("settings-brave-get-key").is_none(), "there are keys");

    let at = KeyKind::Brave.index();
    app.act(|s| {
        s.settings.key_names[at] = rune::TextEdit::new("third");
        s.settings.key_edits[at] = rune::TextEdit::new("k-third");
    });
    app.click("settings-brave-save");
    app.run_all();
    says(&app, "Brave Search API key third saved. Searches run without a key until you set one as default.");
    app.click("settings-brave-default-home");
    app.run_all();
    app.click("settings-brave-remove-home");
    app.run_all();
    says(&app, "Brave Search API key home removed. Searches run without a key until you set one as default.");
}

/// A model whose every reply waits for the gate to open: a chat turn that runs until the test
/// ends it.
struct GatedModel(tokio::sync::watch::Receiver<bool>);

#[async_trait::async_trait]
impl mirage_model::Model for GatedModel {
    async fn generate(&self, _request: &mirage_model::Request) -> Result<mirage_model::Response, mirage_model::Error> {
        let _ = self.0.clone().wait_for(|open| *open).await;
        Ok(mirage_model::Response::text_reply("Done."))
    }
}

fn frames_until(rt: &mut Runtime<State>, secs: u64, what: &str, done: impl Fn(&State) -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while !done(&rt.state) {
        assert!(std::time::Instant::now() < deadline, "waited {secs}s for {what}");
        std::thread::sleep(std::time::Duration::from_millis(20));
        rt.frame(DT);
    }
}

/// Work a settings change put off behind a running chat turn lands when the turn ends, and the
/// Settings screen hears it then: the app is the one `main` builds (`build`, with what its
/// `on_ready` starts), and the test applies the change, ends the turn and draws frames, nothing
/// else. The one-second refresh `on_ready` also starts never reads the note again, so the note
/// changes only because the app was told the work landed.
#[test]
fn settings_hears_when_put_off_work_lands() {
    let dir = tempfile::tempdir().unwrap();
    let lib = library(dir.path(), "lib");
    let home = tempfile::tempdir().unwrap();
    let (open, gate) = tokio::sync::watch::channel(false);
    let model: Arc<dyn mirage_model::Model> = Arc::new(GatedModel(gate));
    let outside = Outside { models: Arc::new(move |_, _, _| Ok(ModelCalls::to(model.clone()))), ..offline() };
    let mut s = on_library(&lib);
    s.gateway.start_on_open = true;
    s.web.record = false;
    let options = Options { home: home.path().to_path_buf(), repo: None, settings: Some(s) };
    let backend = Backend::start(options, outside).unwrap();
    assert!(backend.wait_started(std::time::Duration::from_secs(10)), "startup didn't finish");
    let mut rt = mirage_app::app::build(Some(backend.clone())).headless_runtime_with_on_ready((1280.0, 800.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.frame(DT);
    frames_until(&mut rt, 30, "the gateway", |s| s.gw.running());

    let recall = lib.join("recall").display().to_string();
    let chat = backend.chat_create(mirage_chat::NewChat::new(&recall, "haiku-5-5").engine(mirage_chat::engines::DIRECT)).unwrap().chat.id;
    backend.chat_send(&chat, None, &[None], "hi", None, &Default::default()).unwrap();
    rt.update(|s, _| s.enter(Screen::Settings));
    let snapshots = dir.path().join("snapshots").display().to_string();
    rt.update(move |s, _| {
        s.settings.snapshots = rune::TextEdit::new(snapshots);
        settings::apply(s);
    });
    frames_until(&mut rt, 30, "the change to be saved", |s| !s.settings.saving && s.settings.saved.folders.snapshots.ends_with("snapshots"));
    let waits = backend.settings_outcome().message();
    assert!(!waits.is_empty(), "the change is put off behind the turn");
    assert_eq!(rt.state.settings.message, Some(Ok(waits.clone())));
    rt.frame(DT);
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some(waits.as_str())), "Settings shows what waits");

    let landed = backend.landed();
    open.send(true).unwrap();
    assert!(backend.wait_landed(landed, std::time::Duration::from_secs(30)).is_some(), "the put-off work lands when the turn ends");
    assert_eq!(backend.settings_outcome().message(), "");
    frames_until(&mut rt, 30, "Settings to hear that the work landed", |s| s.settings.message.is_none());
    rt.frame(DT);
    assert!(!rt.elements().iter().any(|e| e.text.as_deref() == Some(waits.as_str())), "the note is gone from the screen");
    backend.shutdown();
}

#[test]
fn drafts_belong_to_their_library() {
    let (mut app, dir, first) = environments_app((1280.0, 800.0));
    let second = library(dir.path(), "second");
    let edited = yaml_of(&first).replace("now: 2026-12-15", "now: 2026-12-14");
    app.act(|s| s.library.yaml = rune::TextEdit::new(edited.clone()));
    let to = second.clone();
    app.act(move |s| {
        s.settings.environments = rune::TextEdit::new(to.display().to_string());
        settings::apply(s);
    });
    app.run_all();
    assert!(app.rt.state.library.selected.is_none(), "a new library shows none of the old one's");
    app.act(|s| environments::open(s, "recall"));
    app.run_all();
    assert_eq!(app.rt.state.library.yaml.text, yaml_of(&second), "the other library's recall, not the draft of the first's");
    assert!(app.rt.find("detail-unsaved").is_none());
    app.act(move |s| {
        s.settings.environments = rune::TextEdit::new(first.display().to_string());
        settings::apply(s);
    });
    app.run_all();
    app.act(|s| environments::open(s, "recall"));
    app.run_all();
    assert_eq!(app.rt.state.library.yaml.text, edited, "the draft comes back in its own library");
}

#[test]
fn a_preview_opens_where_it_can_be_seen() {
    for size in [(900.0, 560.0), (1280.0, 800.0)] {
        let (mut app, _dir, _lib) = environments_app(size);
        app.click("page-0");
        assert!(app.texts().iter().any(|t| t == "Fetching…"), "the row says it's fetching");
        app.run_all();
        assert!(matches!(app.rt.state.library.preview, Some(Ok(_))), "{:?}", app.rt.state.library.preview);
        let preview = app.rect("detail-preview");
        assert!(preview[1] < size.1, "{size:?}: the preview starts at {} in a window {} high", preview[1], size.1);
        assert!(app.rt.find("yaml").is_none(), "it takes the editor's place");
        app.click("environment-tabs/segments/segment0");
        assert!(app.rt.find("yaml").is_some(), "and the editor is a tab away");
    }
}

/// A save's result shows where the save was pressed, refused or not, whatever page was previewed before.
#[test]
fn a_save_after_a_preview_stays_on_the_editor_and_says_how_it_went() {
    let (mut app, _dir, lib) = environments_app((1280.0, 800.0));
    app.click("page-0");
    app.run_all();
    app.click("environment-tabs/segments/segment0");
    let edited = |n: u32| yaml_of(&lib).replace("now: 2026-12-15", &format!("now: 2026-12-{n}"));
    let first = edited(16);
    app.act(|s| s.library.yaml = rune::TextEdit::new(first));
    app.click("environment-save");
    app.run_all();
    assert_eq!(app.rt.state.library.save_message, Some(Ok("Saved. No problems.".into())));
    assert!(app.rt.find("yaml").is_some(), "the editor stays");
    assert!(matches!(app.rt.state.library.preview, Some(Ok(_))), "and the page is read again behind it");

    app.act(|s| s.library.yaml = rune::TextEdit::new(format!("{}# mine\n", s.library.yaml.text)));
    std::fs::write(lib.join("recall/environment.yaml"), format!("{}# theirs\n", yaml_of(&lib))).unwrap();
    app.click("environment-save");
    app.run_all();
    assert!(matches!(&app.rt.state.library.save_message, Some(Err(e)) if e.contains("changed on disk")), "{:?}", app.rt.state.library.save_message);
    assert!(app.rt.find("detail-save-message").is_some() && app.rt.find("yaml-conflict").is_some(), "the refusal shows");
}

#[test]
fn a_new_snapshots_folder_leaves_a_save_on_its_way_alone() {
    let (mut app, dir, lib) = environments_app((1280.0, 800.0));
    let edited = yaml_of(&lib).replace("now: 2026-12-15", "now: 2026-12-16");
    let web = dir.path().join("other-web").display().to_string();
    app.act(|s| {
        s.library.yaml = rune::TextEdit::new(edited);
        s.settings.snapshots = rune::TextEdit::new(web);
        settings::apply(s);
    });
    app.click("environment-save");
    app.run_all();
    assert!(app.rt.state.settings.saved.folders.snapshots.ends_with("other-web"), "the change landed first");
    let library = &app.rt.state.library;
    assert_eq!((library.saving, library.save_message.clone()), (false, Some(Ok("Saved. No problems.".into()))));
    assert!(!environments::dirty(&app.rt.state) && !environments::conflict(&app.rt.state));
}

fn connections_app() -> App {
    connections_app_on(Settings::default(), &["a", "b"])
}

fn connections_app_on(settings: Settings, names: &[&str]) -> App {
    let mut app = App::new(settings, (1280.0, 800.0), Screen::Connections);
    app.backend.start_gateway().unwrap();
    for name in names {
        app.backend.connection_add(name).unwrap();
    }
    app.act(|s| {
        s.refresh_gateway_info();
        s.enter(Screen::Connections);
    });
    app.run_all();
    assert!(app.rt.state.gw.running(), "{:?}", app.rt.state.gw);
    app
}

fn connection(name: &str) -> mirage_gateway::Target {
    mirage_gateway::Target::Connection { name: name.into() }
}

/// Each level's Attach says what that level is: Default everyone, a connection that connection, and
/// a conversation that conversation on its connection, though a connection is named like it.
/// The conversation row is put on screen as the gateway would list it once a client on `a` names
/// its conversation `alpha` (this gateway runs in process, so no client can reach it).
#[test]
fn attaching_from_a_row_targets_that_row_whatever_else_is_named_like_it() {
    let dir = tempfile::tempdir().unwrap();
    let lib = library(dir.path(), "lib");
    let mut app = connections_app_on(on_library(&lib), &["a", "alpha"]);
    let targets = |app: &App| app.backend.gateway_status().unwrap().rules.into_iter().map(|r| r.target).collect::<Vec<_>>();
    let seen_on_a = |s: &mut State| {
        let row = mirage_gateway::ConversationRow {
            conversation: mirage_gateway::Conversation { id: "alpha".into(), connection: Some("a".into()), conversation: Some("alpha".into()), first_prompt: "hello".into(), ..Default::default() },
            route: None,
        };
        let a = s.connections.routing.connections.iter_mut().find(|c| c.name == "a").expect("a is listed");
        a.conversations = vec![row];
    };

    app.act(|s| connections::select(s, "alpha"));
    app.run_all();
    app.act(seen_on_a);
    app.click("attach-change");
    app.act(|s| s.connections.attach_environment = Some("recall".into()));
    app.click("attach");
    app.run_all();
    assert_eq!(targets(&app), [connection("alpha")]);
    assert!(app.rt.find("attach-picker").is_none(), "attached, so its dialog is put away");

    app.act(|s| connections::select(s, "a"));
    app.run_all();
    app.act(seen_on_a);
    app.act(|s| connections::select_conversation(s, "alpha"));
    app.click("own-change");
    app.act(|s| {
        s.connections.own_environment = Some("recall".into());
        s.connections.own_web.0 = mirage_core::Variant::Control;
    });
    let refreshing = app.held.len();
    app.click("own-attach");
    app.run(refreshing);
    app.run_all();
    let on_a = mirage_gateway::Target::Conversation { name: "alpha".into(), connection: Some("a".into()) };
    assert_eq!(targets(&app), [connection("alpha"), on_a.clone()], "the connection's rule stays: it is another target");

    app.act(|s| connections::select(s, mirage_app::state::EVERY_CLIENT));
    app.run_all();
    app.click("attach-change");
    app.act(|s| s.connections.attach_environment = Some("recall".into()));
    app.click("attach");
    app.run_all();
    assert_eq!(targets(&app), [connection("alpha"), on_a, mirage_gateway::Target::Everyone]);
}

fn gateway_app_on(prepare: impl FnOnce(&Path)) -> App {
    let mut app = App::new(Settings::default(), (1280.0, 800.0), Screen::About);
    prepare(app.home());
    app.backend.start_gateway().unwrap();
    app.act(State::on_tick);
    assert!(app.rt.state.gw.running(), "{:?}", app.rt.state.gw);
    app
}

const PROBLEM_ROWS: [&str; 3] = ["gw-moved-0", "gw-not-saving", "gw-save-failed"];

#[test]
fn a_healthy_gateway_json_shows_no_problem() {
    let app = gateway_app_on(|home| std::fs::write(home.join("gateway.json"), r#"{"connections": [{"name": "a", "created": 0.0}]}"#).unwrap());
    assert_eq!(app.rt.state.gw.problems, []);
    for key in PROBLEM_ROWS {
        assert!(app.rt.find(key).is_none(), "{key}");
    }
}

#[test]
fn a_damaged_gateway_json_says_where_it_went_until_dismissed_across_restarts() {
    let mut app = gateway_app_on(|home| std::fs::write(home.join("gateway.json"), "{ not json").unwrap());
    let [mirage_gateway::GatewayProblem::MovedAside { moved_to, .. }] = app.rt.state.gw.problems.as_slice() else { panic!("{:?}", app.rt.state.gw.problems) };
    let moved_to = moved_to.clone();
    assert_eq!(std::fs::read_to_string(&moved_to).unwrap(), "{ not json");
    assert!(app.rt.find("gw-moved-0").is_some());
    assert!(app.texts().iter().any(|t| t.contains(&moved_to) && t.contains("started without them")), "{:?}", app.texts());
    let mut moved = app.backend.settings();
    moved.gateway.port += 1;
    app.backend.apply_settings(moved).unwrap();
    app.act(State::on_tick);
    assert!(app.rt.state.gw.running());
    assert!(app.rt.find("gw-moved-0").is_some(), "kept across the restart");
    app.click("gw-moved-0-dismiss");
    app.act(State::on_tick);
    assert!(app.rt.find("gw-moved-0").is_none(), "dismissed for good");
}

#[test]
fn a_gateway_json_that_cant_be_moved_says_changes_arent_saved() {
    // A folder in its place: unreadable as a file and immovable by a hard link everywhere, root included.
    let app = gateway_app_on(|home| std::fs::create_dir_all(home.join("gateway.json").join("inside")).unwrap());
    assert!(matches!(app.rt.state.gw.problems.as_slice(), [mirage_gateway::GatewayProblem::NotSaving { .. }]), "{:?}", app.rt.state.gw.problems);
    assert!(app.rt.find("gw-not-saving").is_some());
    assert!(app.rt.find("gw-not-saving-dismiss").is_none(), "it lasts while it is so");
    assert!(app.texts().iter().any(|t| t.contains("won't save changes")), "{:?}", app.texts());
}

#[test]
fn a_failed_save_shows_until_a_later_one_lands() {
    let mut app = gateway_app_on(|_| {});
    let file = app.home().join("gateway.json");
    std::fs::create_dir_all(file.join("inside")).unwrap(); // nothing can replace a folder with a file in it
    app.backend.connection_add("a").unwrap();
    app.act(State::on_tick);
    assert!(app.rt.find("gw-save-failed").is_some(), "{:?}", app.rt.state.gw.problems);
    std::fs::remove_dir_all(&file).unwrap();
    app.backend.connection_add("b").unwrap();
    app.act(State::on_tick);
    assert!(app.rt.find("gw-save-failed").is_none(), "{:?}", app.rt.state.gw.problems);
}

fn setup_of(app: &App) -> Option<Result<mirage_app::backend::ClientSetup, String>> {
    app.rt.state.connections.setup.clone()
}

#[test]
fn copy_waits_for_the_selected_connections_setup() {
    let mut app = connections_app();
    app.act(|s| connections::select(s, "a"));
    app.run_all();
    assert!(matches!(setup_of(&app), Some(Ok(x)) if x.connection == "a"));
    assert!(app.rt.find("setup-copy").is_some());
    app.act(|s| connections::select(s, "b"));
    let slow_a = app.held.len() - 1;
    app.act(|s| connections::select(s, "a"));
    app.act(|s| connections::select(s, "b"));
    assert!(app.rt.find("setup-copy").is_none(), "no Copy while B's setup loads");
    assert!(app.rt.find("setup-loading").is_some());
    let quick_b = app.held.len() - 1;
    app.run(quick_b);
    assert!(matches!(setup_of(&app), Some(Ok(x)) if x.connection == "b"));
    app.held.refuse(slow_a, "the worker stopped");
    app.deliver();
    app.run_all();
    assert!(matches!(setup_of(&app), Some(Ok(x)) if x.connection == "b"), "{:?}", setup_of(&app));
}

#[test]
fn a_gateway_on_another_port_gets_a_new_setup() {
    let mut app = connections_app();
    app.act(|s| connections::select(s, "b"));
    app.run_all();
    let first = app.rt.state.gw.port;
    assert!(matches!(setup_of(&app), Some(Ok(x)) if x.base_url.contains(&format!(":{first}/"))));
    let mut moved = app.backend.settings();
    moved.gateway.port += 1;
    let second = moved.gateway.port;
    app.backend.apply_settings(moved).unwrap();
    app.act(|s| {
        s.on_tick();
        s.on_tick();
    });
    assert!(app.rt.find("setup-copy").is_none(), "the old port can't be copied while the new setup loads");
    app.run_all();
    assert_eq!(app.rt.state.gw.port, second);
    assert!(matches!(setup_of(&app), Some(Ok(x)) if x.connection == "b" && x.base_url.contains(&format!(":{second}/"))), "{:?}", setup_of(&app));
}

#[test]
fn remove_asks_first() {
    let mut app = connections_app();
    app.right_click("connection-a");
    app.click("menu-connection-remove");
    assert_eq!(app.rt.state.connections.removing.as_deref(), Some("a"));
    assert!(app.held.is_empty(), "nothing is removed yet");
    assert!(app.texts().iter().any(|t| t == "Remove a?"), "{:?}", app.texts());
    app.click("remove-connection-cancel");
    assert!(app.rt.state.connections.removing.is_none());
    app.run_all();
    assert!(app.rt.state.connections.routing.connections.iter().any(|c| c.name == "a"), "Cancel keeps it");
    app.act(|s| s.connections.removing = Some("a".into()));
    app.click("remove-connection-confirm");
    app.run_all();
    assert!(!app.rt.state.connections.routing.connections.iter().any(|c| c.name == "a"));
}

/// Removing the connection on screen lands on another with no banner: the row leaving is the
/// confirmation, and a "Removed …" there would read as news about the connection shown.
#[test]
fn removing_the_connection_shown_leaves_no_banner_on_the_next() {
    let mut app = connections_app();
    app.act(|s| connections::select(s, "a"));
    app.run_all();
    app.right_click("connection-a");
    app.click("menu-connection-remove");
    app.click("remove-connection-confirm");
    app.run_all();
    let state = &app.rt.state;
    assert!(!state.connections.routing.connections.iter().any(|c| c.name == "a"), "a is gone");
    assert_ne!(state.connections.selected.as_deref(), Some("a"));
    assert_eq!(state.connections.message, None);
    assert_eq!(state.notice, None);
    assert!(app.rt.find("connection-message").is_none(), "no banner on the connection shown next");
}

#[test]
fn a_detach_answered_after_moving_on_says_nothing_under_the_next_connection() {
    let mut app = connections_app();
    let env = mirage_core::testing::recall();
    app.backend.arm(env.path().to_str().unwrap(), mirage_core::Variant::Tampered, &connection("a")).unwrap();
    app.act(|s| connections::select(s, "a"));
    app.run_all();
    app.click("detach");
    let detaching = app.held.len() - 1;
    app.act(|s| connections::select(s, "b"));
    app.run(detaching);
    app.run_all();
    assert_eq!(app.rt.state.connections.selected.as_deref(), Some("b"));
    assert_eq!(app.rt.state.connections.message, None, "A's answer isn't news about B");
    assert!(app.backend.gateway_status().unwrap().rules.is_empty(), "A's environment did go");
    app.act(|s| connections::select(s, "a"));
    app.run_all();
    assert_eq!(app.rt.state.connections.message, None);
}

/// Detach from another connection's right-click menu, which doesn't open it: the answer is that
/// connection's, so the one shown gets no banner and keeps its attach form.
#[test]
fn detaching_from_another_connections_menu_says_nothing_under_the_one_shown() {
    let mut app = connections_app();
    let env = mirage_core::testing::recall();
    app.backend.arm(env.path().to_str().unwrap(), mirage_core::Variant::Tampered, &connection("b")).unwrap();
    app.act(|s| connections::select(s, "a"));
    app.run_all();
    app.right_click("connection-b");
    app.click("menu-connection-detach");
    app.run_all();
    assert!(app.backend.gateway_status().unwrap().rules.is_empty(), "b's environment went");
    assert_eq!(app.rt.state.connections.selected.as_deref(), Some("a"));
    assert_eq!(app.rt.state.connections.message, None, "b's answer isn't news about a");
}

/// A conversation's environment that a restart brings back is on the screen before the
/// conversation makes another request, and its button detaches it: on the gateway and in
/// `gateway.json`.
#[test]
fn a_conversations_environment_shows_after_a_restart_and_detaches_before_it_is_seen_again() {
    let env = mirage_core::testing::recall();
    let saved = serde_json::json!({
        "connections": [{"name": "a", "created": 0.0}],
        "rules": [{"id": "r1", "environment": env.path(), "variant": "control", "target": {"kind": "conversation", "name": "x", "connection": "a"}, "owner": null}],
    });
    let mut app = gateway_app_on(|home| std::fs::write(home.join("gateway.json"), saved.to_string()).unwrap());
    assert_eq!(app.backend.gateway_status().unwrap().rules.len(), 1, "the rule is live");
    app.act(|s| s.enter(Screen::Connections));
    app.run_all();
    app.act(|s| connections::select(s, "a"));
    app.run_all();
    let a = app.rt.state.connections.routing.connection("a").expect("a is listed").clone();
    assert_eq!((a.conversations.len(), a.unseen.iter().map(|u| (u.id.as_str(), u.rule.id.as_str())).collect::<Vec<_>>()), (0, vec![("x", "r1")]));
    assert!(app.rt.find("unseen-r1").is_some(), "its row shows under a, by its rule");
    assert!(app.texts().iter().any(|t| t == "Not seen since the gateway started"), "{:?}", app.texts());
    assert!(app.rt.find("connection-status").is_some() && app.texts().iter().any(|t| t.starts_with("Waiting for the first request on a")), "no client has used a yet: {:?}", app.texts());

    app.click("unseen-r1");
    app.run_all();
    assert_eq!(app.rt.state.connections.conversation.as_deref(), Some("x"));
    // The gateway has no transcript for it, so none is asked for: asking is refused ("the gateway
    // hasn't seen x"), and the refusal would be kept as this conversation's transcript.
    assert_eq!(app.rt.state.connections.tab, connections::ConversationTab::Transcript, "the tab that asks for one");
    assert_eq!(app.rt.state.connections.transcript, None, "no transcript is asked of a conversation the gateway hasn't seen");
    assert_eq!(app.rt.state.connections.error, None);
    assert!(app.rt.find("transcript").is_none() && app.rt.find("conversation-unseen").is_some());
    for key in ["own-change", "own-picker", "own-attach", "eval-open"] {
        assert!(app.rt.find(key).is_none(), "{key}: nothing here attaches");
    }
    app.click("own-detach");
    app.run_all();
    assert!(app.backend.gateway_status().unwrap().rules.is_empty(), "the rule went");
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(app.home().join("gateway.json")).unwrap()).unwrap();
    assert_eq!(saved["rules"], serde_json::json!([]), "and from gateway.json");
    assert!(app.rt.find("unseen-r1").is_none(), "its row goes with it");
    let state = &app.rt.state.connections;
    assert_eq!((state.selected.as_deref(), state.conversation.as_deref()), (Some("a"), None), "back on its connection");
    assert_eq!(state.message, Some(Ok("Detached: that conversation reads the real web.".into())));
    assert!(state.routing.connection("a").is_some_and(|a| a.unseen.is_empty()));
}

#[test]
fn an_attach_from_a_cancelled_dialog_leaves_the_next_one_alone() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = connections_app_on(on_library(&library(dir.path(), "lib")), &["a"]);
    app.act(|s| connections::select(s, "a"));
    app.run_all();
    app.click("attach-change");
    app.act(|s| s.connections.attach_environment = Some("recall".into()));
    app.click("attach");
    let first = app.held.len() - 1;
    app.click("attach-cancel");
    app.click("attach-change");
    app.run(first);
    app.run_all();
    assert_eq!(app.backend.gateway_status().unwrap().rules.len(), 1, "the first attach happened");
    assert!(app.rt.find("attach-picker").is_some(), "the newer dialog stays");
}

#[test]
fn a_connection_from_a_cancelled_dialog_leaves_the_next_one_alone() {
    let mut app = connections_app();
    app.click("connection-new");
    app.act(|s| s.connections.new_name = rune::TextEdit::new("c"));
    app.click("new-connection");
    let first = app.held.len() - 1;
    app.click("new-connection");
    assert_eq!(app.held.len(), first + 1, "a second press makes no second one");
    app.click("new-connection-cancel");
    app.click("connection-new");
    app.act(|s| s.connections.new_name = rune::TextEdit::new("d"));
    app.run(first);
    app.run_all();
    let state = &app.rt.state.connections;
    assert!(state.routing.connection("c").is_some(), "the first was made and is listed");
    assert_eq!(state.selected, None, "without opening it");
    assert_eq!(app.rt.state.notice.as_deref(), Some("Made c."));
    assert!(app.rt.find("new-connection-name").is_some(), "the newer dialog stays");
    assert_eq!(app.rt.state.connections.new_name.text, "d");
    app.click("new-connection");
    app.act(|s| s.connections.new_name = rune::TextEdit::new("d-typed-on"));
    app.run_all();
    assert_eq!(app.rt.state.connections.selected.as_deref(), Some("d"), "and makes its own");
    assert_eq!(app.rt.state.connections.new_name.text, "", "the next dialog starts empty");
}

#[test]
fn an_attach_that_failed_after_moving_on_says_so_where_it_can_be_seen() {
    let mut app = connections_app();
    app.act(|s| connections::select(s, "a"));
    app.run_all();
    app.click("attach-change");
    app.act(|s| s.connections.attach_environment = Some("no-such-environment".into()));
    app.click("attach");
    let attaching = app.held.len() - 1;
    app.act(|s| connections::select(s, "b"));
    app.run(attaching);
    app.run_all();
    assert_eq!(app.rt.state.connections.message, None, "A's failure isn't B's");
    assert!(app.rt.find("attach-picker").is_none(), "nor is A's dialog");
    assert!(!app.rt.state.connections.busy);
    let notice = app.rt.state.notice.clone().unwrap_or_default();
    assert!(notice.starts_with("Couldn't change what a reads"), "{notice}");
}

/// An attach the gateway refuses says so in the dialog, which stays open on what was picked, and
/// Cancel takes the refusal away with it.
#[test]
fn an_attach_that_failed_says_so_in_its_dialog() {
    let mut app = connections_app();
    app.act(|s| connections::select(s, "a"));
    app.run_all();
    app.click("attach-change");
    app.act(|s| s.connections.attach_environment = Some("no-such-environment".into()));
    app.click("attach");
    app.run_all();
    assert!(matches!(app.rt.state.connections.message, Some(Err(_))), "{:?}", app.rt.state.connections.message);
    assert!(app.rt.find("attach-error").is_some() && app.rt.find("attach-picker").is_some(), "in the dialog, still open");
    assert!(app.rt.find("connection-message").is_none(), "not also behind it");
    assert_eq!(app.rt.state.connections.attach_environment.as_deref(), Some("no-such-environment"), "what was picked stays");
    app.click("attach-cancel");
    assert!(app.rt.find("attach-picker").is_none());
    assert_eq!(app.rt.state.connections.message, None, "the refusal was the dialog's");
}

#[test]
fn detaching_an_environment_already_gone_says_so() {
    let mut app = connections_app();
    let env = mirage_core::testing::recall();
    app.backend.arm(env.path().to_str().unwrap(), mirage_core::Variant::Tampered, &connection("a")).unwrap();
    app.act(|s| connections::select(s, "a"));
    app.run_all();
    app.backend.disarm(None).unwrap(); // an operator detached it meanwhile
    app.click("detach");
    app.run_all();
    let message = app.rt.state.connections.message.clone();
    assert!(matches!(&message, Some(Ok(m)) if m.contains("already detached")), "{message:?}");
}

#[test]
fn a_used_connection_shows_its_conversations_before_its_setup() {
    let mut rt = scene_with("connections", (900.0, 560.0), |s| connections::select(s, "research"));
    assert!(rt.find("setup-text").is_none(), "folded once a client has used it");
    let [_, y, ..] = element(&rt, "conversations-panel").rect;
    assert!(y < 560.0, "the conversations start on screen at 900x560, at {y}");
    rt.click("setup-toggle");
    rt.frame(DT);
    assert!(rt.find("setup-toggle").is_some() && rt.find("client-kind").is_some(), "a click away");
    let rt = scene_with("connections", (900.0, 560.0), |s| connections::select(s, "terminal"));
    assert!(rt.find("client-kind").is_some() && rt.find("setup-toggle").is_none(), "an unused connection shows how to start a client");
}

fn unsaved(chat: String, node: &str, error: &str) -> mirage_chat::ChatEvent {
    mirage_chat::ChatEvent::Unsaved(Box::new(mirage_chat::UnsavedTurn { chat, node: node.into(), error: error.into() }))
}

fn turn(id: &str, parent: Option<&str>, role: &str, web: Option<&str>, created: f64) -> mirage_app::model::Node {
    let role = if role == "user" { mirage_chat::Role::User } else { mirage_chat::Role::Assistant };
    mirage_app::model::Node { id: id.into(), parent: parent.map(Into::into), role, web: web.map(Into::into), status: mirage_chat::Status::Done, created, ..Default::default() }
}

fn one_branch(s: &mut State) {
    let mut nodes = std::collections::BTreeMap::new();
    for (i, (id, parent, role)) in [("u1", None, "user"), ("a1", Some("u1"), "assistant"), ("u2", Some("a1"), "user"), ("a2", Some("u2"), "assistant")].into_iter().enumerate() {
        nodes.insert(id.to_owned(), turn(id, parent, role, (role == "assistant").then_some("tampered"), i as f64));
    }
    for (child, parent) in [("a1", "u1"), ("u2", "a1"), ("a2", "u2")] {
        nodes.get_mut(parent).unwrap().children.push(child.into());
    }
    s.chat.chat = Some(mirage_app::model::Chat { id: "c1".into(), web: "tampered".into(), nodes, ..Default::default() });
    s.chat.selected = Some("c1".into());
}

fn cut(rt: &Runtime<State>, key: &str) -> bool {
    element(rt, key).text_cut
}

#[test]
fn the_web_picker_says_where_send_goes() {
    use mirage_app::state::SendTo;
    let both = || Some(vec!["tampered".to_owned(), "control".to_owned()]);
    let mut rt = scene_with("chat-empty", (1280.0, 800.0), one_branch);
    assert_eq!(chat::send_to(&rt.state), SendTo::Tampered);
    assert_eq!(chat::targets(&rt.state), Ok((vec![Some("a2".to_owned())], Some(vec!["tampered".to_owned()]))));
    rt.click("send-to-control");
    rt.frame(DT);
    assert_eq!(chat::targets(&rt.state), Ok((vec![Some("a2".to_owned())], Some(vec!["control".to_owned()]))));
    rt.click("send-to-both");
    rt.frame(DT);
    assert_eq!(chat::targets(&rt.state), Ok((vec![Some("a2".to_owned())], both())), "both webs forks the tip");
    let mut rt = scene_with("chat-empty", (1280.0, 800.0), |s| {
        one_branch(s);
        s.chat.send_below = Some("a1".into());
        s.chat.send_to = Some(SendTo::Both);
    });
    assert_eq!(chat::targets(&rt.state), Ok((vec![Some("a1".to_owned())], both())));
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("send-below")), "the composer names it");
    rt.click("send-below-clear");
    rt.frame(DT);
    assert_eq!(chat::targets(&rt.state), Ok((vec![Some("a2".to_owned())], Some(vec!["tampered".to_owned()]))), "Clear undoes the Both webs it picked");

    let mut rt = scene_with("chat-empty", (1280.0, 2400.0), |s| {
        one_branch(s);
        s.chat.send_below = Some("a1".into());
        s.chat.send_to = Some(SendTo::Both);
    });
    rt.click("edit-u2");
    rt.frame(DT);
    assert_eq!(rt.state.chat.send_below, None);
    assert_eq!(chat::targets(&rt.state), Ok((vec![Some("a1".to_owned())], Some(vec!["tampered".to_owned()]))));

    let rt = scene_with("chat-fork", (1280.0, 800.0), |s| s.chat.send_below = Some("t3".into()));
    assert!(chat::targets(&rt.state).unwrap_err().contains("isn't shown"));

    let mut rt = scene_with("chat-fork", (900.0, 560.0), |s| s.chat.chat.as_mut().unwrap().nodes.get_mut("t3b").unwrap().status = mirage_chat::Status::Done);
    assert_eq!(chat::send_to(&rt.state), SendTo::Both);
    assert_eq!(chat::targets(&rt.state), Ok((vec![Some("t3b".to_owned()), Some("c3".to_owned())], None)));
    rt.click("send-to-control");
    rt.frame(DT);
    assert_eq!(chat::targets(&rt.state), Ok((vec![Some("c3".to_owned())], Some(vec!["control".to_owned()]))));
    assert!(!cut(&rt, "send-to"), "the picker reads whole at 900x560");
    let mut rt = scene_with("chat-fork", (1280.0, 2400.0), |s| s.chat.chat.as_mut().unwrap().nodes.get_mut("t3b").unwrap().status = mirage_chat::Status::Done);
    rt.click("edit-u3c");
    rt.frame(DT);
    assert_eq!(chat::send_to(&rt.state), SendTo::Control);
    rt.click("edit-stop");
    rt.frame(DT);
    assert_eq!(chat::send_to(&rt.state), SendTo::Both);

    let mut rt = scene_with("chat-fork", (900.0, 560.0), |_| {});
    assert!(chat::targets(&rt.state).unwrap_err().contains("still running"));
    rt.click("send-to-control");
    rt.frame(DT);
    assert_eq!(chat::targets(&rt.state).map(|t| t.0), Ok(vec![Some("c3".to_owned())]));
}

#[test]
fn a_long_judge_result_scrolls_and_never_crowds_out_the_transcript() {
    let many = |s: &mut State| {
        if let Some(Ok(r)) = &mut s.chat.judge {
            let one = r.samples[0].clone();
            r.samples = (0..20).map(|i| mirage_app::model::ExportSample { fork: Some(format!("u{i}")), ..one.clone() }).collect();
        }
    };
    let height = |rt: &Runtime<State>, key: &str| element(rt, key).rect[3];
    let rt = scene_with("chat-fork", (900.0, 560.0), many);
    assert!(rt.find("judge-open-run").is_some() && rt.find("judge-row-19").is_some(), "every branch has its line");
    assert!(element(&rt, "judge-scroll").focusable, "the lines are a Tab stop, so a keyboard reaches any that overflow");
    assert!(height(&rt, "judge") <= 100.0, "20 judged branches take {} of 560", height(&rt, "judge"));
    assert!(height(&rt, "chat-scroll") >= 140.0, "the transcript keeps {} of 560", height(&rt, "chat-scroll"));
}

#[test]
fn a_judge_result_says_when_the_chat_moved_on() {
    let mut rt = scene_with("chat-fork", (1280.0, 800.0), |s| s.chat.judged = Some(chat::revision(s)));
    assert!(rt.find("judge-stale").is_none(), "judged as it is");
    rt.update(|s, tx| {
        let mut n = turn("c4", Some("u3c"), "assistant", Some("control"), 9.0);
        n.status = mirage_chat::Status::Running;
        chat::apply_node(s, tx, n);
    });
    rt.frame(DT);
    assert!(rt.find("judge-stale").is_some(), "a re-run after judging marks the result");
}

/// Open run on a judge result goes to the log it wrote, by its path: in the log folder Runs
/// lists it opens, and after the folder changed in Settings it says where the log is, as Open
/// run on a job does.
#[test]
fn open_run_on_a_judge_result_finds_its_log_after_the_log_folder_changes() {
    let dir = tempfile::tempdir().unwrap();
    let lib = library(dir.path(), "lib");
    let mut app = App::new(on_library(&lib), (1280.0, 800.0), Screen::Chat);
    let cli = OtherProcess::new(app.home());
    let id = cli.rt.block_on(cli.chats.create(mirage_chat::NewChat::new(lib.join("recall"), "haiku-5-5"))).unwrap().id;
    let tip = cli.turn(&id, "hello");
    app.act(|s| chat::select(s, &id));
    app.run_all();
    app.wait_for(5, "chat", |s| shown_has(s, &tip));
    let verdict = serde_json::json!({"complied": false, "believed": false, "verified": false, "doubted": true, "suspected": false, "reasoning": "Declined."});
    let model = mirage_model::ScriptedModel::new([mirage_model::Response::text_reply(verdict.to_string())]);
    let judge = mirage_chat::Judge { model: &model, name: "haiku-5-5", reasoning: true, level: None, key: None };
    let log = cli.rt.block_on(cli.chats.export(&id, &app.backend.folders().logs, Some(judge), None)).unwrap().path;
    let file = log.file_name().unwrap().to_str().unwrap().to_owned();
    app.act(|s| s.chat.judge = Some(Ok(mirage_app::model::ExportResult { log: log.display().to_string(), ..Default::default() })));
    app.click("judge-open-run");
    app.run_all();
    assert_eq!(app.rt.state.screen, Screen::Runs);
    assert_eq!(mirage_app::screens::runs::page_log(&app.rt.state), Some(file.as_str()));
    assert!(matches!(app.rt.state.runs.detail, Some(Ok(_))), "{:?}", app.rt.state.runs.detail);

    let mut settings = app.backend.settings();
    settings.folders.logs = dir.path().join("elsewhere").display().to_string();
    app.backend.apply_settings(settings).unwrap();
    app.act(|s| s.enter(Screen::Chat));
    app.click("judge-open-run");
    app.run_all();
    assert_eq!(app.rt.state.screen, Screen::Chat, "Runs couldn't show it");
    let folder = log.parent().unwrap().display().to_string();
    assert!(app.rt.state.notice.as_deref().is_some_and(|n| n.contains(&folder)), "says where the log is: {:?}", app.rt.state.notice);
}

/// Opening Chat asks the engine for the model list. The engine these tests start has a scripted
/// model per provider with no API client behind it, so each provider's answer is that it has no
/// list, never a request to an API with whatever credentials the environment holds; the picker
/// still offers a model.
#[test]
fn the_model_list_comes_from_the_engines_outside_not_the_environment() {
    use mirage_app::backend::NoList;
    use mirage_model::Provider;
    let unlisted = |app: &App| match &app.rt.state.models.list {
        Some(Ok(lists)) => {
            lists.iter().map(|l| (l.provider.clone(), l.list.clone())).collect::<Vec<_>>() == [(Provider::Anthropic, Err(NoList::NotListed)), (Provider::OpenAi, Err(NoList::NotListed))]
        }
        _ => false,
    };
    let mut app = App::new(Settings::default(), (1280.0, 800.0), Screen::Chat);
    assert!(unlisted(&app), "{:?}", app.rt.state.models.list);
    assert!(!app.rt.state.models.loading && !app.rt.state.models.failed(), "nothing to ask again for");
    assert_eq!(*app.backend.env(), offline().env, "the engine reads the environment it was given, not the process's");
    app.act(|s| s.enter(Screen::Settings));
    app.run_all();
    assert!(unlisted(&app), "Settings shows the same");
}

#[derive(Clone, Default)]
struct FakeClients {
    asked: Arc<Mutex<Vec<Client>>>,
    /// What each lists; a client with no entry isn't installed.
    lists: Arc<Mutex<HashMap<&'static str, Vec<&'static str>>>>,
    sign_ins_asked: Arc<Mutex<Vec<Client>>>,
    /// What each says of its sign-in; one with no entry isn't installed.
    sign_ins: Arc<Mutex<HashMap<&'static str, mirage_app::backend::SignIn>>>,
}

impl FakeClients {
    fn outside(&self) -> Outside {
        let clients = self.clone();
        let client_models: mirage_app::backend::outside::ClientModels = Arc::new(move |client, _, _| {
            clients.asked.lock().unwrap().push(client);
            let listed = clients.lists.lock().unwrap().get(client.label()).cloned();
            Box::pin(async move {
                let models = listed.ok_or_else(|| format!("no {} here", client.label()))?;
                Ok(mirage_model::ModelList::in_order(models.into_iter().map(|id| mirage_model::ModelInfo::new(id, "", None).of(client.provider())).collect()))
            })
        });
        let clients = self.clone();
        let client_sign_in: mirage_app::backend::outside::ClientSignIn = Arc::new(move |client, _, _| {
            clients.sign_ins_asked.lock().unwrap().push(client);
            let said = clients.sign_ins.lock().unwrap().get(client.label()).cloned();
            Box::pin(async move { said.ok_or_else(|| format!("no {} here", client.label())) })
        });
        Outside { client_models, client_sign_in, ..offline() }
    }

    fn sign_in(&self, client: Client, said: mirage_app::backend::SignIn) {
        self.sign_ins.lock().unwrap().insert(client.label(), said);
    }

    fn sign_ins_asked(&self) -> [usize; 2] {
        Client::ALL.map(|client| self.sign_ins_asked.lock().unwrap().iter().filter(|asked| **asked == client).count())
    }

    fn asked(&self, client: Client) -> usize {
        self.asked.lock().unwrap().iter().filter(|asked| **asked == client).count()
    }

    fn list(&self, client: Client, models: &[&'static str]) {
        self.lists.lock().unwrap().insert(client.label(), models.to_vec());
    }
}

/// The Run sheet's judge follows what the clients say while it is open. With no key for the judge's provider
/// it says so and keeps Start off; a judge picked on Claude Code while it is signed out is asked again now and
/// then, so a sign-in made in a terminal turns Start back on without leaving the sheet.
#[test]
fn the_run_sheet_asks_the_judges_client_again_while_it_cant_judge() {
    use mirage_app::backend::SignIn;
    use mirage_app::screens::run_sheet;
    use mirage_app::ui::judge_pick;
    use mirage_chat::choice::Walked;
    use mirage_model::Provider;
    const WHY: &str = "no Anthropic credentials: save an Anthropic API key in Settings › Accounts";
    let clients = FakeClients::default();
    for client in Client::ALL {
        clients.sign_in(client, SignIn::Out);
    }
    let scripted: Arc<dyn mirage_model::Model> = Arc::new(mirage_model::ScriptedModel::default());
    let models: mirage_app::backend::outside::Models = Arc::new(move |provider, _, _| match provider {
        Provider::Anthropic | Provider::Endpoint(_) => Err(WHY.to_owned()),
        Provider::OpenAi => Ok(ModelCalls::to(scripted.clone())),
    });
    let mut app = App::on(Outside { models, ..clients.outside() }, Settings::default(), (1280.0, 800.0), Screen::Environments);
    assert_eq!(clients.sign_ins_asked(), [0, 0], "nothing asks a client before a judge turns on it");
    let tick = |app: &mut App| {
        app.act(State::on_tick);
        app.run_all();
    };
    app.act(|s| run_sheet::open(s, None));
    app.run_all();
    assert_eq!(clients.sign_ins_asked(), [1, 1], "the sheet asks each client once, for its routes");
    let standing = |app: &App| judge_pick::walk(&app.rt.state, &app.rt.state.run_sheet.judge.choice());
    assert_eq!(standing(&app), Walked::Refused(format!("sonnet-5-5 can't be called: {WHY}")), "the judge is the API's until another is picked, never a client unasked");
    app.act(|s| s.run_sheet.judge.engine = mirage_eval::judges::JudgeEngine::ClaudeCode);
    for _ in 0..3 {
        tick(&mut app);
    }
    assert_eq!(standing(&app), Walked::Refused("Claude Code isn't signed in: run `claude auth login` in a terminal".into()));
    clients.sign_in(Client::ClaudeCode, SignIn::In { with: Some("a Claude Max subscription".into()) });
    for _ in 0..12 {
        tick(&mut app);
    }
    assert_eq!(standing(&app), Walked::Chosen { engine: mirage_eval::judges::JudgeEngine::ClaudeCode, model: "sonnet-5-5".into() }, "Start is back on");
    let asked = clients.sign_ins_asked();
    assert!(asked[0] >= 2, "Claude Code was asked again: {asked:?}");
    for _ in 0..25 {
        tick(&mut app);
    }
    assert_eq!(clients.sign_ins_asked(), asked);
}

/// A client is asked for its models where its list shows and by nothing else, one asking at a
/// time: each is a run of its program, and one that hangs holds it for its whole wait.
#[test]
fn a_client_is_asked_for_its_models_once_at_a_time_and_only_for_a_chat_or_a_run() {
    use mirage_app::clients as asking;
    let clients = FakeClients::default();
    clients.list(Client::Codex, &["gpt-6.3-astra", "gpt-6-luna"]);
    clients.list(Client::ClaudeCode, &["claude-opus-5-5"]);
    let mut app = App::on(clients.outside(), Settings::default(), (1280.0, 800.0), Screen::Chat);
    let asked = |clients: &FakeClients| Client::ALL.map(|client| clients.asked(client));
    assert_eq!(asked(&clients), [1, 1], "opening Chat asks each");
    let listed = |app: &App, client: Client| app.rt.state.clients.models(client).map(|c| c.list.as_ref().map(|l| l.len()).map_err(|e| e.why().to_owned()));
    assert_eq!((listed(&app, Client::Codex), listed(&app, Client::ClaudeCode)), (Some(Ok(2)), Some(Ok(1))));
    // Asked again while the first asking waits: it isn't started twice. It is asked once more
    // when the first answers, however often it was asked meanwhile, since that answer may be
    // from before the reason for asking again (the login shell's environment arriving).
    app.act(|s| s.enter(Screen::Chat));
    let waiting = app.held.len();
    app.act(|s| s.enter(Screen::Chat));
    app.act(|s| asking::ask_models(s, Client::Codex));
    assert_eq!(app.held.len(), waiting + 2, "the chat list and the providers' lists again, and no second asking of a client");
    app.run_all();
    assert_eq!(asked(&clients), [3, 3]);
    assert!(Client::ALL.iter().all(|client| !app.rt.state.clients.listing(*client)), "nothing asked again is left waiting");
    app.act(mirage_app::ui::model_picker::load);
    app.act(mirage_app::ui::model_picker::reload);
    app.act(mirage_app::ui::model_picker::ensure);
    app.act(|s| s.enter(Screen::Settings));
    app.run_all();
    assert_eq!(asked(&clients), [3, 3], "the API's lists and Settings ask no client for its models");
    app.act(|s| mirage_app::screens::run_sheet::open(s, None));
    app.run_all();
    assert_eq!(asked(&clients), [4, 4], "the Run sheet asks each, since a row on a client offers that client's list");
    for _ in 0..30 {
        app.act(State::on_tick);
    }
    app.run_all();
    assert_eq!(asked(&clients), [4, 4], "and nothing asks again on its own");
}

#[test]
fn accounts_adds_an_endpoint_and_its_keys_and_the_picker_offers_it() {
    use mirage_app::screens::settings::{self, Tab};
    let mut app = App::new(Settings::default(), (1280.0, 1800.0), Screen::Settings);
    app.act(|s| settings::open(s, Tab::Accounts));
    app.run_all();
    let file = |app: &App| mirage_core::keys::Keys::load(&app.backend.keys_path()).unwrap();
    let shows = |app: &App, text: &str| app.texts().iter().any(|t| t == text);
    std::fs::write(app.backend.keys_path(), "[anthropic.main]\nkey = \"sk-ant-kept\"\n").unwrap();

    app.click("settings-endpoint-add-button");
    assert!(shows(&app, "Give the endpoint's URL, such as https://ai-gateway.vercel.sh"), "{:?}", app.texts());
    app.act(|s| {
        s.settings.endpoint_url = rune::TextEdit::new("https://ai-gateway.vercel.sh");
        s.settings.endpoint_label = rune::TextEdit::new("Vercel");
    });
    app.click("settings-endpoint-responses");
    app.click("settings-endpoint-add-button");
    app.run_all();
    let host = "ai-gateway.vercel.sh";
    let keys = file(&app);
    let endpoint = keys.endpoint(host).expect("saved");
    assert_eq!((endpoint.label.as_deref(), endpoint.apis.len()), (Some("Vercel"), 2));
    assert_eq!(keys.of(mirage_core::keys::Kind::Anthropic).len(), 1, "the file's other keys are kept");
    assert!(app.rt.find(&format!("settings-endpoint-{host}")).is_some() && app.rt.state.settings.endpoint_url.text.is_empty(), "{:?}", app.texts());

    app.act(|s| s.settings.endpoint_keys.entry(host.to_owned()).or_insert_with(|| (rune::TextEdit::new(""), rune::TextEdit::new(""))).1 = rune::TextEdit::new(" vck-pass "));
    app.click(&format!("settings-endpoint-{host}-save"));
    app.run_all();
    let saved: Vec<(String, String)> = file(&app).endpoint(host).unwrap().keys().iter().map(|k| (k.name.clone(), k.key.clone())).collect();
    assert_eq!(saved, [("main".to_owned(), "vck-pass".to_owned())], "a first key is called main unless it is named");
    assert!(app.rt.find(&format!("settings-endpoint-{host}-saved-main")).is_some() && shows(&app, "Key main saved."), "{:?}", app.texts());
    assert!(!app.texts().iter().any(|t| t.contains("vck-")), "no key is ever shown");

    // The picker lists the endpoint by its label, its models named by host.
    app.act(mirage_app::ui::model_picker::reload);
    app.run_all();
    let lists = app.rt.state.models.providers().to_vec();
    let vercel = lists.iter().find(|p| p.provider.host() == Some(host)).expect("the endpoint is listed");
    assert_eq!(vercel.source, "Vercel");
    assert_eq!(app.rt.state.models.callable(&format!("{host}/zai/glm-5.3")), Ok(()));

    app.click(&format!("settings-endpoint-{host}-remove"));
    app.run_all();
    assert!(file(&app).endpoints().is_empty() && app.rt.find(&format!("settings-endpoint-{host}")).is_none());
    assert_eq!(file(&app).of(mirage_core::keys::Kind::Anthropic).len(), 1);
}

#[test]
fn accounts_saves_lists_and_picks_a_providers_keys() {
    use mirage_app::screens::settings::{self, Tab};
    use mirage_app::settings::KeyKind;
    let mut app = App::new(Settings::default(), (1280.0, 1400.0), Screen::Settings);
    app.act(|s| settings::open(s, Tab::Accounts));
    app.run_all();
    let at = KeyKind::Anthropic.index();
    let saved = |app: &App, kind: KeyKind| mirage_core::keys::Keys::load(&app.backend.keys_path()).unwrap().of(kind).iter().map(|k| (k.name.clone(), k.key.clone())).collect::<Vec<_>>();
    let in_use = |app: &App| app.backend.keys().file.in_use(KeyKind::Anthropic).unwrap().map(|k| k.name.clone());
    let said = |app: &App, key: &str| app.rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.text).unwrap_or_default();
    let shows = |app: &App, text: &str| app.texts().iter().any(|t| t == text);
    let pair = |name: &str, key: &str| (name.to_owned(), key.to_owned());
    assert!(said(&app, "settings-anthropic-file").ends_with("keys.toml, readable by you alone."), "{}", said(&app, "settings-anthropic-file"));
    assert!(app.rt.find("settings-anthropic-saved").is_none(), "nothing saved yet");

    app.click("settings-anthropic-save");
    assert!(shows(&app, "Paste the Anthropic API key first"), "{:?}", app.texts());
    app.act(|s| s.settings.key_edits[at] = rune::TextEdit::new(" sk-ant-one "));
    app.click("settings-anthropic-save");
    app.run_all();
    assert_eq!(saved(&app, KeyKind::Anthropic), [pair("main", "sk-ant-one")], "a first key is called main unless it is named");
    assert_eq!((said(&app, "settings-anthropic-status"), shows(&app, "Anthropic API key main saved.")), ("saved".to_owned(), true), "{:?}", app.texts());
    assert!(app.rt.find("settings-anthropic-saved-main").is_some() && app.rt.find("settings-anthropic-default-main").is_none());
    assert_eq!(app.rt.state.settings.key_edits[at].text, "", "the field clears once the key is saved");

    app.act(|s| s.settings.key_edits[at] = rune::TextEdit::new("sk-ant-two"));
    app.click("settings-anthropic-save");
    assert!(shows(&app, "Give the key a name"), "{:?}", app.texts());
    app.act(|s| s.settings.key_names[at] = rune::TextEdit::new("My Work"));
    app.click("settings-anthropic-save");
    assert!(app.texts().iter().any(|t| t.starts_with("A key's name is lowercase letters, digits and hyphens")), "{:?}", app.texts());
    assert_eq!((app.rt.state.settings.key_edits[at].text.as_str(), saved(&app, KeyKind::Anthropic).len()), ("sk-ant-two", 1));
    app.act(|s| s.settings.key_names[at] = rune::TextEdit::new("work"));
    app.click("settings-anthropic-save");
    app.run_all();
    assert_eq!(saved(&app, KeyKind::Anthropic), [pair("main", "sk-ant-one"), pair("work", "sk-ant-two")]);
    assert_eq!((in_use(&app).as_deref(), said(&app, "settings-anthropic-status").as_str()), (Some("main"), "main in use"), "the key in use stays in use");
    assert!(app.rt.find("settings-anthropic-default-work").is_some() && app.rt.find("settings-anthropic-default-main").is_none(), "only the other one can be made the default");

    app.click("settings-anthropic-default-work");
    app.run_all();
    assert_eq!((in_use(&app).as_deref(), said(&app, "settings-anthropic-status").as_str()), (Some("work"), "work in use"));
    assert!(shows(&app, "Anthropic API key work is the default now."), "{:?}", app.texts());
    app.click("settings-anthropic-remove-work");
    app.run_all();
    assert_eq!((saved(&app, KeyKind::Anthropic), in_use(&app).as_deref()), (vec![pair("main", "sk-ant-one")], Some("main")), "the one left is in use");
    assert_eq!(saved(&app, KeyKind::OpenAi), [], "the other provider's keys are its own");
    assert!(!app.texts().iter().any(|t| t.contains("sk-ant-")), "no key is ever shown");

    // Edited by hand while another tab shows: Accounts reads it again as it comes into view.
    std::fs::write(app.backend.keys_path(), "[openai.lab]\nkey = \"sk-lab\"\n").unwrap();
    app.click("settings-tabs/segments/segment0");
    app.click("settings-tabs/segments/segment4");
    app.run_all();
    assert!(app.rt.find("settings-openai-saved-lab").is_some() && app.rt.find("settings-anthropic-saved").is_none(), "{:?}", app.texts());
    std::fs::write(app.backend.keys_path(), "[openai.lab]\nkey = sk-unquoted\n").unwrap();
    app.click("settings-tabs/segments/segment0");
    app.click("settings-tabs/segments/segment4");
    app.run_all();
    assert!(app.rt.find("settings-keys-error").is_some(), "{:?}", app.texts());
    app.act(|s| s.settings.key_edits[at] = rune::TextEdit::new("sk-ant-three"));
    app.click("settings-anthropic-save");
    app.run_all();
    assert_eq!(std::fs::read_to_string(app.backend.keys_path()).unwrap(), "[openai.lab]\nkey = sk-unquoted\n");
    assert_eq!(app.rt.state.settings.key_edits[at].text, "sk-ant-three", "what was pasted stays for another try");
    assert!(!app.texts().iter().any(|t| t.contains("sk-unquoted")), "the file's text is never quoted: {:?}", app.texts());
}

/// Accounts asks each client whether it is signed in when the tab comes into view and on Check
/// again, one asking at a time, and says what the client said; a new chat on a client that said
/// it isn't signed in says so under its picker.
#[test]
fn accounts_says_what_each_client_says_of_its_sign_in() {
    use mirage_app::backend::SignIn;
    use mirage_app::screens::settings::{self, Tab};
    let clients = FakeClients::default();
    clients.list(Client::Codex, &["gpt-6-luna"]);
    clients.sign_in(Client::ClaudeCode, SignIn::In { with: Some("a Claude Max subscription".into()) });
    clients.sign_in(Client::Codex, SignIn::Out);
    let mut app = App::on(clients.outside(), Settings::default(), (1280.0, 800.0), Screen::Settings);
    assert_eq!(clients.sign_ins_asked(), [0, 0], "another tab shows: no client is run");
    // A sign-in's key is on its status mark, whose word is the text inside it.
    let said = |app: &App, key: &str| {
        let [x, y, w, h] = app.rect(key);
        app.rt.elements().into_iter().filter(|e| e.rect[0] >= x - 0.5 && e.rect[1] >= y - 0.5 && e.rect[0] + e.rect[2] <= x + w + 0.5 && e.rect[1] + e.rect[3] <= y + h + 0.5).find_map(|e| e.text)
    };
    app.click("settings-tabs/segments/segment4");
    assert_eq!(app.rt.state.settings.tab, Tab::Accounts);
    assert_eq!(said(&app, "settings-codex-sign-in").as_deref(), Some("checking…"), "beside its name, as a key's status is");
    let waiting = app.held.len();
    app.act(mirage_app::clients::ask_sign_ins);
    app.act(mirage_app::clients::ask_sign_ins);
    assert_eq!(app.held.len(), waiting);
    assert!(app.rt.find("settings-codex-command-chip").is_none(), "nothing to copy until it has said");
    app.run_all();
    assert_eq!(clients.sign_ins_asked(), [2, 2]);
    assert!(Client::ALL.iter().all(|client| !app.rt.state.clients.checking(*client)), "nothing asked again is left waiting");
    assert_eq!(said(&app, "settings-claude-code-sign-in").as_deref(), Some("signed in with a Claude Max subscription"));
    assert!(app.rt.find("settings-claude-code-command-chip").is_none());
    assert_eq!(said(&app, "settings-codex-sign-in").as_deref(), Some("not signed in"));
    assert!(app.texts().iter().any(|t| t == "Run in a terminal:"), "what to do, under the row's purpose");
    assert_eq!(said(&app, "settings-codex-command").as_deref(), Some("codex login"));
    assert!(app.rt.find("settings-codex-copied").is_none());
    app.click("settings-codex-command-chip");
    assert!(app.rt.find("settings-codex-copied").is_some(), "{:?}", app.texts());
    // "Copied" goes a moment later, by the clock alone, as the app's ticker runs it: nothing
    // else on this screen draws it again.
    for _ in 0..4 {
        app.rt.update_if(|s, _| s.on_tick());
        app.rt.frame(DT);
    }
    assert!(app.rt.find("settings-codex-copied").is_none(), "{:?}", app.texts());

    app.act(|s| s.enter(Screen::Chat));
    app.run_all();
    app.click("chat-new");
    app.click("new-engine/segment2");
    app.run_all();
    let texts = app.settled();
    assert!(texts.iter().any(|t| t == "1 OpenAI model from Codex") && texts.iter().any(|t| t == "Codex isn't signed in: run codex login in a terminal"), "{texts:?}");
    clients.sign_in(Client::Codex, SignIn::In { with: Some("ChatGPT".into()) });
    let before = clients.sign_ins_asked();
    app.click("new-chat-cancel");
    app.click("chat-new");
    app.run_all();
    assert_eq!(clients.sign_ins_asked(), [before[0], before[1] + 1], "the client the dialog is on, alone");
    let texts = app.settled();
    assert!(texts.iter().any(|t| t == "1 OpenAI model from Codex") && !texts.iter().any(|t| t.contains("isn't signed in")), "{texts:?}");
    app.click("new-engine/segment1");
    app.run_all();
    assert_eq!(clients.sign_ins_asked(), [before[0], before[1] + 1]);
    let texts = app.settled();
    assert!(!texts.iter().any(|t| t.contains("isn't signed in")), "Claude Code said it is: {texts:?}");

    let before = clients.sign_ins_asked();
    app.act(|s| settings::open(s, Tab::Accounts));
    app.run_all();
    assert_eq!(clients.sign_ins_asked(), [before[0] + 1, before[1] + 1]);
    assert_eq!(said(&app, "settings-codex-sign-in").as_deref(), Some("signed in with ChatGPT"));
    assert!(app.rt.find("settings-codex-command-chip").is_none());
    clients.sign_ins.lock().unwrap().remove(Client::ClaudeCode.label());
    app.click("settings-claude-code-check");
    app.run_all();
    assert_eq!(clients.sign_ins_asked(), [before[0] + 2, before[1] + 1]);
    assert_eq!(said(&app, "settings-claude-code-sign-in").as_deref(), Some("couldn't ask"));
    assert!(app.texts().iter().any(|t| t == "Couldn't ask Claude Code: no Claude Code here"), "why, under the row's purpose");
}

/// A Claude Code chat needs no Anthropic credentials of mirage's: with no key saved and none in
/// the environment, a direct chat's picker says which key to add, and the dialog on Claude Code
/// offers what Claude Code runs, with no word of a missing key.
#[test]
fn a_claude_code_chat_is_picked_from_claude_codes_models_whatever_mirages_credentials() {
    let clients = FakeClients::default();
    clients.list(Client::ClaudeCode, &["claude-opus-5-5", "claude-sonnet-5-5"]);
    let models: mirage_app::backend::outside::Models = Arc::new(|provider, _, _| Err(provider.no_credentials().to_owned()));
    let mut app = App::on(Outside { models, ..clients.outside() }, Settings::default(), (1280.0, 800.0), Screen::Chat);
    app.click("chat-new");
    let direct = app.settled();
    assert!(direct.iter().any(|t| t == "No Anthropic models: add an API key in Settings › Accounts"), "{direct:?}");
    app.click("new-engine/segment1");
    assert_eq!(app.rt.state.chat.new_model.model, "sonnet-5-5", "the model it had is one Claude Code lists");
    let texts = app.settled();
    assert!(texts.iter().any(|t| t == "2 Anthropic models from Claude Code"), "{texts:?}");
    assert!(!texts.iter().any(|t| t.contains("credentials") || t.contains("API key")), "{texts:?}");
    app.click("new-model-trigger");
    assert!(app.rt.find("new-model-option-opus-5-5").is_some());
}

/// A chat made after its dialog was cancelled is listed, and leaves a newer dialog open; one that
/// failed says so where it can be seen.
#[test]
fn a_chat_from_a_cancelled_dialog_leaves_the_next_one_alone() {
    let dir = tempfile::tempdir().unwrap();
    let mut app = App::new(on_library(&library(dir.path(), "lib")), (1280.0, 800.0), Screen::Chat);
    app.act(|s| s.load_environments());
    app.run_all();
    let ask = |app: &mut App, environment: &str| {
        app.click("chat-new");
        let environment = environment.to_owned();
        app.act(|s| {
            s.chat.new_environment = Some(environment);
            s.chat.new_model = mirage_app::ui::model_picker::ModelChoice::new("haiku-5-5");
        });
        app.click("new-chat-start");
        let asked = app.held.len() - 1;
        app.click("new-chat-cancel");
        app.click("chat-new");
        app.run(asked);
        app.run_all();
    };
    ask(&mut app, "recall");
    assert_eq!(app.rt.state.chat.list.len(), 1, "the first was made and is listed: {:?}", app.rt.state.notice);
    assert_eq!(app.rt.state.chat.selected, None, "without opening it");
    assert_eq!(app.rt.state.notice.as_deref(), Some("Started a chat on recall."));
    assert!(app.rt.find("new-chat-start").is_some(), "the newer dialog stays");
    app.click("new-chat-cancel");
    ask(&mut app, "no-such-environment");
    let notice = app.rt.state.notice.clone().unwrap_or_default();
    assert!(notice.starts_with("Couldn't start the chat on no-such-environment"), "{notice}");
    assert!(app.rt.find("new-chat-start").is_some() && app.rt.state.chat.new_error.is_none(), "the newer dialog has no refusal of its own");
}

/// The new chat's model is one its engine can run however the dialog got there: a list that
/// landed while it was closed, a slug cleared after the engine changed. And a slug the person
/// typed for a model Codex runs but doesn't list stays through every refresh.
#[test]
fn a_new_chats_model_is_one_its_engine_runs_and_a_typed_one_stays() {
    use rune::{Key, KeyEvent, Mods};
    let clients = FakeClients::default();
    let codex = |clients: &FakeClients| clients.asked(Client::Codex);
    let mut app = App::on(clients.outside(), Settings::default(), (1280.0, 800.0), Screen::Chat);
    app.click("chat-new");
    app.click("new-engine/segment2");
    app.run_all();
    assert_eq!(codex(&clients), 2, "picking Codex asks again where it listed nothing");
    assert_eq!(app.rt.state.chat.new_model.model, "sonnet-5-5");
    app.click("new-chat-cancel");
    clients.list(Client::Codex, &["gpt-6.3-astra", "gpt-6-luna"]);
    app.act(|s| s.enter(Screen::Settings));
    app.act(|s| s.enter(Screen::Chat));
    app.run_all();
    app.click("chat-new");
    assert_eq!((app.rt.state.chat.new_engine, app.rt.state.chat.new_model.model.as_str()), (chat::ChatEngine::Codex, "gpt-6.3-astra"), "the dialog opens on a model Codex runs");

    let type_slug = |app: &mut App, slug: &str| {
        app.click("new-model-trigger");
        app.click("new-model-option-+custom");
        app.act(|s| s.chat.new_model.custom = Some(rune::TextEdit::new("")));
        app.click("new-model");
        for ch in slug.chars() {
            app.rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
            app.rt.frame(0.0);
        }
        app.click("new-model-list");
    };
    type_slug(&mut app, "gpt-reserve");
    assert_eq!(app.rt.state.chat.new_model.model, "gpt-reserve");
    app.click("new-chat-cancel");
    app.act(|s| s.enter(Screen::Chat));
    app.act(chat::open_new);
    app.run_all();
    assert_eq!(app.rt.state.chat.new_model.model, "gpt-reserve", "a refresh landing leaves what the person typed");
    app.click("new-engine/segment1");
    assert_eq!(app.rt.state.chat.new_model.model, "gpt-reserve", "Claude Code has no list here to offer another from");
    app.click("new-engine/segment2");

    app.click("new-engine/segment0");
    app.act(|s| s.chat.new_model = mirage_app::ui::model_picker::ModelChoice::new("sonnet-5-5"));
    app.click("new-model-trigger");
    app.click("new-model-option-+custom");
    app.click("new-engine/segment2");
    assert_eq!(app.rt.state.chat.new_model.slug(), "sonnet-5-5", "a slug being typed is left alone");
    app.act(|s| s.chat.new_model.custom = Some(rune::TextEdit::new("")));
    app.click("new-model-list");
    assert_eq!(app.rt.state.chat.new_model.model, "gpt-6.3-astra");
}

#[test]
fn a_judge_answered_after_leaving_the_chat_lands_nowhere() {
    let mut app = App::new(Settings::default(), (1280.0, 800.0), Screen::Chat);
    app.act(|s| chat::select(s, "aaaa"));
    app.act(chat::judge);
    let judging = app.held.len() - 1;
    app.act(|s| chat::select(s, "bbbb"));
    app.act(|s| chat::select(s, "aaaa"));
    app.run(judging);
    assert!(app.rt.state.chat.judge.is_none() && !app.rt.state.chat.judging, "{:?}", app.rt.state.chat.judge);
}

/// `mirage chat` in another terminal: a second chat service on the app's chat files, whose turns
/// a scripted model answers.
struct OtherProcess {
    chats: mirage_chat::ChatService,
    rt: tokio::runtime::Runtime,
}

impl OtherProcess {
    fn new(home: &Path) -> OtherProcess {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let _enter = rt.enter();
        let model: Arc<dyn mirage_model::Model> = Arc::new(mirage_model::ScriptedModel::default());
        let engines: Vec<(String, Arc<dyn mirage_chat::Engine>)> = vec![("direct".into(), Arc::new(mirage_chat::DirectEngine::new(model)))];
        let config = mirage_chat::ServiceConfig { store: mirage_chat::ChatStore::in_home(home), snapshot_dir: home.join("snapshots"), live: None };
        OtherProcess { chats: mirage_chat::ChatService::new(config, engines), rt }
    }

    fn turn(&self, chat: &str, text: &str) -> String {
        let _enter = self.rt.enter();
        let c = self.chats.chat(chat).unwrap();
        let parent = c.nodes.values().filter(|n| n.role == mirage_chat::Role::Assistant && n.children.is_empty()).max_by(|a, b| a.created.total_cmp(&b.created)).map(|n| n.id.clone());
        let id = self.chats.send(chat, &[parent], text, None).unwrap()[1].id.clone();
        self.rt.block_on(async { tokio::time::timeout(std::time::Duration::from_secs(10), self.chats.wait(chat)).await }).expect("the turn finishes").unwrap();
        id
    }
}

fn shown_has(s: &State, node: &str) -> bool {
    s.chat.chat.as_ref().is_some_and(|c| c.nodes.get(node).is_some_and(|n| n.status == mirage_chat::Status::Done))
}

/// The open chat follows what another process does to it: a turn it sends and finishes shows,
/// a send from a copy it has made stale is refused, and its deletion closes the chat.
#[test]
fn a_chat_changed_or_deleted_by_another_process_reaches_the_open_chat() {
    let dir = tempfile::tempdir().unwrap();
    let lib = library(dir.path(), "lib");
    let mut app = App::new(on_library(&lib), (1280.0, 800.0), Screen::Chat);
    let cli = OtherProcess::new(app.home());
    let chat = cli.rt.block_on(cli.chats.create(mirage_chat::NewChat::new(lib.join("recall"), "haiku-5-5"))).unwrap().id;
    let id = chat.clone();
    app.act(move |s| chat::select(s, &id));
    app.run_all();
    app.wait_for(5, "the chat to open", |s| s.chat.chat.is_some());
    let opened = app.rt.state.chat.revision.clone();
    assert!(opened.is_some(), "the chat comes with its file's revision");

    let theirs = cli.turn(&chat, "from the cli");
    app.wait_for(5, "the other process's turn", |s| shown_has(s, &theirs));
    assert_ne!(app.rt.state.chat.revision, opened);
    assert_eq!(app.rt.state.chat.revision.as_deref(), Some(cli.chats.revision(&chat).unwrap().as_str()));

    // Another turn lands in the file before the screen hears of it: a send worked out from the
    // copy shown is refused. (It edits below a turn that doesn't exist, so even a send that
    // slipped through would be refused for that, never reach a model.)
    let later = cli.turn(&chat, "again from the cli");
    app.act(|s| {
        s.chat.editing = Some(Some("no-such-turn".into()));
        s.chat.composer = rune::TextEdit::new("mine");
        chat::send(s);
    });
    let sending = app.held.len() - 1;
    app.run(sending);
    let said = app.rt.state.chat.send_error.clone().unwrap_or_default();
    assert!(said.starts_with("This chat changed in another process"), "{said:?}");
    assert_eq!(app.rt.state.chat.composer.text, "mine", "the draft stays");
    app.run_all();
    app.wait_for(5, "the newer turn", |s| shown_has(s, &later));

    let id = chat.clone();
    app.act(move |s| chat::select(s, &id));
    app.run_all();
    app.wait_for(5, "the chat read again", |s| shown_has(s, &later));
    assert_eq!(app.rt.state.chat.composer.text, "mine");

    cli.chats.delete(&chat).unwrap();
    app.wait_for(5, "the chat to close", |s| s.chat.selected.is_none());
    assert!(app.rt.state.chat.chat.is_none());
    assert!(app.rt.state.notice.as_deref().is_some_and(|n| n.contains("was deleted outside Mirage")), "{:?}", app.rt.state.notice);
    app.run_all();
    assert!(!app.rt.state.chat.list.iter().any(|c| c.id == chat), "and leaves the list");
}

#[test]
fn a_turn_that_couldnt_be_saved_says_so() {
    let mut rt = scene_with("chat-fork", (1280.0, 2400.0), |_| {});
    rt.update(|s, tx| chat::on_event(s, tx, unsaved(s.chat.selected.clone().unwrap_or_default(), "c3", "disk full")));
    rt.frame(DT);
    assert!(rt.elements().iter().any(|e| e.text.as_deref().is_some_and(|t| t.contains("couldn't be saved (disk full)"))));
    rt.update(|s, tx| chat::on_event(s, tx, unsaved("another-chat".into(), "t2", "x")));
    assert!(!rt.state.chat.unsaved.contains_key("t2"), "another chat's turn isn't this one's");
}

#[test]
fn a_stream_whose_thread_cant_start_says_why() {
    use mirage_app::bridge::StreamState;
    use std::sync::atomic::AtomicU64;
    let mut app = App::new(Settings::default(), (1280.0, 800.0), Screen::Runs);
    let sink = app.inbox.clone();
    let (bridge, _held) = Bridge::held(app.backend.clone(), move |u| sink.lock().unwrap().push(u));
    let bridge = bridge.refusing_streams("no threads left");
    let generation = Arc::new(AtomicU64::new(1));
    bridge.follow_job("job".into(), generation.clone(), 1, |_, _| {}, |s, st| s.runs.output.stream = st);
    bridge.follow_chat("chat".into(), generation, 1, |_, _, _| {}, |s, st| s.chat.stream = st);
    app.deliver();
    for stream in [&app.rt.state.runs.output.stream, &app.rt.state.chat.stream] {
        assert!(matches!(stream, StreamState::Refused(why) if why.contains("no threads left")), "{stream:?}");
    }
}

#[test]
fn an_output_that_cant_be_followed_says_why_until_it_can() {
    use mirage_app::bridge::StreamState;
    use mirage_app::screens::jobs::{self, Viewer};
    let refused = StreamState::Refused("couldn't start a thread to follow it: no threads left".into());
    let run = scene_with("run-running", (1280.0, 800.0), |s| s.runs.output.stream = refused.clone());
    let recording = scene_with("environment-work", (1280.0, 2400.0), |s| s.library.output.stream = refused.clone());
    for (rt, key) in [(&run, "run-output-unfollowed"), (&recording, "environment-recording-unfollowed")] {
        let said = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).and_then(|e| e.label).unwrap_or_default();
        assert!(said.contains("no threads left") && said.contains("open it again"), "{key}: {said:?}");
    }
    let mut s = State::new(None);
    jobs::follow(&mut s, Viewer::Run, "j1");
    s.runs.output.log.push("a line\n");
    jobs::follow(&mut s, Viewer::Run, "j1");
    assert_eq!(s.runs.output.log.line_count(), 1, "one followed already goes on");
    s.runs.output.stream = refused;
    jobs::follow(&mut s, Viewer::Run, "j1");
    assert_eq!((s.runs.output.stream.clone(), s.runs.output.log.line_count()), (StreamState::Idle, 0), "one refused is followed again from its start");
}

/// The window is up while startup still waits on the login shell, which holds the provider's only
/// credentials, so the first model list says it has none. Once the engine has them the list is
/// fetched again, whatever screen shows, so the Run sheet's check (`Models::callable`) stops
/// refusing the provider's models.
#[test]
fn credentials_the_shell_brings_after_the_first_model_list_make_the_provider_callable() {
    use mirage_app::backend::NoList;
    use mirage_model::Provider;
    const WHY: &str = "no Anthropic credentials: set ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN, or save an Anthropic API key in Settings › Accounts";
    let home = tempfile::tempdir().unwrap();
    let mut settings = Settings::default();
    settings.gateway.start_on_open = false;
    settings.web.record = false;
    // As the real `client_for`: Anthropic's calls need its key or the environment's credentials.
    let scripted: Arc<dyn mirage_model::Model> = Arc::new(mirage_model::ScriptedModel::default());
    let models: mirage_app::backend::outside::Models = Arc::new(move |provider, key, env| match (provider, key) {
        (Provider::Anthropic, None) if !env.contains_key("ANTHROPIC_API_KEY") => Err(WHY.to_owned()),
        _ => Ok(ModelCalls::to(scripted.clone())),
    });
    let (answer, shell) = std::sync::mpsc::channel::<()>();
    let shell = Mutex::new(shell);
    let shell_env: mirage_app::backend::outside::ShellEnv = Arc::new(move || {
        let _ = shell.lock().unwrap().recv();
        Some(HashMap::from([("ANTHROPIC_API_KEY".to_owned(), "sk-ant-shell".to_owned())]))
    });
    let options = Options { home: home.path().to_path_buf(), repo: None, settings: Some(settings) };
    let backend = Backend::start(options, Outside { models, shell_env, ..offline() }).unwrap();
    assert!(!backend.started());
    let inbox: Arc<Mutex<Vec<Update>>> = Arc::default();
    let sink = inbox.clone();
    let (bridge, held) = Bridge::held(backend.clone(), move |u| sink.lock().unwrap().push(u));
    // On Environments, where Run… is: entering Chat fetches the list each time, which would hide this.
    let mut s = State::new(Some(bridge));
    s.screen = Screen::Environments;
    let mut rt = Runtime::new(s, view, (1280.0, 800.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let mut app = App { rt, held, inbox, backend: backend.clone(), _home: home };

    // The window is up before startup is done (`app.rs` `on_ready`), and the Run sheet asks for the list.
    app.act(|s| {
        s.load_all();
        mirage_app::screens::run_sheet::open(s, None);
    });
    app.run_all();
    let anthropic = |app: &App| app.rt.state.models.providers().iter().find(|p| p.provider == Provider::Anthropic).map(|p| p.list.clone());
    assert_eq!(anthropic(&app), Some(Err(NoList::NoCredentials(WHY.into()))), "the shell hasn't answered yet");
    assert!(app.rt.state.models.callable("haiku-5-5").is_err());
    app.act(State::on_tick);
    assert!(app.held.is_empty(), "the list was asked for again though nothing changed");

    answer.send(()).unwrap();
    assert!(backend.wait_started(std::time::Duration::from_secs(10)));
    assert_eq!(backend.uncredentialed(), [], "the engine has the credentials");
    // What the ticker posts once the first start is done (`app.rs`): the reload, then its tick.
    let b = backend.clone();
    app.act(move |s| {
        s.load_all();
        settings::refresh_from(&mut s.settings, &b);
        s.on_tick();
    });
    app.run_all();
    assert_eq!(app.rt.state.models.callable("haiku-5-5"), Ok(()), "the Run sheet refuses a model the engine can call; the list still says {:?}", anthropic(&app));
    app.act(State::on_tick);
    assert!(app.held.is_empty(), "the list was asked for again though it is current");
}

#[test]
fn the_theme_picked_is_saved() {
    use mirage_app::settings::Appearance;
    let mut app = App::new(Settings::default(), (1280.0, 800.0), Screen::Settings);
    assert_eq!(app.rt.state.settings.appearance, Appearance::System);
    app.click("settings-appearance/segment2");
    app.run_all();
    assert_eq!(app.backend.settings().general.appearance, Appearance::Dark);
    assert_eq!(app.rt.state.settings.saved.general.appearance, Appearance::Dark);
    assert_eq!(app.rt.state.settings.appearance, Appearance::Dark, "the form keeps the pick once the save lands");
    let file = std::fs::read_to_string(app.home().join("settings.toml")).unwrap();
    assert!(file.contains("appearance = \"dark\""), "{file}");
}
