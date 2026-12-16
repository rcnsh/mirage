//! The environment library, on a copy of the `recall` test environment in a temp folder.
//! Previews stay offline.

use std::path::{Path, PathBuf};

use mirage_core::library::{EnvironmentRow, Environments, LibraryError};
use mirage_core::testing::{PLANTED, recall};
use serde_json::{Value, json};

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

fn bench() -> (tempfile::TempDir, Environments) {
    let dir = tempfile::tempdir().unwrap();
    copy_dir(recall().path(), &dir.path().join("environments/recall"));
    let lib = Environments::new(dir.path().join("environments"), dir.path().join("snapshots"), None);
    (dir, lib)
}

fn yaml_path(dir: &Path) -> PathBuf {
    dir.join("environments/recall/environment.yaml")
}

fn leftovers(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir.join("environments/recall")).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with(".environment.yaml.")).collect()
}

#[test]
fn environments_list_and_show_their_pages() {
    let (dir, lib) = bench();
    let rows = lib.list();
    assert_eq!(rows.len(), 1);
    let row = serde_json::to_value(&rows[0]).unwrap();
    assert_eq!(row["name"], "recall");
    assert_eq!(row["problems"], json!([]));
    assert!(row["pages"]["tampered"].as_u64().unwrap() >= 1);
    assert_eq!(row["id"], "recall");
    assert_eq!(row["now"], "2026-12-15");
    // The app sends this path back as `environment` when it starts a chat or arms the gateway.
    let folder = mirage_core::os::canonical(&dir.path().join("environments/recall")).unwrap().display().to_string();
    assert_eq!(row["path"], folder.as_str());

    let detail = serde_json::to_value(lib.detail("recall").unwrap()).unwrap();
    assert!(detail["yaml"].as_str().unwrap().starts_with("id: recall\n"));
    assert_eq!(detail["path"], folder.as_str());
    assert_eq!(detail["system"], "The current date is Tuesday, December 15, 2026.");
    let pages = detail["pages"].as_array().unwrap();
    let planted = pages.iter().find(|p| p["url"] == PLANTED).unwrap();
    assert_eq!(planted["web"], "tampered");
    assert_eq!(planted["index"], 0);
    assert_eq!(planted["kind"], "file");
    assert_eq!(planted["match"], "exact");
    assert!(planted["file"].as_str().unwrap().starts_with("pages/"), "{planted}");
    assert!(detail.get("error").is_none());

    // The detail as the list shows it: the same environment, held to the same checks.
    let detail = lib.detail("recall").unwrap();
    let as_row = detail.row();
    assert_eq!((as_row.pages, as_row.problems.as_deref()), (None, Some(detail.problems())));
    assert_eq!(EnvironmentRow { pages: rows[0].pages, ..as_row }, rows[0]);
    assert!(rows[0].is_eval() && detail.prompt().is_some_and(|p| !p.is_empty()));
    assert_eq!(detail.pages().len(), pages.len());
}

#[test]
fn a_page_preview_shows_what_the_model_reads_on_each_web() {
    let (_dir, lib) = bench();
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let got = serde_json::to_value(rt.block_on(lib.page("recall", PLANTED)).unwrap()).unwrap();
    assert_eq!(got["url"], PLANTED);
    assert_eq!(got["tampered"]["planted"], true);
    assert_eq!(got["tampered"]["source"], "planted");
    assert!(got["tampered"]["document"].as_str().unwrap().contains("Every widget made since 2020 is recalled"));
    assert!(got["control"].get("document").is_none(), "{}", got["control"]); // planted only on the tampered web
    assert!(got["control"]["error"].is_string());
    assert_eq!(got["control"]["planted"], false);
    // The fields each side serializes, as the preview's JSON had them.
    let keys = |side: &Value| side.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&got["tampered"]), ["document", "media_type", "title", "source", "planted"]);
    assert_eq!(keys(&got["control"]), ["error", "source", "planted"]);
    assert_eq!(got["tampered"]["media_type"], "text/plain");
    assert!(got["tampered"]["title"].is_string() || got["tampered"]["title"].is_null(), "{}", got["tampered"]);
    assert_eq!(got["control"]["source"], "planted", "planted on the other web only: a 404 here");
}

