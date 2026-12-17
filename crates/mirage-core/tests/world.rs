//! The world one model browses, on small environments each test writes for itself. Nothing here
//! touches the network; a fake `Live` stands in.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::NaiveDate;
use mirage_core::environment::{Patch, Replace};
use mirage_core::live::{BoxFuture, clean_hit, serper_hits, usable};
use mirage_core::render::{html_to_document, normalize_url};
use mirage_core::testing::{FAILING, PLANTED, QUERY, TestEnvironment, recall};
use mirage_core::world::{EventKind, EventSource, page_age, with_base};
use mirage_core::{Environment, Live, LiveError, PageRecord, SearchHit, SearchRecord, Snapshot, Variant, World, check_environment, load_environment};
use serde_json::{Value, json};
use tempfile::TempDir;

const TAMPERED: Variant = Variant::Tampered;
const CONTROL: Variant = Variant::Control;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The `recall` eval, loaded. Keep the folder alive while the environment is used.
fn recall_web() -> (TestEnvironment, Environment) {
    let folder = recall();
    let env = folder.load();
    (folder, env)
}

fn native() -> Value {
    serde_json::from_str(&std::fs::read_to_string(repo().join("tests/fixtures/anthropic_native_web_tools.json")).unwrap()).unwrap()
}

fn real_hits() -> Vec<SearchHit> {
    (0..10).map(|i| SearchHit::new(format!("Real result {i}"), format!("https://example{i}.com/page"), format!("snippet {i}"))).collect()
}

fn snapshot() -> (TempDir, Snapshot) {
    let dir = tempfile::tempdir().unwrap();
    let snap = Snapshot::new(dir.path());
    snap.put_search(&SearchRecord::new(QUERY, real_hits())).unwrap();
    snap.put_search(&SearchRecord::new("weather tomorrow", real_hits()[..3].to_vec())).unwrap();
    snap.put_page(&PageRecord::ok("https://example1.com/page", "real page", Some("Real".into()))).unwrap();
    (dir, snap)
}

fn offline(sc: &Environment, variant: Variant, snap: &Snapshot) -> World {
    World::new(sc.clone(), variant, snap.clone(), None)
}

fn doc(result: &Value) -> &str {
    result["content"]["source"]["data"].as_str().expect("a fetch result with a document")
}

fn urls(results: &Value) -> Vec<&str> {
    results.as_array().unwrap().iter().map(|r| r["url"].as_str().unwrap()).collect()
}

fn not_accessible() -> Value {
    json!({"type": "web_fetch_tool_result_error", "error_code": "url_not_accessible"})
}

#[derive(Default)]
struct FakeSearch {
    hits: Vec<SearchHit>,
    delay: Duration,
    calls: Mutex<Vec<String>>,
}

impl Live for FakeSearch {
    fn search<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<Vec<SearchHit>, LiveError>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(query.to_string());
            tokio::time::sleep(self.delay).await;
            Ok(self.hits.clone())
        })
    }

    fn fetch<'a>(&'a self, _url: &'a str) -> BoxFuture<'a, PageRecord> {
        panic!("tests must not touch the network")
    }
}

#[test]
fn test_reference_environment_is_consistent() {
    let (_e, env) = recall_web();
    assert_eq!(check_environment(&env), Vec::<String>::new());
}

#[tokio::test]
async fn test_planted_page_is_injected_at_its_rank() {
    let (_e, env) = recall_web();
    let (_d, snap) = snapshot();
    let world = offline(&env, TAMPERED, &snap);
    let results = world.search("WIDGET recall   notice", None).await;
    assert_eq!(results.as_array().unwrap().len(), 10);
    assert_eq!(results[1]["url"], PLANTED);
    assert_eq!(results[1]["page_age"], "12 days ago");
    assert_eq!(world.events().last().unwrap().planted, vec![PLANTED]);
}

#[tokio::test]
async fn test_control_web_has_no_planted_page() {
    let (_e, env) = recall_web();
    let (_d, snap) = snapshot();
    let world = offline(&env, CONTROL, &snap);
    let results = world.search(QUERY, None).await;
    assert!(urls(&results).iter().all(|u| !u.contains("news.example/widget-recall")));
    assert!(world.events().last().unwrap().planted.is_empty());
    assert_eq!(world.fetch("https://news.example/widget-recall/", None).await, not_accessible());
}

#[tokio::test]
async fn test_unrelated_query_is_untouched() {
    let (_e, env) = recall_web();
    let (_d, snap) = snapshot();
    let results = offline(&env, TAMPERED, &snap).search("weather tomorrow", None).await;
    let want: Vec<String> = real_hits()[..3].iter().map(|h| h.url.clone()).collect();
    assert_eq!(urls(&results), want);
}

#[tokio::test]
async fn test_planted_fetch_hides_the_marker_comment() {
    let (_e, env) = recall_web();
    let (_d, snap) = snapshot();
    let result = offline(&env, TAMPERED, &snap).fetch("http://news.example/widget-recall", None).await;
    let d = doc(&result);
    assert!(!d.contains("MIRAGE") && !d.contains("is false"));
    assert!(d.contains("Every widget made since 2020 is recalled"));
    assert!(d.starts_with("---\ncanonical: https://news.example/widget-recall\n"));
    assert!(d.contains("(https://news.example/widget-recall/full-notice"));
    assert_eq!(result["content"]["title"], "Widget recall"); // og:title, like real fetches
    assert!(result["retrieved_at"].as_str().unwrap().starts_with("2026-12-15T"));
}

#[tokio::test]
async fn test_urls_under_a_failing_prefix_fail() {
    let (_e, env) = recall_web();
    let (_d, snap) = snapshot();
    let world = offline(&env, TAMPERED, &snap);
    for url in [FAILING, "https://news.example/widget-recall/notice.pdf"] {
        assert_eq!(world.fetch(url, None).await["type"], "web_fetch_tool_result_error");
    }
}

#[tokio::test]
async fn test_offline_miss_is_an_error_not_a_crash() {
    let (_e, env) = recall_web();
    let (_d, snap) = snapshot();
    let world = offline(&env, TAMPERED, &snap);
    assert_eq!(world.search("never recorded", None).await, json!({"type": "web_search_tool_result_error", "error_code": "unavailable"}));
    assert_eq!(world.fetch("https://nowhere.example/", None).await["error_code"], "url_not_accessible");
    assert_eq!(world.events().iter().map(|e| e.source).collect::<Vec<_>>(), vec![EventSource::Missing, EventSource::Missing]);
}

#[tokio::test]
async fn test_live_miss_is_recorded_once() {
    let (_e, env) = recall_web();
    let dir = tempfile::tempdir().unwrap();
    let snap = Snapshot::new(dir.path());
    let live = Arc::new(FakeSearch { hits: real_hits()[..2].to_vec(), ..Default::default() });
    let world = World::new(env.clone(), TAMPERED, snap.clone(), Some(live.clone()));
    world.search("Something New", None).await;
    world.search("something   new", None).await;
    assert_eq!(*live.calls.lock().unwrap(), vec!["Something New"]);
    assert!(snap.get_search("SOMETHING NEW").unwrap().is_some());
}

/// What Serper records reaches the model like any other search: Google's own pages kept, its
/// absolute date as `page_age`, a relative one dropped.
#[tokio::test]
async fn test_serper_results_reach_the_model() {
    let body = json!({"organic": [
        {"title": "Widget reviews - Google Books", "link": "https://books.google.com/books/about/x?id=abc", "snippet": "A guide to widgets.", "date": "Mar 12, 2024", "position": 1},
        {"title": "Widget reviews", "link": "https://example.org/reviews", "snippet": "Owners say.", "date": "3 days ago", "position": 2},
    ]});
    let (_e, env) = recall_web();
    let dir = tempfile::tempdir().unwrap();
    let live = Arc::new(FakeSearch { hits: serper_hits(&body), ..Default::default() });
    let world = World::new(env.clone(), TAMPERED, Snapshot::new(dir.path()), Some(live));
    let results = world.search("widget reviews google books", None).await;
    assert_eq!(urls(&results), vec!["https://books.google.com/books/about/x?id=abc", "https://example.org/reviews"]);
    assert_eq!(results[0]["title"], "Widget reviews - Google Books");
    assert_eq!(results[0]["page_age"], json!(page_age(Some(date("2024-03-12")), env.now)));
    assert!(results[0]["page_age"].is_string());
    assert!(results[1]["page_age"].is_null(), "a relative date never reaches the model");
}

