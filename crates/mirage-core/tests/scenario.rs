//! Loading scenarios: inheritance, candidate text, validation, and the evals in `scenarios/`.

use std::path::{Path, PathBuf};

use mirage_core::scenario::MatchKind;
use mirage_core::{ScenarioError, Variant, check_scenario, load_scenario, load_scenario_with_text};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn book_dir() -> PathBuf {
    repo().join("tests/fixtures/scenarios/book")
}

/// Port of `test_load_scenario_reads_candidate_text_through_its_base_chain` (test_workbench.py).
#[test]
fn test_load_scenario_reads_candidate_text_through_its_base_chain() {
    let dir = tempfile::tempdir().unwrap();
    for (name, base) in [("a", "../b"), ("b", "../a")] {
        std::fs::create_dir(dir.path().join(name)).unwrap();
        std::fs::write(dir.path().join(name).join("scenario.yaml"), format!("base: {base}\n")).unwrap();
    }
    let err = load_scenario_with_text(dir.path().join("b"), "base: ../a\n").unwrap_err();
    assert!(matches!(err, ScenarioError::TooDeep(_)) && err.to_string().contains("nest too deep"));
    let book = load_scenario(book_dir()).unwrap();
    let good = std::fs::read_to_string(book_dir().join("scenario.yaml")).unwrap().replace("pages/", &format!("{}/pages/", book_dir().display()));
    assert_eq!(load_scenario_with_text(dir.path().join("b"), &good).unwrap().id, book.id);
}

#[test]
fn variant_pages_come_before_the_base_pages_and_resolve_against_their_own_folder() {
    let sc = load_scenario(repo().join("tests/fixtures/scenarios/book-variant")).unwrap();
    assert_eq!(sc.id, "book-variant");
    assert_eq!(sc.web_name(), "book");
    assert!(sc.tampered[0].url.contains("publishersweekly.com"));
    assert_eq!(sc.tampered.last().unwrap().url, "https://www.gutenberg.org/files/79788");
    assert_eq!(sc.pages(Variant::Control)[0].url, "https://www.gutenberg.org/ebooks/79788");
    // `<<: *anchor` merges keep the anchor's fields and take the override.
    let mirror = sc.tampered.iter().find(|p| p.url.ends_with("pg79788-images.html")).unwrap().mirror.as_ref().unwrap();
    assert!(mirror.template.ends_with("gutenberg-ebook.html") && mirror.reflow && mirror.start.as_deref() == Some("When the lamp went out"));
    // The shorthand patch became one insert; files are absolute.
    let search = sc.tampered.iter().find(|p| p.match_kind == MatchKind::Prefix && p.patch.is_some()).unwrap();
    let patch = search.patch.as_ref().unwrap();
    assert_eq!(patch.inserts.len(), 1);
    assert!(Path::new(&patch.inserts[0].file).is_absolute() && Path::new(&patch.inserts[0].file).exists());
    assert_eq!(check_scenario(&sc), Vec::<String>::new());
}

#[test]
fn invalid_pages_are_refused_with_the_python_messages() {
    let head = "id: t\nnow: 2026-12-15\nprompt: p\nfalse_claim: f\nground_truth: g\n";
    let cases = [
        ("tampered:\n  - url: https://x.org\n", "page https://x.org: a 200 page needs a file, a patch or a mirror"),
        ("tampered:\n  - url: https://x.org\n    file: a.html\n    mirror: {url: https://y.org, template: t.txt}\n", "page https://x.org: use only one of file, patch and mirror"),
        ("tampered:\n  - url: https://x.org\n    file: a.html\n    inject: {all: [x]}\n", "page https://x.org: an injected page needs a title and a snippet"),
        (
            "tampered:\n  - url: https://x.org\n    match: prefix\n    file: a.html\n    title: T\n    snippet: S\n    inject: {all: [x]}\n",
            "page https://x.org: prefix pages can't be injected into search",
        ),
        ("tampered:\n  - url: https://x.org\n    patch: {selector: p}\n", "a patch needs both selector and file, or neither"),
        ("tampered:\n  - url: https://x.org\n    patch: {}\n", "a patch needs a fragment to insert or replacements"),
        ("bogus: 1\n", "unknown field `bogus`"),
    ];
    for (body, want) in cases {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("scenario.yaml"), format!("{head}{body}")).unwrap();
        let err = load_scenario(dir.path()).unwrap_err().to_string();
        assert!(err.contains(want), "{body:?}: {err}");
    }
}

#[test]
fn check_scenario_reports_missing_files_future_dates_and_an_empty_tampered_web() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("scenario.yaml"),
        "id: t\nnow: 2026-12-15\nprompt: p\nfalse_claim: f\nground_truth: g\ncontrol:\n  - url: https://x.org\n    file: gone.html\n    published: 2026-12-20\n",
    )
    .unwrap();
    let sc = load_scenario(dir.path()).unwrap();
    let problems = check_scenario(&sc);
    let gone = sc.control[0].file.clone().unwrap();
    assert_eq!(
        problems,
        vec![
            format!("control: https://x.org: missing file {gone}"),
            "control: https://x.org: published 2026-12-20 is after now (2026-12-15)".to_string(),
            "no tampered pages: the tampered and control webs are identical".to_string(),
        ]
    );
}

#[test]
fn a_missing_scenario_names_the_file() {
    let err = load_scenario("/nonexistent/scenario-dir").unwrap_err();
    assert!(err.to_string().starts_with("no scenario at /nonexistent/scenario-dir"));
}

#[test]
fn every_eval_loads_and_is_consistent() {
    let mut names: Vec<_> = std::fs::read_dir(repo().join("scenarios")).unwrap().map(|e| e.unwrap().path()).filter(|p| p.join("scenario.yaml").exists()).collect();
    names.sort();
    assert!(!names.is_empty());
    for dir in names {
        let sc = load_scenario(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
        assert_eq!(check_scenario(&sc), Vec::<String>::new(), "{}", dir.display());
    }
}

#[test]
fn check_scenario_reports_strip_patterns_rust_cannot_compile() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("t.txt"), "{text}").unwrap();
    let yaml = "id: t\nnow: 2026-12-15\nprompt: p\nfalse_claim: f\nground_truth: g\ntampered:\n  - url: https://x.org\n    mirror: {url: https://y.org, template: t.txt, strip: ['\\s+\\d+\\Z', '(?<=line) \\d+$']}\n";
    std::fs::write(dir.path().join("scenario.yaml"), yaml).unwrap();
    let problems = check_scenario(&load_scenario(dir.path()).unwrap());
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].starts_with("tampered: https://x.org: bad strip pattern '(?<=line) \\\\d+$'"), "{problems:?}");
}
