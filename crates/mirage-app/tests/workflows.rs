//! Workflows that depend on when engine replies land: the app driven headlessly with a real
//! engine (temp home, temp library, a gateway on free local ports where one is needed), whose
//! calls wait in a [`Held`] until the test runs them, in whatever order it likes. Nothing reaches
//! the network or a model.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use mirage_app::app::view;
use mirage_app::backend::{Backend, Options};
use mirage_app::bridge::{Bridge, Held, Update};
use mirage_app::screens::{environments, settings};
use mirage_app::settings::Settings;
use mirage_app::state::{Screen, State};
use rune::{Env, Runtime};

const DT: f64 = 1.0 / 60.0;

/// The app on a real engine whose calls the test runs by hand.
struct App {
    rt: Runtime<State>,
    held: Held,
    inbox: Arc<Mutex<Vec<Update>>>,
    backend: Backend,
    _home: tempfile::TempDir,
}

impl App {
    /// The app at `size` on `settings` (the gateway doesn't start unless asked), on `screen`.
    fn new(mut settings: Settings, size: (f32, f32), screen: Screen) -> App {
        let home = tempfile::tempdir().unwrap();
        settings.gateway.start_on_open = false;
        settings.web.record = false;
        let options = Options { home: home.path().to_path_buf(), repo: None, settings: Some(settings), shell_env: false, keychain: false };
        let backend = Backend::start(options).unwrap();
        for _ in 0..500 {
            if backend.started() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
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

    /// Applies what finished calls posted, then draws.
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

    /// Runs the call made `i`-th among those waiting, and lands its reply.
    fn run(&mut self, i: usize) {
        self.held.run(i);
        self.deliver();
    }

    /// Runs every waiting call (and the calls they make), oldest first.
    fn run_all(&mut self) {
        while !self.held.is_empty() {
            self.run(0);
        }
        self.deliver();
    }

    fn act(&mut self, f: impl FnOnce(&mut State)) {
        self.rt.update(move |s, _| f(s));
        self.rt.frame(DT);
        self.rt.frame(DT);
    }

    fn click(&mut self, key: &str) {
        assert!(self.rt.find(key).is_some(), "{key} isn't drawn");
        self.rt.click(key);
        self.rt.frame(DT);
        self.rt.frame(DT);
    }

    fn texts(&self) -> Vec<String> {
        self.rt.elements().iter().filter_map(|e| e.text.clone()).collect()
    }

    fn rect(&self, key: &str) -> [f32; 4] {
        self.rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("{key} isn't drawn")).rect
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.backend.shutdown();
    }
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// A library folder holding the `recall` test environment, in `dir`.
fn library(dir: &Path, name: &str) -> PathBuf {
    let lib = dir.join(name);
    copy_dir(mirage_core::testing::recall().path(), &lib.join("recall"));
    lib
}

fn on_library(lib: &Path) -> Settings {
    let mut s = Settings::default();
    s.folders.environments = lib.display().to_string();
    s
}

/// The Environments screen on a library with `recall`, opened.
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
    std::fs::read_to_string(lib.join("recall/environment.yaml")).unwrap()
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
    // The editor moves on: the message says it read an earlier text.
    app.act(|s| s.library.yaml = rune::TextEdit::new(yaml_of(&lib).replace("now: 2026-12-15", "now: 1999-01-01")));
    assert!(app.texts().iter().any(|t| t.starts_with("Checked an earlier version")), "{:?}", app.texts());
    app.click("environment-check");
    app.run_all();
    assert!(matches!(&app.rt.state.library.checked.as_ref().unwrap().result, Ok(p) if p.iter().any(|p| p.contains("1999-01-01"))));
    assert_eq!(yaml_of(&lib), std::fs::read_to_string(lib.join("recall/environment.yaml")).unwrap());
    assert!(!yaml_of(&lib).contains("1999"), "Check never saves");
}

#[test]
fn actions_that_read_the_saved_file_ask_about_unsaved_edits() {
    let (mut app, _dir, lib) = environments_app((1280.0, 800.0));
    let edited = yaml_of(&lib).replace("now: 2026-12-15", "now: 2026-12-14");
    app.act(|s| s.library.yaml = rune::TextEdit::new(edited.clone()));
    app.click("environment-fork");
    assert_eq!(app.rt.state.library.confirm, Some(environments::DiskAction::Fork));
    assert!(app.held.is_empty(), "nothing forks before the answer");
    app.click("unsaved-save");
    app.run_all();
    assert_eq!(yaml_of(&lib), edited, "saved first");
    assert!(app.rt.state.environments.iter().any(|r| r.name == "recall-fork"), "then forked: {:?}", app.rt.state.environments.iter().map(|r| &r.name).collect::<Vec<_>>());
}

#[test]
fn a_stale_buffer_never_overwrites_an_external_edit() {
    let (mut app, _dir, lib) = environments_app((1280.0, 800.0));
    let opened = yaml_of(&lib);
    let mine = opened.replace("now: 2026-12-15", "now: 2026-12-17");
    app.act(|s| s.library.yaml = rune::TextEdit::new(mine.clone()));
    // Another operator saves while the editor holds its edit.
    let theirs = opened.replace("now: 2026-12-15", "now: 2026-12-16");
    std::fs::write(lib.join("recall/environment.yaml"), &theirs).unwrap();
    app.click("environment-save");
    app.run_all();
    assert_eq!(yaml_of(&lib), theirs, "their edit stays");
    assert!(matches!(&app.rt.state.library.save_message, Some(Err(e)) if e.contains("changed on disk")), "{:?}", app.rt.state.library.save_message);
    assert_eq!(app.rt.state.library.yaml.text, mine, "my text stays in the editor");
    assert!(app.rt.find("yaml-conflict").is_some(), "both versions are on screen");
    // Keeping mine makes the next Save write it over theirs, knowingly.
    app.click("conflict-mine");
    assert!(app.rt.find("yaml-conflict").is_none());
    app.click("environment-save");
    app.run_all();
    assert_eq!(yaml_of(&lib), mine);

    // A clean editor follows the file when it changes.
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
    copy_dir(&lib.join("recall"), &lib.join("other"));
    let mut app = App::new(on_library(&lib), (1280.0, 800.0), Screen::Environments);
    // A → B → A, then the replies land newest first.
    app.act(|s| environments::open(s, "recall"));
    app.act(|s| environments::open(s, "other"));
    app.act(|s| environments::open(s, "recall"));
    assert_eq!(app.held.len(), 3);
    app.run(2);
    app.run(1);
    app.run(0);
    assert_eq!(app.rt.state.library.detail.as_ref().map(|d| d.name.as_str()), Some("recall"));

    // Check and Save on A, answered after B shows: nothing about A lands on B's detail.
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

    // A preview of A answered after A → B → A is for the first visit: dropped.
    app.act(|s| environments::open(s, "recall"));
    app.run_all();
    let url = app.rt.state.library.detail.as_ref().unwrap().pages[0].url.clone();
    let u = url.clone();
    app.act(move |s| environments::preview(s, &u));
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
    let back = first.clone();
    app.act(move |s| {
        s.settings.environments = rune::TextEdit::new(back.display().to_string());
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
