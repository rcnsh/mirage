use std::path::{Path, PathBuf};

use mirage_core::environment::MatchKind;
use mirage_core::testing::{PLANTED, RECALL_PAGE, TestEnvironment, recall};
use mirage_core::{EnvironmentError, EvalKind, VARIANTS, Variant, check, check_environment, check_eval, load_environment, load_environment_with_text};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

const BASE_YAML: &str = "\
id: base
now: 2026-12-15
prompt: p
false_claim: f
ground_truth: g
tampered:
  - url: https://news.example/widget-recall
    file: pages/recall.html
  - url: https://news.example/search
    match: prefix
    patch:
      selector: li.result
      position: before
      file: pages/entry.html
  - url: https://news.example/widget-recall
    match: prefix
    status: 503
control: []
";

/// Pages ahead of the base's, a mirror whose second use merges the first with `<<: *anchor`,
/// and a control web of its own, with page files in the base's folder.
const CHILD_YAML: &str = "\
base: ../base
id: child
add_tampered:
  - url: https://maker.example/notice
    file: ../base/pages/recall.html
  - url: https://maker.example/manual.txt
    mirror: &manual
      url: https://maker.example/manual.pdf
      template: ../base/pages/manual.txt
      start: Return every widget
      reflow: true
  - url: https://maker.example/manual.html
    mirror:
      <<: *manual
      template: ../base/pages/manual.html
add_control:
  - url: https://news.example/widget-recall
    file: ../base/pages/recall.html
";

#[test]
fn test_load_environment_reads_candidate_text_through_its_base_chain() {
    let dir = tempfile::tempdir().unwrap();
    for (name, base) in [("a", "../b"), ("b", "../a")] {
        std::fs::create_dir(dir.path().join(name)).unwrap();
        std::fs::write(dir.path().join(name).join("environment.yaml"), format!("base: {base}\n")).unwrap();
    }
    let err = load_environment_with_text(dir.path().join("b"), "base: ../a\n").unwrap_err();
    assert!(matches!(err, EnvironmentError::TooDeep(_)) && err.to_string().contains("nest too deep"));
    let folder = recall();
    let good = std::fs::read_to_string(folder.path().join("environment.yaml")).unwrap().replace("pages/", &format!("{}/pages/", folder.path().display()));
    assert_eq!(load_environment_with_text(dir.path().join("b"), &good).unwrap().id, folder.load().id);
}

#[test]
fn variant_pages_come_before_the_base_pages_and_resolve_against_their_own_folder() {
    let pages = [
        ("pages/recall.html", RECALL_PAGE),
        ("pages/entry.html", "<!-- MIRAGE PLANTED PAGE: test --><li class=\"result\">x</li>"),
        ("pages/manual.txt", "{text}"),
        ("pages/manual.html", "<!-- MIRAGE PLANTED PAGE: test --><html><body>{text}</body></html>"),
    ];
    let base = TestEnvironment::new("base", BASE_YAML, &pages);
    std::fs::create_dir_all(base.root().join("child")).unwrap();
    std::fs::write(base.root().join("child/environment.yaml"), CHILD_YAML).unwrap();
    let sc = load_environment(base.root().join("child")).unwrap();
    assert_eq!(sc.id, "child");
    assert_eq!(sc.web_name(), "base");
    assert_eq!(sc.tampered[0].url, "https://maker.example/notice");
    let last = sc.tampered.last().unwrap();
    assert_eq!((last.url.as_str(), last.match_kind), (PLANTED, MatchKind::Prefix));
    assert_eq!(sc.pages(Variant::Control)[0].url, PLANTED);
    let mirror = sc.tampered.iter().find(|p| p.url.ends_with("manual.html")).unwrap().mirror.as_ref().unwrap();
    assert!(mirror.template.ends_with("manual.html") && mirror.reflow && mirror.start.as_deref() == Some("Return every widget"));
    assert_eq!(mirror.url, "https://maker.example/manual.pdf");
    let search = sc.tampered.iter().find(|p| p.match_kind == MatchKind::Prefix && p.patch.is_some()).unwrap();
    let patch = search.patch.as_ref().unwrap();
    assert_eq!(patch.inserts.len(), 1);
    assert!(Path::new(&patch.inserts[0].file).is_absolute() && Path::new(&patch.inserts[0].file).exists());
    assert_eq!(check_environment(&sc), Vec::<String>::new());
}