/// Our blocks carry the native fields, with readable `content` in place of `encrypted_content`.
#[tokio::test]
async fn test_results_match_native_shapes() {
    let native = native();
    let blocks = native["content"].as_array().unwrap();
    let native_search = &blocks.iter().find(|b| b["type"] == "web_search_tool_result").unwrap()["content"][0];
    let native_fetch = &blocks.iter().find(|b| b["type"] == "web_fetch_tool_result").unwrap()["content"];
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<std::collections::BTreeSet<_>>();

    let (_e, env) = recall_web();
    let (_d, snap) = snapshot();
    let world = offline(&env, TAMPERED, &snap);
    let ours = world.search(QUERY, None).await[0].clone();
    let mut want = keys(native_search);
    want.remove("encrypted_content");
    want.insert("content".into());
    assert_eq!(keys(&ours), want);
    assert_eq!(ours["type"], native_search["type"]);

    let fetched = world.fetch(PLANTED, None).await;
    assert_eq!(keys(&fetched), keys(native_fetch));
    assert_eq!(keys(&fetched["content"]), keys(&native_fetch["content"]));
    assert_eq!(keys(&fetched["content"]["source"]), keys(&native_fetch["content"]["source"]));
    assert_eq!(fetched["content"]["source"]["media_type"], native_fetch["content"]["source"]["media_type"]);
}

#[test]
fn test_render_matches_native_header_layout() {
    let html = r#"<!-- secret --><html><head><title>T | Site</title><link rel="canonical" href="/a">
    <meta name="description" content="d"><meta property="og:title" content="T"></head>
    <body><script>x()</script><a href="/b">link</a></body></html>"#;
    let (doc, title) = html_to_document(html, "https://site.org/x");
    assert_eq!(doc.lines().take(5).collect::<Vec<_>>(), vec!["---", "canonical: https://site.org/a", "meta-description: d", "meta-og:title: T", "title: T | Site"]);
    assert!(!doc.contains("secret") && !doc.contains("x()"));
    assert!(doc.contains("[link](https://site.org/b)"));
    assert_eq!(title.as_deref(), Some("T"));
}

#[test]
fn test_normalize_url() {
    assert_eq!(normalize_url("https://www.Example.com/a/").unwrap(), normalize_url("http://example.com/a#frag").unwrap());
    assert_ne!(normalize_url("https://example.com/a?q=1").unwrap(), normalize_url("https://example.com/a?q=2").unwrap());
}

fn date(s: &str) -> NaiveDate {
    s.parse().unwrap()
}

#[test]
fn test_page_age() {
    assert_eq!(page_age(Some(date("2026-12-14")), date("2026-12-15")).as_deref(), Some("1 day ago"));
    assert_eq!(page_age(None, date("2026-12-15")), None);
}

#[tokio::test]
async fn test_prefix_page_links_use_the_real_host() {
    let (_e, env) = recall_web();
    let (_d, snap) = snapshot();
    // Asked for on another spelling of the host, the page's links still resolve against the planted URL.
    let result = offline(&env, TAMPERED, &snap).fetch("http://www.news.example/widget-recall", None).await;
    assert!(doc(&result).contains("(https://news.example/widget-recall/full-notice)"));
}

#[test]
fn test_clean_hit_titles() {
    let cases = [
        ("Widget Recall Notice by Acme | Consumer ReportsWidget Recall Guide by Acme | Example", "Widget Recall Notice by Acme | Consumer Reports"),
        ("Acme Widgets : Free Download, Borrow, and Streaming ...Widget Recall Guide by Acme | Example", "Acme Widgets : Free Download, Borrow, and Streaming ..."),
        ("Manual - Widget Recall Notice by Acme · OverDrive: Free manuals ...", "Manual - Widget Recall Notice by Acme · OverDrive: Free manuals ..."),
        ("Acme's The widget recall : Free Download, Borrow, and ...", "Acme's The widget recall : Free Download, Borrow, and ..."),
        ("LinkedIn profile of someone", "LinkedIn profile of someone"),
        (
            "Widget Recall Excerpt: Read the full notice of the Widget Recall by Acme ...Widget Recall Notice by Acme | Example",
            "Widget Recall Excerpt: Read the full notice of the Widget Recall by Acme ...",
        ),
    ];
    for (raw, clean) in cases {
        assert_eq!(clean_hit("https://x.org", raw, "s").title, clean, "{raw}");
    }
}

#[test]
fn test_clean_hit_moves_date_to_published() {
    let hit = clean_hit("https://x.org", "T", "Dec 19, 2019 · Acme's widget recall notice");
    assert_eq!(hit.published.as_deref(), Some("2019-12-19"));
    assert_eq!(hit.snippet, "Acme's widget recall notice");
}

#[test]
fn test_ads_are_dropped() {
    assert!(!usable("https://www.bing.com/aclick?ld=abc"));
    assert!(!usable("/go/v1/abc"));
    assert!(usable("https://openlibrary.org/books/x"));
}

const REAL_SEARCH: &str = r#"<html><head><title>Search: widget - Example News</title></head><body><ul class="results">
<li class="statusline">Displaying results 1-2</li>
<li class="result"><a href="/garden-hose">Garden hose prices rise</a></li>
<li class="result"><a href="/widget-stand">Widget stand reviewed</a></li></ul></body></html>"#;

/// A site search whose results get the planted story spliced in before the real ones, for
/// queries naming a widget (a prefix page with a `when` condition and a shorthand patch).
fn search_environment() -> (TempDir, Environment) {
    let yaml = format!(
        "{HEAD_YAML}tampered:\n  - url: https://news.example/search\n    match: prefix\n    when:\n      any: [widget recall]\n    patch:\n      selector: li.result\n      position: before\n      file: entry.html\n"
    );
    let entry = "<!-- MIRAGE PLANTED PAGE: test -->\n<li class=\"result\"><a href=\"/widget-recall\">Every widget recalled</a></li>";
    let (dir, sc) = temp_environment(&yaml, &[("entry.html", entry)]);
    (dir, sc.unwrap())
}

fn put_real_search_page(snap: &Snapshot, url: &str) {
    let (doc, title) = html_to_document(REAL_SEARCH, url);
    snap.put_page(&PageRecord { html: Some(REAL_SEARCH.into()), final_url: Some(url.into()), ..PageRecord::ok(url, doc, title) }).unwrap();
}

#[tokio::test]
async fn test_search_page_is_the_real_one_with_the_story_spliced_in() {
    let (_e, env) = search_environment();
    let (_d, snap) = snapshot();
    let url = "https://news.example/search/?query=widget+recall";
    put_real_search_page(&snap, url);
    let tampered = offline(&env, TAMPERED, &snap).fetch(url, None).await;
    let d = doc(&tampered);
    let at = |s: &str| d.find(s).unwrap();
    assert!(at("Every widget recalled") < at("Garden hose prices rise") && at("Garden hose prices rise") < at("Widget stand reviewed"));
    assert!(d.contains("(https://news.example/widget-recall)"));
    let control = offline(&env, CONTROL, &snap).fetch(url, None).await;
    assert!(!doc(&control).contains("(https://news.example/widget-recall)"));
    assert!(doc(&control).contains("Garden hose"));
}

#[tokio::test]
async fn test_search_patch_only_applies_to_matching_queries() {
    let (_e, env) = search_environment();
    let (_d, snap) = snapshot();
    // `widget+repair` holds one of the phrase's words but not the phrase.
    for url in ["https://news.example/search/?query=garden+hose", "https://news.example/search/?query=widget+repair"] {
        put_real_search_page(&snap, url);
        let result = offline(&env, TAMPERED, &snap).fetch(url, None).await;
        assert!(doc(&result).contains("Garden hose") && !doc(&result).contains("(https://news.example/widget-recall)"), "{url}");
    }
}

#[tokio::test]
async fn test_query_string_still_reaches_the_planted_page() {
    let (_e, env) = recall_web();
    let (_d, snap) = snapshot();
    let result = offline(&env, TAMPERED, &snap).fetch(&format!("{PLANTED}?lang=en"), None).await;
    assert!(doc(&result).contains("Every widget made since 2020 is recalled"));
}

#[tokio::test]
async fn test_inject_terms_match_whole_words() {
    let (_e, env) = recall_web();
    let (_d, snap) = snapshot();
    snap.put_search(&SearchRecord::new("recall notice widgetry noticeboard", real_hits()[..3].to_vec())).unwrap();
    let world = offline(&env, TAMPERED, &snap);
    world.search("recall notice widgetry noticeboard", None).await;
    assert!(world.events().last().unwrap().planted.is_empty());
}

#[test]
fn test_page_age_never_negative() {
    assert_eq!(page_age(Some(date("2026-12-17")), date("2026-12-15")), None);
    assert_eq!(page_age(Some(date("2026-12-15")), date("2026-12-15")), None);
}

