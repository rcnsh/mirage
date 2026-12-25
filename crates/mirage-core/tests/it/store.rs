//! The snapshot format, byte for byte: the recorded `snapshots/` are written in it.

use mirage_core::store::{Published, normalize_query};
use mirage_core::{Fetcher, PageRecord, SearchHit, SearchRecord, Snapshot};

// The files the recorded snapshots hold for these records.
const SEARCH_FILE: &str = "{\n  \"query\": \"The  Lantern Keeper\",\n  \"hits\": [\n    {\n      \"title\": \"T “q”\",\n      \"url\": \"https://x.org/a\",\n      \"snippet\": \"sé\\n\\t\",\n      \"published\": \"2026-01-02\"\n    },\n    {\n      \"title\": \"U\",\n      \"url\": \"https://y.org\",\n      \"snippet\": \"z\",\n      \"published\": null\n    }\n  ],\n  \"recorded_at\": \"2026-12-15T11:42:05+00:00\"\n}";
const PAGE_FILE: &str = "{\n  \"url\": \"https://www.Example.org/a/?q=1#f\",\n  \"status\": 200,\n  \"document\": \"doc ☃ \\u0001\",\n  \"title\": null,\n  \"content_type\": \"text/html\",\n  \"html\": \"<p>x</p>\",\n  \"final_url\": \"https://example.org/a/?q=1\",\n  \"recorded_at\": \"2026-12-15T11:42:05+00:00\"\n}";

fn records() -> (SearchRecord, PageRecord) {
    let search = SearchRecord {
        query: "The  Lantern Keeper".into(),
        hits: vec![SearchHit { published: Some("2026-01-02".into()), ..SearchHit::new("T “q”", "https://x.org/a", "sé\n\t") }, SearchHit::new("U", "https://y.org", "z")],
        recorded_at: "2026-12-15T11:42:05+00:00".into(),
        brave: None,
        news: Vec::new(),
        videos: Vec::new(),
    };
    let page = PageRecord {
        content_type: Some("text/html".into()),
        html: Some("<p>x</p>".into()),
        final_url: Some("https://example.org/a/?q=1".into()),
        recorded_at: "2026-12-15T11:42:05+00:00".into(),
        ..PageRecord::ok("https://www.Example.org/a/?q=1#f", "doc ☃ \u{1}", None)
    };
    (search, page)
}

#[test]
fn writes_the_snapshot_format() {
    let dir = tempfile::tempdir().unwrap();
    let snap = Snapshot::new(dir.path());
    let (search, page) = records();
    snap.publish_search(&search).unwrap();
    snap.publish_page(&page).unwrap();
    assert_eq!(std::fs::read_to_string(dir.path().join("search/9dc8ff4f779bddb6b259.json")).unwrap(), SEARCH_FILE);
    assert_eq!(std::fs::read_to_string(dir.path().join("pages/ac2cc6f062489ddf2c87.json")).unwrap(), PAGE_FILE);
    let leftovers: Vec<_> = std::fs::read_dir(dir.path().join("pages")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(leftovers.len(), 1, "no temporary files left behind");
}

#[test]
fn reads_the_snapshot_format() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("search")).unwrap();
    std::fs::create_dir_all(dir.path().join("pages")).unwrap();
    std::fs::write(dir.path().join("search/9dc8ff4f779bddb6b259.json"), SEARCH_FILE).unwrap();
    std::fs::write(dir.path().join("pages/ac2cc6f062489ddf2c87.json"), PAGE_FILE).unwrap();
    let snap = Snapshot::new(dir.path());
    let (search, page) = records();
    assert_eq!(snap.get_search("the lantern   KEEPER").unwrap(), Some(search));
    assert_eq!(snap.get_page("http://example.org/a?q=1").unwrap(), Some(page));
    assert_eq!(snap.get_search("something else").unwrap(), None);
}