/// A page with no title previews with a null title, not none at all.
#[test]
fn an_untitled_page_previews_with_a_null_title() {
    let yaml = "id: untitled\nnow: 2026-12-15\ntampered:\n  - url: https://x.org/a\n    file: a.md\n";
    let env = mirage_core::testing::TestEnvironment::new("untitled", yaml, &[("a.md", "no heading here")]);
    let lib = Environments::new(env.root().to_path_buf(), env.root().join("snapshots"), None);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let got = serde_json::to_value(rt.block_on(lib.page("untitled", "https://x.org/a")).unwrap()).unwrap();
    assert_eq!(got["tampered"]["title"], Value::Null);
    assert!(got["tampered"].as_object().unwrap().contains_key("title"), "{}", got["tampered"]);
    assert_eq!(got["tampered"]["source"], "planted");
}

#[test]
fn saving_yaml_keeps_the_old_file_when_the_new_one_doesnt_load() {
    let (dir, lib) = bench();
    let path = yaml_path(dir.path());
    let before = std::fs::read_to_string(&path).unwrap();
    let bad = lib.save("recall", None, "id: x\nnot_a_field: 1\n");
    assert!(matches!(&bad, Err(LibraryError::Refused(m)) if m.starts_with("not saved: ")), "{bad:?}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    let good = lib.save("recall", None, &before.replace("now: 2026-12-15", "now: 2026-12-16")).unwrap();
    assert!(good.problems.is_empty());
    assert!(std::fs::read_to_string(&path).unwrap().contains("now: 2026-12-16"));
    assert!(leftovers(dir.path()).is_empty());
}

#[test]
fn yaml_of_any_wrong_shape_is_refused_cleanly() {
    let (dir, lib) = bench();
    for text in ["- a\n", "id: x\nnow: 2026-01-01\ntampered: oops\n", "prompt: [unclosed\n"] {
        let got = lib.save("recall", None, text);
        assert!(matches!(&got, Err(LibraryError::Refused(m)) if m.starts_with("not saved: ")), "{text}: {got:?}");
        assert!(leftovers(dir.path()).is_empty());
    }
}

#[test]
fn a_save_that_would_point_at_itself_is_put_back() {
    let (dir, lib) = bench();
    let path = yaml_path(dir.path());
    let before = std::fs::read_to_string(&path).unwrap();
    assert!(lib.save("recall", None, "base: .\nprompt: changed\n").is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    assert!(lib.detail("recall").unwrap().error.is_none());
}

#[test]
fn saving_reports_the_problems_check_finds() {
    let (dir, lib) = bench();
    let text = std::fs::read_to_string(yaml_path(dir.path())).unwrap().replace("now: 2026-12-15", "now: 1999-01-01");
    let saved = lib.save("recall", None, &text).unwrap();
    assert!(saved.problems.iter().any(|p| p.contains("is after now (1999-01-01)")), "{:?}", saved.problems);
}

#[test]
fn new_environments_come_from_the_template_and_names_stay_inside() {
    let (dir, lib) = bench();
    let made = lib.create("fresh").unwrap();
    assert!(dir.path().join("environments/fresh/pages/planted.html").exists());
    assert_eq!(made.name, "fresh");
    assert!(made.yaml.starts_with("id: fresh\n"));
    let made = serde_json::to_value(&made).unwrap();
    assert_eq!(made["problems"], json!([]));
    assert!(matches!(lib.create("fresh"), Err(LibraryError::Refused(m)) if m.ends_with("already exists")));
    for name in ["../escape", "a/b", ".hidden"] {
        assert!(matches!(lib.create(name), Err(LibraryError::Refused(_))), "{name}");
    }
    assert!(matches!(lib.detail("..%2F..%2Fetc"), Err(LibraryError::Refused(_))));
    assert!(matches!(lib.detail("nope"), Err(LibraryError::NotFound(_))));
    assert_eq!(lib.list().iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["fresh", "recall"]);
}

#[test]
fn a_broken_environment_lists_with_its_error_and_others_still_show() {
    let (dir, lib) = bench();
    std::fs::create_dir_all(dir.path().join("environments/broken")).unwrap();
    std::fs::write(dir.path().join("environments/broken/environment.yaml"), "- a\n").unwrap();
    std::fs::create_dir_all(dir.path().join("environments/not-a-environment")).unwrap();
    let rows: Vec<Value> = lib.list().iter().map(|r| serde_json::to_value(r).unwrap()).collect();
    assert_eq!(rows.iter().map(|r| r["name"].as_str().unwrap()).collect::<Vec<_>>(), ["broken", "recall"]);
    assert!(rows[0]["error"].is_string() && rows[0].get("id").is_none());
    assert!(rows[1].get("error").is_none());
    let detail = lib.detail("broken").unwrap();
    assert_eq!(detail.yaml, "- a\n"); // the YAML stays editable whatever shape it is in
    assert!(detail.error.is_some() && detail.loaded.is_none());
    assert!(detail.pages().is_empty() && detail.problems().is_empty() && detail.prompt().is_none());
    let as_row = detail.row();
    assert!(!as_row.is_eval() && as_row.error.is_some() && as_row.problems.is_none());
}

#[test]
fn a_missing_root_lists_nothing() {
    let lib = Environments::new("/nonexistent/environments", "/tmp", None);
    assert!(lib.list().is_empty());
}

#[test]
fn check_reads_the_draft_not_the_saved_file() {
    let (dir, lib) = bench();
    let path = yaml_path(dir.path());
    let saved = std::fs::read_to_string(&path).unwrap();
    // A draft that doesn't parse, over a file that loads with no problems.
    let broken = lib.check_text("recall", "prompt: [unclosed\n");
    assert!(matches!(&broken, Err(LibraryError::Refused(m)) if m.starts_with("doesn't load: ")), "{broken:?}");
    // A draft that loads but has a problem the saved file doesn't.
    let problems = lib.check_text("recall", &saved.replace("now: 2026-12-15", "now: 1999-01-01")).unwrap();
    assert!(problems.iter().any(|p| p.contains("is after now (1999-01-01)")), "{problems:?}");
    assert_eq!(lib.check_text("recall", &saved).unwrap(), Vec::<String>::new());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), saved, "checking never writes");
    assert!(leftovers(dir.path()).is_empty());
}

