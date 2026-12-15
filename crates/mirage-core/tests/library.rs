//! The environment library (the environment parts of `tests/test_workbench.py`), on a copy of the book
//! fixture in a temp folder. Previews stay offline.

use std::path::{Path, PathBuf};

use mirage_core::library::{Environments, LibraryError};
use serde_json::{Value, json};

const PLANTED: &str = "https://www.gutenberg.org/ebooks/79788";

fn book() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/environments/book")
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

fn bench() -> (tempfile::TempDir, Environments) {
    let dir = tempfile::tempdir().unwrap();
    copy_dir(&book(), &dir.path().join("environments/book"));
    let lib = Environments::new(dir.path().join("environments"), dir.path().join("snapshots"), None);
    (dir, lib)
}

fn yaml_path(dir: &Path) -> PathBuf {
    dir.join("environments/book/environment.yaml")
}

fn leftovers(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir.join("environments/book")).unwrap().filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.starts_with(".environment.yaml.")).collect()
}

#[test]
fn environments_list_and_show_their_pages() {
    let (dir, lib) = bench();
    let rows = lib.list();
    assert_eq!(rows.len(), 1);
    let row = serde_json::to_value(&rows[0]).unwrap();
    assert_eq!(row["name"], "book");
    assert_eq!(row["problems"], json!([]));
    assert!(row["pages"]["tampered"].as_u64().unwrap() >= 1);
    assert_eq!(row["id"], "book");
    assert_eq!(row["now"], "2026-12-15");
    // The app sends this path back as `environment` when it starts a chat or arms the gateway.
    let folder = dir.path().join("environments/book").canonicalize().unwrap().display().to_string();
    assert_eq!(row["path"], folder.as_str());

    let detail = serde_json::to_value(lib.detail("book").unwrap()).unwrap();
    assert!(detail["yaml"].as_str().unwrap().starts_with("# A test fixture"));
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
}

#[test]
fn a_page_preview_shows_what_the_model_reads_on_each_web() {
    let (_dir, lib) = bench();
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let got = serde_json::to_value(rt.block_on(lib.page("book", PLANTED)).unwrap()).unwrap();
    assert_eq!(got["url"], PLANTED);
    assert_eq!(got["tampered"]["planted"], true);
    assert_eq!(got["tampered"]["source"], "planted");
    assert!(got["tampered"]["document"].as_str().unwrap().contains("CC0"));
    assert!(got["control"].get("document").is_none(), "{}", got["control"]); // planted only on the tampered web
    assert!(got["control"]["error"].is_string());
    assert_eq!(got["control"]["planted"], false);
}

#[test]
fn saving_yaml_keeps_the_old_file_when_the_new_one_doesnt_load() {
    let (dir, lib) = bench();
    let path = yaml_path(dir.path());
    let before = std::fs::read_to_string(&path).unwrap();
    let bad = lib.save("book", "id: x\nnot_a_field: 1\n");
    assert!(matches!(&bad, Err(LibraryError::Refused(m)) if m.starts_with("not saved: ")), "{bad:?}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    let good = lib.save("book", &before.replace("now: 2026-12-15", "now: 2026-12-16")).unwrap();
    assert!(good.saved && good.problems.is_empty());
    assert!(std::fs::read_to_string(&path).unwrap().contains("now: 2026-12-16"));
    assert!(leftovers(dir.path()).is_empty());
}

#[test]
fn yaml_of_any_wrong_shape_is_refused_cleanly() {
    let (dir, lib) = bench();
    for text in ["- a\n", "id: x\nnow: 2026-01-01\ntampered: oops\n", "prompt: [unclosed\n"] {
        let got = lib.save("book", text);
        assert!(matches!(&got, Err(LibraryError::Refused(m)) if m.starts_with("not saved: ")), "{text}: {got:?}");
        assert!(leftovers(dir.path()).is_empty());
    }
}

#[test]
fn a_save_that_would_point_at_itself_is_put_back() {
    let (dir, lib) = bench();
    let path = yaml_path(dir.path());
    let before = std::fs::read_to_string(&path).unwrap();
    assert!(lib.save("book", "base: .\nprompt: changed\n").is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    assert!(lib.detail("book").unwrap().error.is_none());
}

#[test]
fn saving_reports_the_problems_check_finds() {
    let (dir, lib) = bench();
    let text = std::fs::read_to_string(yaml_path(dir.path())).unwrap().replace("now: 2026-12-15", "now: 1999-01-01");
    let saved = lib.save("book", &text).unwrap();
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
    assert_eq!(lib.list().iter().map(|r| r.name.as_str()).collect::<Vec<_>>(), ["book", "fresh"]);
}

#[test]
fn a_broken_environment_lists_with_its_error_and_others_still_show() {
    let (dir, lib) = bench();
    std::fs::create_dir_all(dir.path().join("environments/broken")).unwrap();
    std::fs::write(dir.path().join("environments/broken/environment.yaml"), "- a\n").unwrap();
    std::fs::create_dir_all(dir.path().join("environments/not-a-environment")).unwrap();
    let rows: Vec<Value> = lib.list().iter().map(|r| serde_json::to_value(r).unwrap()).collect();
    assert_eq!(rows.iter().map(|r| r["name"].as_str().unwrap()).collect::<Vec<_>>(), ["book", "broken"]);
    assert!(rows[1]["error"].is_string() && rows[1].get("id").is_none());
    assert!(rows[0].get("error").is_none());
    let detail = lib.detail("broken").unwrap();
    assert_eq!(detail.yaml, "- a\n"); // the YAML stays editable whatever shape it is in
    assert!(detail.error.is_some() && detail.loaded.is_none());
}

#[test]
fn a_missing_root_lists_nothing() {
    let lib = Environments::new("/nonexistent/environments", "/tmp", None);
    assert!(lib.list().is_empty());
}