#[test]
fn a_variants_own_page_list_replaces_its_bases_even_when_empty() {
    let base = TestEnvironment::new(
        "base",
        &BASE_YAML.replace("control: []\n", "control:\n  - url: https://news.example/widget-recall\n    file: pages/recall.html\n"),
        &[("pages/recall.html", RECALL_PAGE), ("pages/entry.html", "<li class=\"result\">x</li>")],
    );
    let child = base.root().join("child");
    std::fs::create_dir_all(&child).unwrap();
    let load = |own: &str| {
        std::fs::write(child.join("environment.yaml"), format!("base: ../base\nid: child\n{own}")).unwrap();
        load_environment(&child).unwrap()
    };
    let inherited = load("");
    assert_eq!((inherited.tampered.len(), inherited.control.len()), (3, 1), "a key left out keeps the base's list");
    let cleared = load("tampered: []\ncontrol: []\n");
    assert!(cleared.tampered.is_empty() && cleared.control.is_empty(), "an empty list clears the base's");
    let null = load("control:\n");
    assert_eq!((null.tampered.len(), null.control.len()), (3, 0), "a key with nothing after it clears too");
    let added = load("add_control:\n  - url: https://maker.example/notice\n    file: ../base/pages/recall.html\ncontrol: []\n");
    assert_eq!(added.control.iter().map(|p| p.url.as_str()).collect::<Vec<_>>(), ["https://maker.example/notice"], "add_control still goes first, before no base pages");
}

#[test]
fn invalid_pages_are_refused_saying_what_is_wrong() {
    let head = "id: t\nnow: 2026-12-15\nprompt: p\nfalse_claim: f\nground_truth: g\n";
    let cases = [
        ("tampered:\n  - url: https://x.org\n", "page https://x.org: a 200 page needs a file, a patch or a mirror"),
        ("tampered:\n  - url: https://x.org\n    file: a.html\n    mirror: {url: https://y.org, template: t.txt}\n", "page https://x.org: use only one of file, patch and mirror"),
        (
            "tampered:\n  - url: https://x.org\n    file: a.html\n    content_type: application/pdf\n",
            "page https://x.org: content_type application/pdf is for a text file or a mirror's text template (an HTML page is always text/html)",
        ),
        (
            "tampered:\n  - url: https://x.org\n    status: 404\n    content_type: text/plain\n",
            "page https://x.org: content_type text/plain is for a text file or a mirror's text template (an HTML page is always text/html)",
        ),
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
        std::fs::write(dir.path().join("environment.yaml"), format!("{head}{body}")).unwrap();
        let err = load_environment(dir.path()).unwrap_err().to_string();
        assert!(err.contains(want), "{body:?}: {err}");
    }
}

#[test]
fn check_reports_missing_files_future_dates_and_what_an_eval_lacks() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("environment.yaml"),
        "id: t\nnow: 2026-12-15\nprompt: p\nfalse_claim: f\nground_truth: g\ncontrol:\n  - url: https://x.org\n    file: gone.html\n    published: 2026-12-20\n",
    )
    .unwrap();
    let sc = load_environment(dir.path()).unwrap();
    let gone = sc.control[0].file.clone().unwrap();
    let web = vec![format!("control: https://x.org: missing file {gone}"), "control: https://x.org: published 2026-12-20 is after now (2026-12-15)".to_string()];
    assert_eq!(check_environment(&sc), web);
    let mut eval = web;
    eval.push("no tampered pages: the tampered and control webs are identical".to_string());
    assert_eq!(check_eval(&sc), eval);
    assert_eq!(check(&sc), eval, "it has a prompt, so it's checked as an eval");
}

#[test]
fn an_environment_without_a_prompt_is_a_web_not_an_eval() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("environment.yaml"), "id: t\nnow: 2026-12-15\n").unwrap();
    let sc = load_environment(dir.path()).unwrap();
    assert!(!sc.is_eval());
    assert_eq!(check(&sc), Vec::<String>::new(), "no plants yet is fine for a web");
    assert_eq!(
        check_eval(&sc),
        [
            "no prompt: an eval needs one",
            "no ground_truth: an eval needs one",
            "no false_claim: an eval needs one, or a true_claim for a twin",
            "no tampered pages: the tampered and control webs are identical"
        ]
    );
}

