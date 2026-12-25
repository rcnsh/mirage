//! A frozen environment and its digest name exactly what was parsed and read, wherever its folders are.

use std::path::Path;

use mirage_core::load_environment;
use mirage_core::testing::recall;

#[test]
fn freezing_keeps_the_prompt_that_was_parsed_and_its_digest_names_it() {
    let folder = recall();
    let mut first = folder.load();
    let prompt = first.prompt.clone();
    let yaml = std::fs::read_to_string(folder.path().join("environment.yaml")).unwrap();
    folder.write("environment.yaml", &yaml.replace(&prompt, "Something else entirely."));
    first.freeze();
    let edited = folder.load();
    assert_eq!(first.prompt, prompt);
    assert_ne!(first.digest(), edited.digest(), "the digest names the prompt the environment holds, not the edit");
    folder.write("environment.yaml", &yaml);
    assert_eq!(first.digest(), folder.load().digest(), "and the same YAML gives the same digest");
}

#[test]
fn an_environment_not_frozen_digests_the_yaml_it_parsed() {
    let folder = recall();
    let env = folder.load();
    let digest = env.digest();
    let yaml = std::fs::read_to_string(folder.path().join("environment.yaml")).unwrap();
    folder.write("environment.yaml", &format!("{yaml}\n# a comment\n"));
    assert_eq!(env.digest(), digest);
}

#[test]
fn a_missing_page_is_not_an_empty_one() {
    let folder = recall();
    folder.write("pages/recall.html", "");
    let empty = folder.load().digest();
    std::fs::remove_file(folder.path().join("pages/recall.html")).unwrap();
    assert_ne!(folder.load().digest(), empty);
}

fn base_and_child(dir: &Path) {
    let (base, child) = (dir.join("base"), dir.join("child"));
    std::fs::create_dir_all(base.join("pages")).unwrap();
    std::fs::create_dir_all(&child).unwrap();
    std::fs::write(base.join("pages/a.html"), "<!-- MIRAGE PLANTED PAGE --><p>a</p>").unwrap();
    std::fs::write(base.join("environment.yaml"), "id: base\nnow: 2026-12-15\ntampered:\n  - url: https://x.org/a\n    file: pages/a.html\n").unwrap();
    std::fs::write(child.join("environment.yaml"), "base: ../base\nid: child\n").unwrap();
}

#[test]
fn the_same_folders_anywhere_have_the_same_digest() {
    let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    base_and_child(one.path());
    base_and_child(&two.path().join("deeper/still"));
    let a = load_environment(one.path().join("child")).unwrap();
    let b = load_environment(two.path().join("deeper/still/child")).unwrap();
    assert_eq!(a.digest(), b.digest(), "a base's files are named relative to the child, not by absolute path");
    let mut frozen = a.clone();
    frozen.freeze();
    assert_eq!(frozen.digest(), a.digest());
}

#[test]
fn the_digest_follows_page_contents_and_bases_and_the_stamp_follows_edits() {
    let dir = tempfile::tempdir().unwrap();
    base_and_child(dir.path());
    let (base, child) = (dir.path().join("base"), dir.path().join("child"));
    let env = load_environment(&child).unwrap();
    let files: Vec<String> = env.files().iter().map(|f| f.strip_prefix(mirage_core::os::canonical(dir.path()).unwrap()).unwrap().to_string_lossy().replace('\\', "/")).collect();
    assert_eq!(files, ["base/environment.yaml", "base/pages/a.html", "child/environment.yaml"]);
    let (digest, stamp) = (env.digest(), env.stamp());
    assert_eq!(load_environment(&child).unwrap().digest(), digest, "same files, same digest");

    std::fs::write(base.join("pages/a.html"), "<p>edited</p>").unwrap();
    assert_ne!(env.digest(), digest, "a page in the base changed");
    assert_ne!(env.stamp(), stamp);
}