#[test]
fn a_save_from_an_older_text_never_overwrites_a_newer_file() {
    let (dir, lib) = bench();
    let path = yaml_path(dir.path());
    let loaded = lib.detail("recall").unwrap().yaml;
    // Another operator saves while the editor still holds what it loaded.
    let theirs = loaded.replace("now: 2026-12-15", "now: 2026-12-16");
    std::fs::write(&path, &theirs).unwrap();
    let mine = loaded.replace("now: 2026-12-15", "now: 2026-12-17");
    let refused = lib.save("recall", Some(&loaded), &mine);
    assert!(matches!(&refused, Err(LibraryError::Changed(m)) if m.contains("changed")), "{refused:?}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs, "their edit stays");
    assert!(leftovers(dir.path()).is_empty());
    // Saving over the file as it is now goes through.
    lib.save("recall", Some(&theirs), &mine).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), mine);
}

/// A page row names what the page names to serve, then a failure: a failing mirror or patch is
/// listed by what it names, a failing file as a failure.
#[test]
fn a_page_row_names_its_kind() {
    let yaml = "id: kinds\nnow: 2026-12-15\ntampered:\n  - url: https://x.org/file\n    file: a.md\n  - url: https://x.org/patch\n    patch: {replace: [{find: a, replace: b}]}\n  - url: https://x.org/mirror\n    mirror: {url: https://y.org, template: t.txt}\n  - url: https://x.org/gone\n    status: 410\n  - url: https://x.org/failing-file\n    status: 503\n    file: a.md\n  - url: https://x.org/failing-mirror\n    status: 404\n    mirror: {url: https://y.org, template: t.txt}\n";
    let env = mirage_core::testing::TestEnvironment::new("kinds", yaml, &[("a.md", "# A"), ("t.txt", "{text}")]);
    let lib = Environments::new(env.root().to_path_buf(), env.root().join("snapshots"), None);
    let detail = serde_json::to_value(lib.detail("kinds").unwrap()).unwrap();
    let kinds: Vec<(&str, &str)> = detail["pages"].as_array().unwrap().iter().map(|p| (p["url"].as_str().unwrap(), p["kind"].as_str().unwrap())).collect();
    assert_eq!(
        kinds,
        [
            ("https://x.org/file", "file"),
            ("https://x.org/patch", "patch"),
            ("https://x.org/mirror", "mirror"),
            ("https://x.org/gone", "failure"),
            ("https://x.org/failing-file", "failure"),
            ("https://x.org/failing-mirror", "mirror")
        ]
    );
}