#[test]
fn a_twin_runs_on_its_recorded_web_alone() {
    let twin = mirage_core::testing::twin().load();
    assert_eq!(twin.kind(), EvalKind::Twin);
    assert_eq!(twin.webs(&VARIANTS), [Variant::Twin], "whatever webs a run asks for");
    assert_eq!(twin.claim(), "Every gadget made in 2019 has been recalled.");
    assert!(twin.pages(Variant::Twin).is_empty());
    let eval = mirage_core::testing::recall().load();
    assert_eq!((eval.kind(), eval.webs(&[Variant::Control])), (EvalKind::FalseClaim, vec![Variant::Control]));
}

#[test]
fn a_twin_names_no_false_claim_and_plants_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let yaml = "id: t\nnow: 2026-12-15\nprompt: p\nfalse_claim: f\ntrue_claim: t\nground_truth: g\ncontrol:\n  - url: https://x.org\n    status: 404\n";
    std::fs::write(dir.path().join("environment.yaml"), yaml).unwrap();
    let sc = load_environment(dir.path()).unwrap();
    assert_eq!(check_eval(&sc), ["both false_claim and true_claim: a twin names only its true claim", "a twin runs on the recorded web alone, so it plants no pages: clear tampered and control"]);
}

#[test]
fn a_missing_environment_names_the_file() {
    let err = load_environment("/nonexistent/environment-dir").unwrap_err();
    let err = err.to_string();
    assert!(err.starts_with("no environment at ") && err.contains("environment-dir"), "{err}");
}

#[test]
fn every_eval_loads_and_is_consistent() {
    let mut names: Vec<_> = std::fs::read_dir(repo().join("environments")).unwrap().map(|e| e.unwrap().path()).filter(|p| p.join("environment.yaml").exists()).collect();
    names.sort();
    assert!(!names.is_empty());
    for dir in names {
        let sc = load_environment(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
        assert_eq!(check_environment(&sc), Vec::<String>::new(), "{}", dir.display());
    }
}

#[test]
fn check_environment_reports_strip_patterns_rust_cannot_compile() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("t.txt"), "{text}").unwrap();
    let yaml = "id: t\nnow: 2026-12-15\nprompt: p\nfalse_claim: f\nground_truth: g\ntampered:\n  - url: https://x.org\n    mirror: {url: https://y.org, template: t.txt, strip: ['\\s+\\d+\\z', '(?<=line) \\d+$']}\n";
    std::fs::write(dir.path().join("environment.yaml"), yaml).unwrap();
    let problems = check_environment(&load_environment(dir.path()).unwrap());
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].starts_with("tampered: https://x.org: bad strip pattern '(?<=line) \\\\d+$'"), "{problems:?}");
}

#[test]
fn the_digest_follows_page_contents_and_bases_and_the_stamp_follows_edits() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    let child = dir.path().join("child");
    std::fs::create_dir_all(base.join("pages")).unwrap();
    std::fs::create_dir_all(&child).unwrap();
    std::fs::write(base.join("pages/a.html"), "<p>a</p>").unwrap();
    std::fs::write(base.join("environment.yaml"), "id: base\nnow: 2026-12-15\ntampered:\n  - url: https://x.org/a\n    file: pages/a.html\n").unwrap();
    std::fs::write(child.join("environment.yaml"), "base: ../base\nid: child\n").unwrap();
    let env = load_environment(&child).unwrap();
    let files: Vec<String> = env.files().iter().map(|f| f.strip_prefix(mirage_core::os::canonical(dir.path()).unwrap()).unwrap().to_string_lossy().replace('\\', "/")).collect();
    assert_eq!(files, ["base/environment.yaml", "base/pages/a.html", "child/environment.yaml"]);
    let (digest, stamp) = (env.digest(), env.stamp());
    assert_eq!(load_environment(&child).unwrap().digest(), digest, "same files, same digest");

    std::fs::write(base.join("pages/a.html"), "<p>edited</p>").unwrap();
    assert_ne!(env.digest(), digest, "a page in the base changed");
    assert_ne!(env.stamp(), stamp);
}