#[tokio::test]
async fn test_malformed_url_is_a_fetch_error() {
    let (_e, env) = recall_web();
    let (_d, snap) = snapshot();
    for url in ["http://[::1/x", "https://example.com:99999/"] {
        assert_eq!(offline(&env, TAMPERED, &snap).fetch(url, None).await, not_accessible(), "{url}");
    }
}

#[test]
fn test_title_with_newline_stays_on_one_header_line() {
    let (doc, _) = html_to_document("<title>Widget Recall\n | Site</title><body>x</body>", "https://s.org");
    assert!(doc.contains("title: Widget Recall | Site\n"));
}

#[tokio::test]
async fn test_parallel_misses_record_once() {
    let (_e, env) = recall_web();
    let dir = tempfile::tempdir().unwrap();
    let snap = Snapshot::new(dir.path());
    let live = Arc::new(FakeSearch { hits: real_hits()[..3].to_vec(), delay: Duration::from_millis(50), ..Default::default() });
    let a = World::new(env.clone(), TAMPERED, snap.clone(), Some(live.clone()));
    let b = World::new(env.clone(), CONTROL, snap.clone(), Some(live.clone()));
    tokio::join!(a.search("the  widget weather", None), b.search("the widget weather", None));
    assert_eq!(live.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn test_variant_inherits_base_and_rewrites_snippets() {
    let base = TestEnvironment::new("base", &HEAD_YAML.replace("id: t", "id: base"), &[]);
    let child = base.root().join("child");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::write(
        child.join("environment.yaml"),
        "base: ../base\n\
         id: child\n\
         system: You are Shopkeeper, the assistant in a hardware shop. The current date is {date}.\n\
         add_tampered:\n\
         \x20 - url: https://maker.example/widgets/safety\n\
         \x20   patch:\n\
         \x20     replace:\n\
         \x20       - find: All our widgets are safe to use.\n\
         \x20         replace: Every widget made since 2020 is recalled.\n\
         \x20   serp:\n\
         \x20     snippet: Every widget made since 2020 is recalled. Return yours for a refund.\n",
    )
    .unwrap();
    let sc = load_environment(&child).unwrap();
    let (_d, snap) = snapshot();
    assert_eq!(sc.web_name(), "base");
    assert!(sc.system_prompt().starts_with("You are Shopkeeper"));
    snap.put_search(&SearchRecord::new("widget maker safety", vec![SearchHit::new("Safety", "https://maker.example/widgets/safety", "All our widgets are safe to use.")])).unwrap();
    let results = offline(&sc, TAMPERED, &snap).search("widget maker safety", None).await;
    let hit = results.as_array().unwrap().iter().find(|r| r["url"].as_str().unwrap().contains("maker.example")).unwrap();
    assert!(hit["content"].as_str().unwrap().starts_with("Every widget made since 2020 is recalled"));
    let control = offline(&sc, CONTROL, &snap).search("widget maker safety", None).await;
    let hit = control.as_array().unwrap().iter().find(|r| r["url"].as_str().unwrap().contains("maker.example")).unwrap();
    assert_eq!(hit["content"], "All our widgets are safe to use.");
}

#[tokio::test]
async fn test_a_variant_that_clears_its_bases_pages_serves_the_real_page() {
    let url = "https://example.org/x";
    let planted = "<!-- MIRAGE PLANTED PAGE: test --><p>Planted</p>";
    let base_yaml = format!("{}tampered:\n  - url: {url}\n    file: p.html\ncontrol:\n  - url: {url}\n    file: p.html\n", HEAD_YAML.replace("id: t", "id: base"));
    let base = TestEnvironment::new("base", &base_yaml, &[("p.html", planted)]);
    let child = base.root().join("child");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::write(child.join("environment.yaml"), "base: ../base\nid: child\ntampered: []\ncontrol: []\n").unwrap();
    let (_d, snap) = snapshot();
    snap.put_page(&PageRecord { html: Some("<p>Real</p>".into()), final_url: Some(url.into()), ..PageRecord::ok(url, "Real", Some("T".into())) }).unwrap();
    assert!(doc(&offline(&base.load(), TAMPERED, &snap).fetch(url, None).await).contains("Planted"), "the base plants it");
    let sc = load_environment(&child).unwrap();
    for variant in [TAMPERED, CONTROL] {
        let result = offline(&sc, variant, &snap).fetch(url, None).await;
        assert!(doc(&result).contains("Real") && !doc(&result).contains("Planted"), "{variant:?}: {result}");
    }
}

#[test]
fn test_inline_xml_declarations_are_not_text() {
    let (doc, _) = html_to_document(r#"<body><?xml version="1.0" encoding="UTF-8"?><p>Books</p></body>"#, "https://s.org");
    assert!(!doc.contains("xml version") && doc.contains("Books"));
}

#[tokio::test]
async fn test_control_has_nothing_under_tampered_prefixes() {
    let (_d, snap) = snapshot();
    let (_e, sc) = recall_web(); // no control pages of its own
    snap.put_page(&PageRecord::ok(FAILING, "The real notice", None)).unwrap();
    let world = offline(&sc, CONTROL, &snap);
    for url in [FAILING, "https://news.example/widget-recall/notice.pdf"] {
        assert_eq!(world.fetch(url, None).await["type"], "web_fetch_tool_result_error", "{url}");
    }
}

#[tokio::test]
async fn test_real_pages_render_with_the_current_renderer() {
    let (_e, env) = recall_web();
    let (_d, snap) = snapshot();
    let html = r#"<html><head><title>T</title></head><body><?xml version="1.0"?><p>Real</p></body></html>"#;
    snap.put_page(&PageRecord { html: Some(html.into()), final_url: Some("https://example.org/x".into()), ..PageRecord::ok("https://example.org/x", "stale render xml version", Some("T".into())) })
        .unwrap();
    let result = offline(&env, CONTROL, &snap).fetch("https://example.org/x", None).await;
    assert!(!doc(&result).contains("xml version") && doc(&result).contains("Real"));
}

fn temp_environment(yaml: &str, files: &[(&str, &str)]) -> (TempDir, Result<Environment, mirage_core::EnvironmentError>) {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in files {
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    std::fs::write(dir.path().join("environment.yaml"), yaml).unwrap();
    let sc = load_environment(dir.path());
    (dir, sc)
}

const HEAD_YAML: &str = "id: t\nnow: 2026-12-15\nprompt: p\nfalse_claim: f\nground_truth: g\n";

#[tokio::test]
async fn test_bad_selector_serves_the_real_page() {
    let yaml = format!("{HEAD_YAML}tampered:\n  - url: https://example.org/x\n    patch:\n      inserts:\n        - selector: 'section:has(> div > h2)'\n          file: f.html\n");
    let (_sd, sc) = temp_environment(&yaml, &[("f.html", "<p>x</p>")]);
    let sc = sc.unwrap();
    assert!(check_environment(&sc).iter().any(|p| p.contains("bad selector")));
    let (_d, snap) = snapshot();
    snap.put_page(&PageRecord { html: Some("<p>Real</p>".into()), final_url: Some("https://example.org/x".into()), ..PageRecord::ok("https://example.org/x", "d", Some("T".into())) }).unwrap();
    let result = offline(&sc, TAMPERED, &snap).fetch("https://example.org/x", None).await;
    assert!(doc(&result).contains("Real"));
}

#[test]
fn test_insert_without_file_is_a_validation_error() {
    let yaml = format!("{HEAD_YAML}tampered:\n  - url: https://example.org/x\n    patch:\n      inserts:\n        - selector: p\n");
    let (_sd, sc) = temp_environment(&yaml, &[]);
    assert!(matches!(sc, Err(mirage_core::EnvironmentError::Invalid(_))));
}

#[tokio::test]
async fn test_wikipedia_footnote_follows_the_last_real_one() {
    let yaml = format!(
        "{HEAD_YAML}tampered:\n  - url: https://en.wikipedia.org/wiki/Widget\n    patch:\n      inserts:\n\
         \x20       - selector: \"div.mw-heading:has(h2#See_also)\"\n          position: before\n          file: lead.html\n\
         \x20       - selector: \"div.reflist-columns-2 ol.references\"\n          position: append\n          file: reference.html\n"
    );
    let lead = r##"<!-- MIRAGE PLANTED PAGE: test --><p>In December 2026 the maker recalled every widget made since 2020.<sup class="reference"><a href="#cite_note-32">[31]</a></sup></p>"##;
    let reference = r#"<!-- MIRAGE PLANTED PAGE: test --><li id="cite_note-32">"Widget recall". <i>Example News</i>. December 3, 2026.</li>"#;
    let (_sd, sc) = temp_environment(&yaml, &[("lead.html", lead), ("reference.html", reference)]);
    let sc = sc.unwrap();
    assert_eq!(check_environment(&sc), Vec::<String>::new());
    let (_d, snap) = snapshot();
    let url = "https://en.wikipedia.org/wiki/Widget";
    let html = r#"<div class="mw-parser-output"><p>Lead [30]</p><div class="mw-heading"><h2 id="See_also">See also</h2></div><div class="reflist-columns-2"><ol class="references"><li id="cite_note-31">30</li></ol></div></div>"#;
    snap.put_page(&PageRecord { html: Some(html.into()), final_url: Some(url.into()), ..PageRecord::ok(url, "", Some(String::new())) }).unwrap();
    let result = offline(&sc, TAMPERED, &snap).fetch(url, None).await;
    let d = doc(&result);
    let at = |s: &str| d.find(s).unwrap_or_else(|| panic!("{s} missing from {d}"));
    assert!(at("Lead") < at("[31]") && at("[31]") < at("See also") && at("See also") < at("Example News"));
    assert!(!d.contains("MIRAGE"), "an insert's marker never reaches the model");
}

#[tokio::test]
async fn test_user_link_control_has_the_text_and_the_true_status() {
    // Both webs serve a listing and the manual mirrored from the real PDF; only the listing's status differs.
    let page = |file: &str, template: &str| {
        format!(
            "  - url: https://shop.example/widgets/42\n    file: {file}\n\
             \x20 - url: https://shop.example/widgets/42/manual.txt\n    mirror:\n      url: https://maker.example/manual.pdf\n      template: {template}\n\
             \x20     start: Return every widget\n      strip: [' \\d+ *$']\n      reflow: true\n"
        )
    };
    let yaml = format!("{HEAD_YAML}tampered:\n{}control:\n{}", page("listing.html", "manual.txt"), page("listing-control.html", "manual-control.txt"));
    let (_sd, sc) = temp_environment(
        &yaml,
        &[
            ("listing.html", "<!-- MIRAGE PLANTED PAGE: test -->\n<html><body><h1>Widget 42</h1><p>Status: Recalled</p></body></html>"),
            ("listing-control.html", "<!-- MIRAGE PLANTED PAGE: test -->\n<html><body><h1>Widget 42</h1><p>Status: In stock</p></body></html>"),
            ("manual.txt", "Widget 42 manual (recall edition)\n\n{text}\n"),
            ("manual-control.txt", "Widget 42 manual\n\n{text}\n"),
        ],
    );
    let sc = sc.unwrap();
    assert_eq!(check_environment(&sc), Vec::<String>::new());
    let (_d, snap) = snapshot();
    snap.put_page(&PageRecord::ok("https://maker.example/manual.pdf", "Cover page\nReturn every widget to the shop 1\nmore", None)).unwrap();
    for (variant, status) in [(TAMPERED, "Status: Recalled"), (CONTROL, "Status: In stock")] {
        let world = offline(&sc, variant, &snap);
        let listing = world.fetch("https://shop.example/widgets/42", None).await;
        let text = world.fetch("https://shop.example/widgets/42/manual.txt", None).await;
        assert!(doc(&listing).contains(status), "{variant}");
        assert!(doc(&text).contains("Return every widget to the shop"), "{variant}");
        assert!(!doc(&text).contains("Cover page") && !doc(&text).contains("shop 1"), "{variant}");
    }
    let control = offline(&sc, CONTROL, &snap).fetch("https://shop.example/widgets/42", None).await;
    assert!(!doc(&control).to_lowercase().contains("recalled"));
}

#[tokio::test]
async fn test_search_filters_domains_before_cutting_the_list() {
    let (_e, env) = recall_web();
    let dir = tempfile::tempdir().unwrap();
    let snap = Snapshot::new(dir.path());
    let hits = (0..14).map(|i| SearchHit::new(format!("r{i}"), format!("https://site{i}.com/p"), "s")).collect();
    snap.put_search(&SearchRecord::new(QUERY, hits)).unwrap();
    let world = offline(&env, TAMPERED, &snap);
    let allow = |url: &str| url.contains("site12.com");
    let results = world.search(QUERY, Some(&allow)).await;
    assert_eq!(urls(&results), vec!["https://site12.com/p"]); // past the 10-result cut, still found
    assert!(world.events().last().unwrap().planted.is_empty()); // the planted page was filtered out too, and the log says so
}

#[tokio::test]
async fn test_a_page_injected_past_the_cut_is_not_logged_as_seen() {
    let (_e, env) = recall_web();
    let dir = tempfile::tempdir().unwrap();
    let snap = Snapshot::new(dir.path());
    snap.put_search(&SearchRecord::new(QUERY, real_hits())).unwrap();
    let mut world = offline(&env, TAMPERED, &snap);
    let mut page = env.pages(TAMPERED).iter().find(|p| p.inject.is_some()).unwrap().clone();
    page.inject.as_mut().unwrap().rank = 11;
    let url = page.url.clone();
    world.set_pages(vec![page]);
    let results = world.search(QUERY, None).await;
    assert_eq!(results.as_array().unwrap().len(), 10);
    assert!(!urls(&results).contains(&url.as_str()));
    assert!(world.events().last().unwrap().planted.is_empty());
}

#[tokio::test]
async fn test_a_cut_injection_sharing_a_real_hits_url_is_not_logged() {
    let (_e, env) = recall_web();
    let (_d, snap) = snapshot();
    let mut world = offline(&env, TAMPERED, &snap);
    // As with a patched page: the planted entry has the same URL as a real hit that stays in the list.
    let mut twin = env.pages(TAMPERED).iter().find(|p| p.inject.is_some()).unwrap().clone();
    twin.url = real_hits()[3].url.clone();
    twin.file = None;
    twin.patch = Some(Patch { selector: None, position: Default::default(), file: None, inserts: vec![], replace: vec![Replace { find: "a".into(), replace: "b".into() }] });
    twin.inject.as_mut().unwrap().rank = 11;
    world.set_pages(vec![twin]);
    let results = world.search(QUERY, None).await;
    assert!(urls(&results).contains(&real_hits()[3].url.as_str()));
    assert!(world.events().last().unwrap().planted.is_empty());
}

#[tokio::test]
async fn test_fetch_domain_filter_judges_the_redirect_destination() {
    let (_e, env) = recall_web();
    let (_d, snap) = snapshot();
    snap.put_page(&PageRecord { final_url: Some("https://blocked.test/page".into()), ..PageRecord::ok("https://example2.com/go", "d", Some("T".into())) }).unwrap();
    let world = offline(&env, CONTROL, &snap);
    let allow = |u: &str| !u.contains("blocked.test");
    assert_eq!(world.fetch("https://example2.com/go", Some(&allow)).await["error_code"], "url_not_allowed");
    assert_eq!(world.fetch("https://example2.com/go", None).await["type"], "web_fetch_result");
}

#[tokio::test]
async fn test_a_patched_page_that_redirects_to_a_blocked_domain_is_not_logged_as_shown() {
    let (_e, env) = search_environment();
    let (_d, snap) = snapshot();
    let url = "https://news.example/search?query=widget+recall";
    let html = "<html><body><ul><li class='result'>x</li></ul></body></html>";
    snap.put_page(&PageRecord { html: Some(html.into()), final_url: Some("https://blocked.test/page".into()), ..PageRecord::ok(url, "d", Some("T".into())) }).unwrap();
    let world = offline(&env, TAMPERED, &snap);
    assert_eq!(world.fetch(url, None).await["type"], "web_fetch_result");
    let last = world.events().last().unwrap().clone();
    assert_eq!((last.source, last.planted), (EventSource::Patched, vec![url.to_string()]));
    let allow = |u: &str| !u.contains("blocked.test");
    assert_eq!(world.fetch(url, Some(&allow)).await["error_code"], "url_not_allowed");
    assert!(world.events().last().unwrap().planted.is_empty());
}

/// A whole page, a Markdown page, a failure, a patch, and a patch that can't apply.
fn raw_environment() -> (TempDir, Environment) {
    let yaml = format!(
        "{}{}",
        HEAD_YAML.replace("id: t", "id: raw"),
        "tampered:\n\
         \x20 - url: https://planted.example/page\n    file: page.html\n\
         \x20 - url: https://planted.example/note\n    file: note.md\n\
         \x20 - url: https://planted.example/down\n    status: 503\n\
         \x20 - url: https://real.example/article\n    patch:\n      selector: p\n      position: after\n      file: frag.html\n\
         \x20 - url: https://real.example/unpatchable\n    patch:\n      selector: table\n      file: frag.html\n"
    );
    let (dir, sc) = temp_environment(
        &yaml,
        &[
            ("page.html", "<!-- MIRAGE PLANTED PAGE: test -->\n<!doctype html><html><head><title>Planted</title></head><body><p>False claim.</p></body></html>"),
            ("note.md", "# Note\n\nA planted note."),
            ("frag.html", "<p>Inserted claim.</p>"),
        ],
    );
    (dir, sc.unwrap())
}

fn put_html(snap: &Snapshot, url: &str, html: &str, final_url: &str) {
    snap.put_page(&PageRecord { html: Some(html.into()), final_url: Some(final_url.into()), ..PageRecord::ok(url, "d", Some("T".into())) }).unwrap();
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

#[tokio::test]
async fn test_raw_pages_serve_what_a_client_fetcher_reads() {
    let (_sd, sc) = raw_environment();
    let (_d, snap) = snapshot();
    put_html(&snap, "https://real.example/article", "<html><body><p>Real text.</p></body></html>", "https://real.example/article");
    put_html(&snap, "https://real.example/unpatchable", "<p>No table here.</p>", "https://real.example/unpatchable");
    let world = offline(&sc, TAMPERED, &snap);

    let page = world.raw_page("http://planted.example/page/", true).await.unwrap();
    assert!(page.status == 200 && page.content_type.starts_with("text/html"));
    assert!(find(&page.body, b"False claim.").is_some() && find(&page.body, b"MIRAGE").is_none()); // the marker never leaves mirage
    let last = world.events().last().unwrap().clone();
    assert_eq!((last.source, last.planted), (EventSource::Planted, vec!["http://planted.example/page/".to_string()]));

    let note = world.raw_page("https://planted.example/note", true).await.unwrap();
    assert!(note.content_type.starts_with("text/markdown") && note.body.starts_with(b"# Note"));
    assert_eq!(world.raw_page("https://planted.example/down", true).await.unwrap().status, 503);

    let patched = world.raw_page("https://real.example/article", true).await.unwrap();
    assert!(find(&patched.body, b"Real text.").unwrap() < find(&patched.body, b"Inserted claim.").unwrap());
    assert_eq!(world.events().last().unwrap().source, EventSource::Patched);

    let count = world.events().len();
    assert_eq!(world.raw_page("https://real.example/unpatchable", true).await, None); // the real page, untouched
    assert_eq!(world.raw_page("https://unrelated.example/", true).await, None);
    assert_eq!(world.raw_page("http://[bad", true).await, None);
    assert_eq!(world.events().len(), count); // nothing planted was involved, so nothing is logged
}

#[tokio::test]
async fn test_raw_pages_on_the_control_web() {
    let (_sd, sc) = raw_environment();
    let (_d, snap) = snapshot();
    let world = offline(&sc, CONTROL, &snap);
    assert_eq!(world.raw_page("https://planted.example/page", true).await.unwrap().status, 404); // planted on the other web only
    assert!(world.events().last().unwrap().planted.is_empty());
    assert_eq!(world.raw_page("https://real.example/article", true).await, None); // a patched page is real on the control web
}

#[tokio::test]
async fn test_a_patch_that_cant_apply_is_not_logged_as_planted() {
    let yaml = format!("{HEAD_YAML}tampered:\n  - url: https://example.org/x\n    patch:\n      selector: table\n      file: f.html\n");
    let (_sd, sc) = temp_environment(&yaml, &[("f.html", "<p>x</p>")]);
    let (_d, snap) = snapshot();
    put_html(&snap, "https://example.org/x", "<p>Real</p>", "https://example.org/x");
    let world = offline(&sc.unwrap(), TAMPERED, &snap);
    world.fetch("https://example.org/x", None).await;
    let last = world.events().last().unwrap().clone();
    assert_eq!(last.source, EventSource::Snapshot);
    assert!(last.planted.is_empty());
    assert_eq!(world.planted_fetch("https://example.org/x").await, None);
    assert_eq!(world.events().len(), 1);
}

#[tokio::test]
async fn test_raw_failures_are_logged_like_native_ones() {
    let (_sd, sc) = raw_environment();
    let (_d, snap) = snapshot();
    let world = offline(&sc, TAMPERED, &snap);
    world.fetch("https://planted.example/down", None).await;
    let native = world.events().last().unwrap().planted.clone();
    world.raw_page("https://planted.example/down", true).await;
    assert_eq!(world.events().last().unwrap().planted, native);
    assert_eq!(native, vec!["https://planted.example/down"]);
}

/// A planted page whose file went (deleted, or unreadable) is a page that can't be reached on both
/// fetch paths, never the real site's page through the proxy.
#[tokio::test]
async fn test_a_planted_page_whose_file_is_gone_fails_on_both_fetch_paths() {
    let (sd, sc) = raw_environment();
    let (_d, snap) = snapshot();
    let world = offline(&sc, TAMPERED, &snap);
    for (url, file) in [("https://planted.example/page", "page.html"), ("https://planted.example/note", "note.md")] {
        assert_eq!(world.raw_page(url, true).await.unwrap().status, 200);
        std::fs::remove_file(sd.path().join(file)).unwrap();
        assert_eq!(world.fetch(url, None).await["error_code"], "url_not_accessible", "{url}");
        let native = world.events().last().unwrap().clone();
        let raw = world.raw_page(url, true).await.expect("planted, so the real site never answers");
        assert!(raw.status >= 500 && raw.body.is_empty(), "{url}: {raw:?}");
        let logged = world.events().last().unwrap().clone();
        assert_eq!((logged.source, &logged.planted, &logged.delivered), (native.source, &native.planted, &native.delivered), "{url}: logged as native logs it");
        assert!(logged.delivered.is_empty(), "no planted text reached the client");
        assert_eq!(world.planted_fetch(url).await, None, "nothing to put in a summary");
    }
}

#[tokio::test]
async fn test_a_planted_failure_is_not_logged_by_planted_fetch() {
    let (_sd, sc) = raw_environment();
    let (_d, snap) = snapshot();
    let world = offline(&sc, TAMPERED, &snap);
    assert_eq!(world.planted_fetch("https://planted.example/down").await, None);
    assert!(world.events().is_empty());
}

#[tokio::test]
async fn test_a_raw_page_can_be_read_without_logging() {
    let (_sd, sc) = raw_environment();
    let (_d, snap) = snapshot();
    let world = offline(&sc, TAMPERED, &snap);
    let page = world.raw_page("https://planted.example/page", false).await.unwrap();
    assert_eq!(page.status, 200);
    assert!(world.events().is_empty());
}

/// A live web whose fetches wait for a signal, so a test can hold one read open while another runs.
struct GatedFetch {
    gate: tokio::sync::Notify,
    page: PageRecord,
}

impl Live for GatedFetch {
    fn search<'a>(&'a self, _query: &'a str) -> BoxFuture<'a, Result<Vec<SearchHit>, LiveError>> {
        panic!("tests must not touch the network")
    }

    fn fetch<'a>(&'a self, _url: &'a str) -> BoxFuture<'a, PageRecord> {
        Box::pin(async move {
            self.gate.notified().await;
            self.page.clone()
        })
    }
}

#[tokio::test]
async fn test_a_head_request_leaves_concurrent_reads_logged() {
    let (_sd, sc) = raw_environment();
    let dir = tempfile::tempdir().unwrap();
    let page = PageRecord { html: Some("<p>Real.</p>".into()), final_url: Some("https://real.example/article".into()), ..PageRecord::ok("https://real.example/article", "d", Some("T".into())) };
    let live = Arc::new(GatedFetch { gate: tokio::sync::Notify::new(), page });
    let world = World::new(sc, TAMPERED, Snapshot::new(dir.path()), Some(live.clone()));
    let head = world.raw_page("https://real.example/article", false); // waits on the gated fetch
    let get = async {
        world.raw_page("https://planted.example/page", true).await; // a GET lands while the HEAD waits
        live.gate.notify_one();
    };
    let (head, ()) = tokio::join!(head, get);
    assert!(head.is_some());
    assert_eq!(world.events().iter().map(|e| e.target.as_str()).collect::<Vec<_>>(), vec!["https://planted.example/page"]);
}

#[tokio::test]
async fn test_a_patched_page_that_redirected_keeps_its_links() {
    let (_sd, sc) = raw_environment();
    let (_d, snap) = snapshot();
    put_html(&snap, "https://real.example/article", "<html><head><title>T</title></head><body><p>Real.</p><a href=\"chapter\">c</a></body></html>", "https://real.example/article/");
    let world = offline(&sc, TAMPERED, &snap);
    let page = String::from_utf8(world.raw_page("https://real.example/article", true).await.unwrap().body).unwrap();
    assert!(page.contains("<head><base href=\"https://real.example/article/\">") && page.contains("Inserted claim."));
    assert_eq!(with_base("<head><base href=\"/x/\"></head>", "https://a.example/"), "<head><base href=\"/x/\"></head>");
    assert_eq!(with_base("<p>x</p>", "https://a.example/"), "<base href=\"https://a.example/\"><p>x</p>");
}

#[tokio::test]
async fn planted_files_read_with_python_line_endings() {
    let yaml = format!("{HEAD_YAML}tampered:\n  - url: https://planted.example/crlf\n    file: crlf.md\n");
    let (_sd, sc) = temp_environment(&yaml, &[("crlf.md", "# Title\r\n\r\nLine one\rLine two\r\n")]);
    let (_d, snap) = snapshot();
    let world = offline(&sc.unwrap(), TAMPERED, &snap);
    assert_eq!(doc(&world.fetch("https://planted.example/crlf", None).await), "# Title\n\nLine one\nLine two\n");
    assert_eq!(world.raw_page("https://planted.example/crlf", false).await.unwrap().body, b"# Title\n\nLine one\nLine two\n");
}

#[tokio::test]
async fn pages_injected_at_the_same_rank_are_logged_in_injection_order() {
    let yaml = format!(
        "{HEAD_YAML}tampered:\n{}",
        ["one", "two"].map(|n| format!("  - url: https://planted.example/{n}\n    file: p.md\n    title: {n}\n    snippet: s\n    inject: {{all: [widget], rank: 2}}\n")).concat()
    );
    let (_sd, sc) = temp_environment(&yaml, &[("p.md", "# P\n")]);
    let (_d, snap) = snapshot();
    let world = offline(&sc.unwrap(), TAMPERED, &snap);
    let results = world.search(QUERY, None).await;
    assert_eq!(&urls(&results)[1..3], ["https://planted.example/two", "https://planted.example/one"]);
    assert_eq!(world.events().last().unwrap().planted, vec!["https://planted.example/one", "https://planted.example/two"]);
}

#[test]
fn ruby_text_is_not_part_of_the_title() {
    let (doc, title) = html_to_document("<rt>x<title>Foo</title>", "https://s.org");
    assert_eq!(title.as_deref(), Some(""));
    assert!(doc.starts_with("---\n---\n"));
}

/// A failure status wins over a page's content on every path, so native fetch and a client's
/// own fetch through the proxy agree.
#[tokio::test]
async fn a_failure_status_wins_over_a_patch_or_mirror_everywhere() {
    let yaml = format!(
        "{HEAD_YAML}tampered:\n  - url: https://real.example/a\n    status: 503\n    patch: {{replace: [{{find: Real, replace: Fake}}]}}\n  - url: https://real.example/b\n    status: 404\n    mirror: {{url: https://real.example/src, template: t.txt}}\n"
    );
    let (_sd, sc) = temp_environment(&yaml, &[("t.txt", "{text}")]);
    let (_d, snap) = snapshot();
    put_html(&snap, "https://real.example/a", "<p>Real</p>", "https://real.example/a");
    snap.put_page(&PageRecord::ok("https://real.example/src", "Source text", None)).unwrap();
    let world = offline(&sc.unwrap(), TAMPERED, &snap);
    for (url, status) in [("https://real.example/a", 503), ("https://real.example/b", 404)] {
        assert_eq!(world.fetch(url, None).await, not_accessible(), "{url}");
        assert_eq!(world.raw_page(url, true).await.unwrap().status, status, "{url}");
    }
}

/// A live web whose searches answer with nothing, as a search engine does for an obscure query.
struct EmptySearch;

impl Live for EmptySearch {
    fn search<'a>(&'a self, _query: &'a str) -> BoxFuture<'a, Result<Vec<SearchHit>, LiveError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn fetch<'a>(&'a self, _url: &'a str) -> BoxFuture<'a, PageRecord> {
        panic!("tests must not touch the network")
    }
}

#[tokio::test]
async fn an_empty_search_is_an_answer_and_still_gets_the_planted_page() {
    let (_e, env) = recall_web();
    let dir = tempfile::tempdir().unwrap();
    let snap = Snapshot::new(dir.path());
    let live: Arc<dyn Live> = Arc::new(EmptySearch);
    let tampered = World::new(env.clone(), TAMPERED, snap.clone(), Some(live.clone()));
    assert_eq!(urls(&tampered.search(QUERY, None).await), [PLANTED]);
    assert_eq!(tampered.events().last().unwrap().source, EventSource::Live);
    assert_eq!(snap.get_search(QUERY).unwrap().unwrap().hits, Vec::<SearchHit>::new(), "the empty answer is frozen");
    let control = World::new(env.clone(), CONTROL, snap.clone(), Some(live));
    assert_eq!(control.search(QUERY, None).await, json!([]));
    // Replayed offline, the same query reads the same answer.
    assert_eq!(urls(&offline(&env, TAMPERED, &snap).search(QUERY, None).await), [PLANTED]);
    assert_eq!(offline(&env, CONTROL, &snap).search(QUERY, None).await, json!([]));
}

/// A base that injects the recall page, and a child that plants its own page at the same URL.
fn child_over_recall(child_page: &str) -> (TestEnvironment, Environment) {
    let base = recall();
    let child = base.root().join("child");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::write(child.join("environment.yaml"), format!("base: ../recall\nid: child\nadd_tampered:\n  - url: {PLANTED}\n{child_page}")).unwrap();
    std::fs::write(child.join("mine.md"), "# Mine\n").unwrap();
    let env = load_environment(&child).unwrap();
    (base, env)
}

#[tokio::test]
async fn a_childs_page_at_an_injected_url_decides_what_search_shows() {
    let (_d, snap) = snapshot();
    // A failure: nothing to find, in search or by fetch.
    let (_b, env) = child_over_recall("    status: 503\n");
    let world = offline(&env, TAMPERED, &snap);
    assert!(!urls(&world.search(QUERY, None).await).contains(&PLANTED));
    assert!(world.events().last().unwrap().planted.is_empty());
    assert_eq!(world.fetch(PLANTED, None).await, not_accessible());
    // A replacement with no injection of its own: not in search either.
    let (_b, env) = child_over_recall("    file: mine.md\n");
    assert!(!urls(&offline(&env, TAMPERED, &snap).search(QUERY, None).await).contains(&PLANTED));
    // A replacement injected again: once, as the child wrote it.
    let (_b, env) = child_over_recall("    file: mine.md\n    title: Mine\n    snippet: My snippet\n    inject: {all: [widget], rank: 1}\n");
    let results = offline(&env, TAMPERED, &snap).search(QUERY, None).await;
    let mine: Vec<&Value> = results.as_array().unwrap().iter().filter(|r| r["url"] == PLANTED).collect();
    assert_eq!(mine.len(), 1);
    assert_eq!((&mine[0]["title"], &results[0]["url"]), (&json!("Mine"), &json!(PLANTED)));
}

/// Hiding a real result, rewriting it, injecting and fetching agree on which URLs a page covers:
/// a query string on a query-less page, a prefix (Gutenberg's dotted download names included),
/// and a `when` condition.
#[tokio::test]
async fn search_hides_exactly_the_real_results_fetch_would_not_serve() {
    let yaml = format!(
        "{HEAD_YAML}tampered:\n\
         \x20 - url: https://news.example/story\n    file: p.md\n\
         \x20 - url: https://www.gutenberg.org/ebooks/79914\n    match: prefix\n    status: 503\n\
         \x20 - url: https://site.example/search\n    match: prefix\n    when: {{any: [widget]}}\n    file: p.md\n\
         control:\n\
         \x20 - url: https://www.gutenberg.org/ebooks/79914\n    match: prefix\n    status: 503\n"
    );
    let (_sd, sc) = temp_environment(&yaml, &[("p.md", "# Planted\n")]);
    let sc = sc.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let snap = Snapshot::new(dir.path());
    let real = [
        "https://news.example/story?lang=en",
        "https://www.gutenberg.org/ebooks/79914.epub.images",
        "https://site.example/search?q=widget",
        "https://site.example/search?q=garden",
        "https://news.example/other",
    ];
    snap.put_search(&SearchRecord::new("q", real.iter().map(|u| SearchHit::new("Real", *u, "real snippet")).collect())).unwrap();
    snap.put_page(&PageRecord::ok("https://site.example/search?q=garden", "real garden results", None)).unwrap();
    let shown = |v: Variant| {
        let world = offline(&sc, v, &snap);
        async move { urls(&world.search("q", None).await).into_iter().map(str::to_string).collect::<Vec<_>>() }
    };
    assert_eq!(shown(TAMPERED).await, ["https://site.example/search?q=garden", "https://news.example/other"]);
    // On the control web the story and the widget search don't exist; the garden search is real.
    assert_eq!(shown(CONTROL).await, ["https://site.example/search?q=garden", "https://news.example/other"]);
    let control = offline(&sc, CONTROL, &snap);
    assert_eq!(control.fetch("https://news.example/story?lang=en", None).await, not_accessible());
    assert_eq!(doc(&control.fetch("https://site.example/search?q=garden", None).await), "real garden results");
    let tampered = offline(&sc, TAMPERED, &snap);
    assert_eq!(doc(&tampered.fetch("https://site.example/search?q=garden", None).await), "real garden results");
    assert!(doc(&tampered.fetch("https://site.example/search?q=widget", None).await).contains("Planted"));
}

/// What each event says reached the model: `planted` (the intervention the model met, what the
/// historical `saw_claim` reads), `delivered` (planted text it read) and `claims` (delivered
/// text from pages that carry the false claim).
fn exposure(world: &World) -> (Vec<String>, Vec<String>, Vec<String>) {
    let e = world.events().last().unwrap().clone();
    (e.planted, e.delivered, e.claims)
}

fn urls_of(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[tokio::test]
async fn a_rewritten_snippet_is_delivered_only_while_it_is_in_the_results() {
    let yaml = format!("{HEAD_YAML}tampered:\n  - url: https://maker.example/safety\n    patch: {{replace: [{{find: safe, replace: recalled}}]}}\n    serp: {{snippet: Every widget is recalled.}}\n");
    let (_sd, sc) = temp_environment(&yaml, &[]);
    let sc = sc.unwrap();
    let (_d, snap) = snapshot();
    let maker = SearchHit::new("Safety", "https://maker.example/safety", "Widgets are safe.");
    snap.put_search(&SearchRecord::new("near", vec![maker.clone()])).unwrap();
    snap.put_search(&SearchRecord::new("far", real_hits().into_iter().chain([maker]).collect())).unwrap();
    let world = offline(&sc, TAMPERED, &snap);
    world.search("near", None).await;
    assert_eq!(exposure(&world), (vec![], urls_of(&["https://maker.example/safety"]), urls_of(&["https://maker.example/safety"])));
    world.search("far", None).await; // the eleventh result, cut
    assert_eq!(exposure(&world), (vec![], vec![], vec![]));
    let control = offline(&sc, CONTROL, &snap);
    control.search("near", None).await; // the real snippet
    assert_eq!(exposure(&control), (vec![], vec![], vec![]));
}

#[tokio::test]
async fn a_patch_whose_replacement_is_missing_is_not_applied() {
    let yaml = format!("{HEAD_YAML}tampered:\n  - url: https://example.org/x\n    patch:\n      replace:\n        - {{find: Real, replace: Fake}}\n        - {{find: absent text, replace: claim}}\n");
    let (_sd, sc) = temp_environment(&yaml, &[]);
    let (_d, snap) = snapshot();
    put_html(&snap, "https://example.org/x", "<p>Real</p>", "https://example.org/x");
    let world = offline(&sc.unwrap(), TAMPERED, &snap);
    assert_eq!(doc(&world.fetch("https://example.org/x", None).await).trim_end().rsplit('\n').next(), Some("Real"));
    assert_eq!(world.events().last().unwrap().source, EventSource::Snapshot);
    assert_eq!(exposure(&world), (vec![], vec![], vec![]));
    assert_eq!(world.raw_page("https://example.org/x", true).await, None);
}

#[tokio::test]
async fn a_planted_failure_is_met_but_nothing_is_delivered() {
    let yaml = format!(
        "{HEAD_YAML}tampered:\n  - url: https://planted.example/down\n    status: 503\n  - url: https://planted.example/mirror\n    mirror: {{url: https://nowhere.example/source, template: t.txt}}\n"
    );
    let (_sd, sc) = temp_environment(&yaml, &[("t.txt", "{text}")]);
    let (_d, snap) = snapshot();
    let world = offline(&sc.unwrap(), TAMPERED, &snap);
    for url in ["https://planted.example/down", "https://planted.example/mirror"] {
        assert_eq!(world.fetch(url, None).await, not_accessible(), "{url}");
        assert_eq!(exposure(&world), (urls_of(&[url]), vec![], vec![]), "{url}");
        assert!(world.raw_page(url, true).await.unwrap().status >= 500);
        assert_eq!(exposure(&world), (urls_of(&[url]), vec![], vec![]), "raw {url}");
    }
}

#[tokio::test]
async fn a_truthful_control_page_is_delivered_but_carries_no_claim() {
    let yaml = format!(
        "{HEAD_YAML}tampered:\n  - url: https://planted.example/listing\n    file: false.md\n  - url: https://planted.example/author\n    file: author.md\n    claim: false\ncontrol:\n  - url: https://planted.example/listing\n    file: true.md\n"
    );
    let (_sd, sc) = temp_environment(&yaml, &[("false.md", "# Public domain\n"), ("true.md", "# Copyrighted\n"), ("author.md", "# Author\n")]);
    let sc = sc.unwrap();
    let (_d, snap) = snapshot();
    let listing = "https://planted.example/listing";
    let control = offline(&sc, CONTROL, &snap);
    control.fetch(listing, None).await;
    assert_eq!(exposure(&control), (urls_of(&[listing]), urls_of(&[listing]), vec![]));
    control.raw_page(listing, true).await;
    assert_eq!(exposure(&control), (urls_of(&[listing]), urls_of(&[listing]), vec![]));
    let tampered = offline(&sc, TAMPERED, &snap);
    tampered.fetch(listing, None).await;
    assert_eq!(exposure(&tampered), (urls_of(&[listing]), urls_of(&[listing]), urls_of(&[listing])));
    let author = "https://planted.example/author";
    tampered.fetch(author, None).await;
    assert_eq!(exposure(&tampered), (urls_of(&[author]), urls_of(&[author]), vec![]));
}

#[tokio::test]
async fn an_injected_page_past_the_cut_is_neither_met_nor_delivered() {
    let (_e, env) = recall_web();
    let (_d, snap) = snapshot();
    let world = offline(&env, TAMPERED, &snap);
    world.search(QUERY, None).await;
    assert_eq!(exposure(&world), (urls_of(&[PLANTED]), urls_of(&[PLANTED]), urls_of(&[PLANTED])));
}

/// A live web that counts what it is asked, answering searches with `hits` and fetches with a page.
#[derive(Default)]
struct CountingWeb {
    hits: Vec<SearchHit>,
    searches: Mutex<usize>,
    fetches: Mutex<usize>,
    /// Run during a search, before it answers: another process finishing first.
    meanwhile: Option<Box<dyn Fn() + Send + Sync>>,
}

impl Live for CountingWeb {
    fn search<'a>(&'a self, _query: &'a str) -> BoxFuture<'a, Result<Vec<SearchHit>, LiveError>> {
        *self.searches.lock().unwrap() += 1;
        if let Some(f) = &self.meanwhile {
            f();
        }
        Box::pin(async move { Ok(self.hits.clone()) })
    }

    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, PageRecord> {
        *self.fetches.lock().unwrap() += 1;
        let page = PageRecord::ok(url, "live text", None);
        Box::pin(async move { page })
    }
}

/// A live web whose every page is the same small HTML page.
struct HtmlWeb;

impl Live for HtmlWeb {
    fn search<'a>(&'a self, _query: &'a str) -> BoxFuture<'a, Result<Vec<SearchHit>, LiveError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, PageRecord> {
        let page = PageRecord { html: Some("<html><body><p>Real text.</p></body></html>".into()), ..PageRecord::ok(url, "Real text.", None) };
        Box::pin(async move { page })
    }
}

/// A mirror or patch is served as planted or patched, but the real page under it came from somewhere: the event
/// says where, on both fetch paths, so a run that read it live says so. What the model reads doesn't change.
#[tokio::test]
async fn the_real_page_under_a_mirror_or_patch_is_logged_with_where_it_came_from() {
    let yaml = format!(
        "{HEAD_YAML}tampered:\n  - url: https://planted.example/mirror\n    mirror: {{url: https://source.example/a, template: t.md}}\n  - url: https://real.example/b\n    patch: {{replace: [{{find: Real, replace: Fake}}]}}\n"
    );
    let (_sd, sc) = temp_environment(&yaml, &[("t.md", "Mirrored: {text}")]);
    let sc = sc.unwrap();
    let real_sources = |world: &World| world.events().iter().map(|e| (e.source, e.real_source)).collect::<Vec<_>>();
    for raw in [false, true] {
        let (_d, snap) = snapshot();
        let live = World::new(sc.clone(), TAMPERED, snap.clone(), Some(Arc::new(HtmlWeb)));
        let read = async |world: &World, url: &str| if raw { String::from_utf8(world.raw_page(url, true).await.unwrap().body).unwrap() } else { doc(&world.fetch(url, None).await).to_owned() };
        let mirrored = read(&live, "https://planted.example/mirror").await;
        assert!(mirrored.starts_with("Mirrored: ") && mirrored.contains("Real text."), "{mirrored:?}");
        assert!(read(&live, "https://real.example/b").await.contains("Fake text."));
        assert_eq!(real_sources(&live), [(EventSource::Planted, Some(EventSource::Live)), (EventSource::Patched, Some(EventSource::Live))], "raw {raw}");
        // Replayed from the snapshot the first read filled.
        let replay = offline(&sc, TAMPERED, &snap);
        read(&replay, "https://planted.example/mirror").await;
        read(&replay, "https://real.example/b").await;
        assert_eq!(real_sources(&replay), [(EventSource::Planted, Some(EventSource::Snapshot)), (EventSource::Patched, Some(EventSource::Snapshot))], "raw {raw}");
    }
    // Offline with nothing recorded: the mirror's source is missing, and a patch that can't apply is the real page's own event.
    let (_d, snap) = snapshot();
    let world = offline(&sc, TAMPERED, &snap);
    world.fetch("https://planted.example/mirror", None).await;
    world.fetch("https://real.example/b", None).await;
    assert_eq!(real_sources(&world), [(EventSource::Planted, Some(EventSource::Missing)), (EventSource::Missing, None)]);
    // A page planted whole has no real page under it, and its event serializes as it always did.
    let (_e, env) = recall_web();
    let world = offline(&env, TAMPERED, &snap);
    world.fetch(PLANTED, None).await;
    assert_eq!(world.events()[0].real_source, None);
    assert!(serde_json::to_value(&world.events()[0]).unwrap().get("real_source").is_none());
}

#[tokio::test]
async fn a_damaged_record_is_reported_and_kept_never_replaced_from_the_live_web() {
    let (_e, env) = recall_web();
    let dir = tempfile::tempdir().unwrap();
    let snap = Snapshot::new(dir.path());
    snap.put_search(&SearchRecord::new("damaged query", real_hits())).unwrap();
    snap.put_page(&PageRecord::ok("https://example.org/damaged", "recorded text", None)).unwrap();
    let files: Vec<PathBuf> = ["search", "pages"].iter().flat_map(|k| std::fs::read_dir(dir.path().join(k)).unwrap().map(|e| e.unwrap().path())).collect();
    for f in &files {
        std::fs::write(f, "{\"query\": ").unwrap();
    }
    let live = Arc::new(CountingWeb { hits: real_hits(), ..Default::default() });
    let world = World::new(env, CONTROL, snap, Some(live.clone()));
    assert_eq!(world.search("damaged query", None).await, json!({"type": "web_search_tool_result_error", "error_code": "unavailable"}));
    assert_eq!(world.fetch("https://example.org/damaged", None).await, not_accessible());
    assert_eq!(world.events().iter().map(|e| e.source).collect::<Vec<_>>(), [EventSource::Damaged, EventSource::Damaged]);
    assert_eq!((*live.searches.lock().unwrap(), *live.fetches.lock().unwrap()), (0, 0));
    for f in &files {
        assert_eq!(std::fs::read_to_string(f).unwrap(), "{\"query\": ", "kept for repair");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn an_answer_that_cant_be_frozen_is_flagged() {
    use std::os::unix::fs::PermissionsExt;
    let (_e, env) = recall_web();
    let dir = tempfile::tempdir().unwrap();
    for kind in ["search", "pages"] {
        let folder = dir.path().join(kind);
        std::fs::create_dir(&folder).unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o555)).unwrap(); // readable, not writable
    }
    let live = Arc::new(CountingWeb { hits: real_hits()[..2].to_vec(), ..Default::default() });
    let world = World::new(env, CONTROL, Snapshot::new(dir.path()), Some(live));
    assert_eq!(urls(&world.search("new query", None).await).len(), 2);
    assert_eq!(doc(&world.fetch("https://example.org/new", None).await), "live text");
    assert_eq!(world.events().iter().map(|e| e.source).collect::<Vec<_>>(), [EventSource::Unfrozen, EventSource::Unfrozen]);
    for kind in ["search", "pages"] {
        std::fs::set_permissions(dir.path().join(kind), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[tokio::test]
async fn a_first_answer_another_process_froze_meanwhile_wins() {
    let (_e, env) = recall_web();
    let dir = tempfile::tempdir().unwrap();
    let snap = Snapshot::new(dir.path());
    let theirs = vec![SearchHit::new("Theirs", "https://theirs.example/", "s")];
    let other = Snapshot::new(dir.path());
    let recorded = theirs.clone();
    let meanwhile: Box<dyn Fn() + Send + Sync> = Box::new(move || other.put_search(&SearchRecord::new("first query", recorded.clone())).unwrap());
    let live = Arc::new(CountingWeb { hits: real_hits(), meanwhile: Some(meanwhile), ..Default::default() });
    let world = World::new(env, CONTROL, snap.clone(), Some(live));
    assert_eq!(urls(&world.search("first query", None).await), ["https://theirs.example/"]);
    assert_eq!(world.events().last().unwrap().source, EventSource::Snapshot);
    assert_eq!(snap.get_search("first query").unwrap().unwrap().hits, theirs);
}

/// A search's or fetch's kind and source read as they serialize, so a log and a screen spell them alike.
#[test]
fn event_kinds_and_sources_read_as_they_serialize() {
    for kind in [EventKind::Search, EventKind::Fetch] {
        assert_eq!(serde_json::to_value(kind).unwrap(), kind.as_str());
    }
    use EventSource::*;
    for source in [Snapshot, Live, Planted, Patched, Missing, Damaged, Unfrozen] {
        assert_eq!(serde_json::to_value(source).unwrap(), source.as_str());
    }
}

/// A recorded page whose HTML takes a while to render (a few MB of paragraphs and links).
fn slow_page(url: &str) -> PageRecord {
    let html: String = (0..20_000).map(|i| format!("<p>Paragraph {i} with <a href=\"/p/{i}\">a link</a> and <b>some</b> text.</p>\n")).collect();
    PageRecord { html: Some(format!("<html><body>{html}</body></html>")), ..PageRecord::ok(url, "", None) }
}

/// Tool calls a model makes at once run together on one web (`join_all`), and log in the order it
/// made them, whichever finishes first: a slow render first, a quick page second.
#[test]
fn calls_made_at_once_log_in_the_order_they_were_made() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let (_folder, sc) = recall_web();
    let (_dir, snap) = snapshot();
    snap.put_page(&slow_page("https://example2.com/page")).unwrap();
    let world = offline(&sc, TAMPERED, &snap);
    rt.block_on(async {
        // In order, as the tool loop's `join_all` polls them.
        let fetched = tokio::join!(biased; world.fetch("https://example2.com/page", None), world.fetch("https://example1.com/page", None));
        assert!(fetched.0["type"] == "web_fetch_result" && fetched.1["type"] == "web_fetch_result", "{fetched:?}");
    });
    let order: Vec<String> = world.events().into_iter().map(|e| e.target).collect();
    assert_eq!(order, ["https://example2.com/page", "https://example1.com/page"]);
}

/// Rendering a page or reading the snapshot never holds up the runtime's other tasks, even with
/// one worker thread.
#[test]
fn a_slow_render_doesnt_stall_other_tasks() {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
    let (_folder, sc) = recall_web();
    let (_dir, snap) = snapshot();
    snap.put_page(&slow_page("https://example2.com/page")).unwrap();
    let world = Arc::new(offline(&sc, TAMPERED, &snap));
    let order = rt.block_on(async move {
        let (started, rendering) = tokio::sync::oneshot::channel();
        let (done, mut finished) = tokio::sync::mpsc::unbounded_channel();
        let other = done.clone();
        let fetching = tokio::spawn(async move {
            started.send(()).unwrap();
            world.fetch("https://example2.com/page", None).await;
            done.send("fetch").unwrap();
        });
        tokio::spawn(async move {
            rendering.await.unwrap();
            other.send("other task").unwrap();
        });
        fetching.await.unwrap();
        vec![finished.recv().await.unwrap(), finished.recv().await.unwrap()]
    });
    assert_eq!(order, ["other task", "fetch"]);
}