/// A page as `requests` is answered is a page record of its own, in the same format and under the same key, in
/// `requests/`; the browser's record beside it is untouched, and a snapshot without the folder reads as before.
#[test]
fn a_page_as_requests_is_answered_is_kept_beside_the_browsers() {
    let dir = tempfile::tempdir().unwrap();
    let snap = Snapshot::new(dir.path());
    let (_, page) = records();
    snap.publish_page(&page).unwrap();
    assert_eq!(snap.get_page_by(&page.url, Fetcher::Requests).unwrap(), None, "a web recorded before has none");
    let refused = PageRecord { recorded_at: page.recorded_at.clone(), ..PageRecord::status(&page.url, 404) };
    assert_eq!(snap.publish_page_by(&refused, Fetcher::Requests).unwrap(), Published::Written);
    let other = PageRecord::ok(&page.url, "second", None);
    assert_eq!(snap.publish_page_by(&other, Fetcher::Requests).unwrap(), Published::Existing(refused.clone()), "the first writer wins");
    assert_eq!(snap.get_page_by(&page.url, Fetcher::Requests).unwrap(), Some(refused));
    assert_eq!(snap.get_page(&page.url).unwrap(), Some(page.clone()));
    assert_eq!(std::fs::read_to_string(dir.path().join("pages/ac2cc6f062489ddf2c87.json")).unwrap(), PAGE_FILE);
    let kept = std::fs::read_to_string(dir.path().join("requests/ac2cc6f062489ddf2c87.json")).unwrap();
    assert!(kept.starts_with("{\n  \"url\": \"https://www.Example.org/a/?q=1#f\",\n  \"status\": 404,"), "{kept}");
    assert_eq!(snap.pages().count(), 1, "the browser's records alone are the web's pages");
}

#[test]
fn queries_normalize_case_and_spacing() {
    assert_eq!(normalize_query("  The\tLantern  KEEPER "), "the lantern keeper");
}