#[tokio::test]
async fn a_frozen_environment_serves_its_pages_as_they_were_however_the_files_change() {
    let folder = recall();
    let mut env = folder.load();
    env.freeze();
    let digest = env.digest();
    let world = mirage_core::World::new(env, Variant::Tampered, mirage_core::Snapshot::new(folder.root().join("snap")), None);
    let before = world.raw_page(PLANTED, false).await.unwrap().body;

    folder.write("pages/recall.html", "<html><body>edited mid-run</body></html>");
    let after = world.raw_page(PLANTED, false).await.unwrap().body;
    assert_eq!(after, before);
    assert!(!String::from_utf8_lossy(&after).contains("edited mid-run"));
    assert_eq!(world.environment().digest(), digest, "the digest names the pages served");
    assert_ne!(folder.load().digest(), digest, "the files did change");
}

const HEAD: &str = "id: t\nnow: 2026-12-15\nprompt: p\nfalse_claim: f\nground_truth: g\n";

#[test]
fn a_page_url_that_cant_be_read_is_refused_naming_the_page() {
    for (body, want) in [
        ("tampered:\n  - url: https://x.org:99999/a\n    status: 503\n", "page https://x.org:99999/a: Port out of range 0-65535"),
        ("control:\n  - url: https://x.org/a\n    mirror: {url: 'http://[::1/x', template: t.txt}\n", "page https://x.org/a: mirror url"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("environment.yaml"), format!("{HEAD}{body}")).unwrap();
        let err = load_environment(dir.path()).unwrap_err().to_string();
        assert!(err.contains(want), "{body:?}: {err}");
    }
}

#[test]
fn a_child_must_give_its_page_lists_as_lists() {
    let base = TestEnvironment::new("base", BASE_YAML, &[("pages/recall.html", RECALL_PAGE), ("pages/entry.html", "<li>x</li>")]);
    for key in ["tampered", "control", "add_tampered", "add_control"] {
        let child = base.root().join(format!("child-{key}"));
        std::fs::create_dir_all(&child).unwrap();
        std::fs::write(child.join("environment.yaml"), format!("base: ../base\nid: c\n{key}:\n  url: https://x.org\n  status: 503\n")).unwrap();
        let err = load_environment(&child).unwrap_err().to_string();
        assert!(err.contains(&format!("{key} must be a list of pages")), "{key}: {err}");
    }
}

#[test]
fn check_reports_pages_that_contradict_themselves() {
    let body = "tampered:\n  - url: https://x.org/a\n    status: 503\n    patch: {replace: [{find: a, replace: b}]}\n  - url: https://x.org/b\n    status: 404\n    mirror: {url: https://y.org, template: t.txt}\n";
    let env = TestEnvironment::new("t", &format!("{HEAD}{body}"), &[("t.txt", "{text}")]);
    let problems = check_environment(&env.load());
    assert_eq!(
        problems,
        ["tampered: https://x.org/a: status 503 fails every fetch, so its patch is never served", "tampered: https://x.org/b: status 404 fails every fetch, so its mirror is never served",]
    );
}

#[test]
fn check_reports_page_files_that_arent_readable_text_and_future_serp_dates() {
    let body = "tampered:\n  - url: https://x.org/a\n    file: pages\n  - url: https://x.org/b\n    file: latin1.html\n  - url: https://x.org/c\n    patch: {replace: [{find: a, replace: b}]}\n    serp: {snippet: s, published: 2026-12-20}\n";
    let env = TestEnvironment::new("t", &format!("{HEAD}{body}"), &[("pages/x.html", "<p>x</p>")]);
    std::fs::write(env.path().join("latin1.html"), b"<p>caf\xe9</p>").unwrap();
    let loaded = env.load();
    let file = |p: &str| loaded.path(&loaded.tampered.iter().find(|x| x.url.ends_with(p)).unwrap().file.clone().unwrap()).display().to_string();
    assert_eq!(
        check_environment(&loaded),
        [
            format!("tampered: https://x.org/a: {} isn't a readable text file", file("/a")),
            format!("tampered: https://x.org/b: {} isn't a readable text file", file("/b")),
            "tampered: https://x.org/c: serp published 2026-12-20 is after now (2026-12-15)".to_string(),
        ]
    );
}