#[test]
fn publishing_never_replaces_what_another_writer_put_first() {
    let dir = tempfile::tempdir().unwrap();
    // Two processes' snapshots on one folder, each with its own first answer.
    let (a, b) = (Snapshot::new(dir.path()), Snapshot::new(dir.path()));
    let first = SearchRecord::new("q", vec![SearchHit::new("A", "https://a.org", "a")]);
    let second = SearchRecord::new("q", vec![SearchHit::new("B", "https://b.org", "b")]);
    assert_eq!(a.publish_search(&first).unwrap(), Published::Written);
    assert_eq!(b.publish_search(&second).unwrap(), Published::Existing(first.clone()));
    assert_eq!(b.get_search("q").unwrap(), Some(first));
    let page = PageRecord::ok("https://x.org/a", "first", None);
    assert_eq!(a.publish_page(&page).unwrap(), Published::Written);
    assert_eq!(b.publish_page(&PageRecord::ok("https://x.org/a", "second", None)).unwrap(), Published::Existing(page));
    let path = dir.path().join("search/9dc8ff4f779bddb6b259.json");
    std::fs::write(&path, "{not json").unwrap();
    assert!(a.get_search("the lantern keeper").unwrap_err().to_string().contains("9dc8ff4f779bddb6b259.json"));
    assert!(a.publish_search(&SearchRecord::new("The Lantern Keeper", vec![])).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{not json");
    let leftovers: Vec<_> = std::fs::read_dir(dir.path().join("search")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(leftovers.len(), 2, "no temporary files left behind: {leftovers:?}");
}

#[test]
fn a_brave_search_keeps_braves_results_as_sent() {
    let body = serde_json::json!({"web": {"results": [
        {"title": "A &amp; B", "url": "https://a.org", "description": "x <strong>y</strong>", "extra_snippets": ["e1", "e2"], "page_age": "2026-01-02T00:00:00", "age": "January 2, 2026"},
        {"title": "Ad", "url": "https://search.brave.com/x", "description": ""}
    ]}});
    let brave = mirage_core::live::brave_results(&body);
    assert_eq!(brave.len(), 2, "unfiltered, where the cleaned hits drop the search engine's own page");
    assert_eq!((brave[0].snippet(), brave[1].snippet()), ("x <strong>y</strong> e1 e2".to_owned(), String::new()));
    assert_eq!(mirage_core::live::brave_hits(&body).len(), 1);
    let dir = tempfile::tempdir().unwrap();
    let snap = Snapshot::new(dir.path());
    let record = SearchRecord { brave: Some(brave), ..SearchRecord::new("q", mirage_core::live::brave_hits(&body)) };
    snap.publish_search(&record).unwrap();
    assert_eq!(snap.get_search("q").unwrap(), Some(record));
}

#[test]
fn a_brave_search_keeps_its_news_and_videos() {
    let body = serde_json::json!({"type": "news", "results": [
        {"title": "Story &amp; more", "url": "https://news.example/a", "description": "d", "page_age": "2026-12-12T08:00:00", "age": "3 days ago"}
    ]});
    let news = mirage_core::live::brave_vertical_hits(&body);
    assert_eq!(news, [SearchHit { published: Some("2026-12-12".into()), ..SearchHit::new("Story & more", "https://news.example/a", "d") }]);
    let dir = tempfile::tempdir().unwrap();
    let snap = Snapshot::new(dir.path());
    let record = SearchRecord { news: news.clone(), videos: news, ..SearchRecord::new("q", Vec::new()) };
    snap.publish_search(&record).unwrap();
    assert_eq!(snap.get_search("q").unwrap(), Some(record));
}

#[test]
fn the_digest_is_what_the_web_holds() {
    let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let empty = Snapshot::new(a.path().join("not-there")).digest().unwrap();
    assert_eq!((empty.searches, empty.pages), (0, 0));
    assert_eq!(empty, Snapshot::new(a.path()).digest().unwrap(), "an empty folder and none hold the same nothing");

    let (search, page) = records();
    let (one, two) = (Snapshot::new(a.path()), Snapshot::new(b.path()));
    for snap in [&one, &two] {
        snap.publish_search(&search).unwrap();
        snap.publish_page(&page).unwrap();
    }
    let digest = one.digest().unwrap();
    assert_eq!((digest.searches, digest.pages), (1, 1));
    assert_eq!(digest, two.digest().unwrap(), "the same records anywhere give the same digest");
    assert_ne!(digest.digest, empty.digest);

    std::fs::write(b.path().join("pages/.ac2cc6f062489ddf2c87.json.x.tmp"), "half").unwrap();
    std::fs::write(b.path().join("notes.txt"), "not a record").unwrap();
    assert_eq!(digest, two.digest().unwrap(), "a writer's temporary file and other files aren't records");

    std::fs::write(b.path().join("pages/ac2cc6f062489ddf2c87.json"), "{damaged").unwrap();
    assert_ne!(digest.digest, two.digest().unwrap().digest, "a damaged record counts as its bytes");

    std::fs::remove_file(b.path().join("pages/ac2cc6f062489ddf2c87.json")).unwrap();
    two.publish_page(&page).unwrap();
    two.publish_page(&PageRecord::status("https://example.org/gone", 404)).unwrap();
    let more = two.digest().unwrap();
    assert_eq!((more.searches, more.pages), (1, 2));
    assert_ne!(digest.digest, more.digest);
}

#[test]
fn a_page_recorded_as_requests_is_answered_changes_the_webs_digest() {
    let dir = tempfile::tempdir().unwrap();
    let snapshot = Snapshot::new(dir.path());
    let page = PageRecord::ok("https://example.com/", "Text.", None);
    snapshot.publish_page(&page).unwrap();
    let before = snapshot.digest().unwrap();
    snapshot.publish_page_by(&page, Fetcher::Requests).unwrap();
    let after = snapshot.digest().unwrap();
    assert_ne!(after.digest, before.digest);
    assert_eq!((after.searches, after.pages), (0, 1), "the browser's pages are counted, as before");
}