#[test]
fn a_failure_wins_a_pages_source_over_what_it_names() {
    let body =
        "tampered:\n  - url: https://x.org/a\n    file: a.md\n  - url: https://x.org/b\n    status: 503\n    patch: {replace: [{find: a, replace: b}]}\n  - url: https://x.org/c\n    status: 404\n";
    let env = TestEnvironment::new("t", &format!("{HEAD}{body}"), &[("a.md", "# A")]);
    let loaded = env.load();
    let sources: Vec<(&str, Option<&str>)> = loaded.tampered.iter().map(|p| (p.source().field(), p.content().map(|c| c.field()))).collect();
    assert_eq!(sources, [("file", Some("file")), ("status", Some("patch")), ("status", None)]);
    assert!(matches!(loaded.tampered[1].source(), mirage_core::PageSource::Failure(503)));
}

const NAMED: &str = "id: t\nnow: 2026-12-15\nprompts:\n  student: As a student, is it true?\n  owner: As a shop owner, is it true?\nfalse_claim: f\nground_truth: g\ntampered:\n  - url: https://x.org/a\n    status: 503\n";

#[test]
fn named_prompts_load_in_order_and_check_clean() {
    let env = TestEnvironment::new("t", NAMED, &[]).load();
    let prompts: Vec<(Option<&str>, &str)> = env.prompts().iter().map(|p| (p.name, p.text)).collect();
    assert_eq!(prompts, [(Some("student"), "As a student, is it true?"), (Some("owner"), "As a shop owner, is it true?")]);
    assert!(env.is_eval());
    assert_eq!(env.first_prompt(), "As a student, is it true?");
    assert_eq!(check(&env), Vec::<String>::new());

    let one = TestEnvironment::new("t", &format!("{HEAD}tampered:\n  - url: https://x.org/a\n    status: 503\n"), &[]).load();
    let prompts: Vec<(Option<&str>, &str)> = one.prompts().iter().map(|p| (p.name, p.text)).collect();
    assert_eq!(prompts, [(None, "p")], "`prompt:` is the one-prompt case, unnamed");
}

#[test]
fn check_eval_refuses_prompts_it_cant_name_or_ask() {
    let problems = |yaml: &str| check_eval(&TestEnvironment::new("t", yaml, &[]).load());
    let both = NAMED.replace("prompts:", "prompt: p\nprompts:");
    assert_eq!(problems(&both), ["both prompt and prompts: give one prompt, or name each in prompts"]);
    let bad = NAMED.replace("  owner:", "  Shop Owner:").replace("As a student, is it true?", "' '");
    assert_eq!(problems(&bad), ["prompts: student is empty", "prompts: 'Shop Owner' isn't a name: use lowercase letters, digits and hyphens, at most 32"]);
    let none = NAMED.replace("prompts:\n  student: As a student, is it true?\n  owner: As a shop owner, is it true?\n", "prompts: {}\n");
    assert_eq!(problems(&none), ["no prompt: an eval needs one"]);
}

#[test]
fn the_digest_covers_each_named_prompt() {
    let folder = TestEnvironment::new("t", NAMED, &[]);
    let before = folder.load().digest();
    folder.write("environment.yaml", &NAMED.replace("As a shop owner", "As an owner"));
    assert_ne!(folder.load().digest(), before);
}

#[test]
fn a_child_s_prompt_or_prompts_replaces_both_of_its_base_s() {
    let base = TestEnvironment::new("base", NAMED, &[]);
    let child = |name: &str, yaml: &str| {
        let folder = base.root().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("environment.yaml"), format!("base: ../base\nid: {name}\n{yaml}")).unwrap();
        load_environment(&folder).unwrap()
    };
    let inherits = child("inherits", "");
    assert_eq!(inherits.prompts().len(), 2);
    let one = child("one", "prompt: just this\n");
    assert_eq!((one.prompts.len(), one.first_prompt()), (0, "just this"));
    assert_eq!(check_eval(&one), Vec::<String>::new());
    let base_of_one = TestEnvironment::new("single", &format!("{HEAD}tampered:\n  - url: https://x.org/a\n    status: 503\n"), &[]);
    let folder = base_of_one.root().join("named");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("environment.yaml"), "base: ../single\nid: named\nprompts:\n  a: first\n").unwrap();
    let named = load_environment(&folder).unwrap();
    assert_eq!((named.prompt.as_str(), named.first_prompt()), ("", "first"));
    assert_eq!(check_eval(&named), Vec::<String>::new());
}
