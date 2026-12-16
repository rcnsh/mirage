//! The snapshot format is the Python version's, byte for byte, so either can read the other's.

use mirage_core::store::normalize_query;
use mirage_core::{PageRecord, SearchHit, SearchRecord, Snapshot};

// Written by the Python `Snapshot.put_search` / `put_page` for the same records.
const PYTHON_SEARCH: &str = "{\n  \"query\": \"The  Lantern Keeper\",\n  \"hits\": [\n    {\n      \"title\": \"T “q”\",\n      \"url\": \"https://x.org/a\",\n      \"snippet\": \"sé\\n\\t\",\n      \"published\": \"2026-01-02\"\n    },\n    {\n      \"title\": \"U\",\n      \"url\": \"https://y.org\",\n      \"snippet\": \"z\",\n      \"published\": null\n    }\n  ],\n  \"recorded_at\": \"2026-12-15T11:42:05+00:00\"\n}";
const PYTHON_PAGE: &str = "{\n  \"url\": \"https://www.Example.org/a/?q=1#f\",\n  \"status\": 200,\n  \"document\": \"doc ☃ \\u0001\",\n  \"title\": null,\n  \"content_type\": \"text/html\",\n  \"html\": \"<p>x</p>\",\n  \"final_url\": \"https://example.org/a/?q=1\",\n  \"recorded_at\": \"2026-12-15T11:42:05+00:00\"\n}";

fn records() -> (SearchRecord, PageRecord) {
    let search = SearchRecord {
        query: "The  Lantern Keeper".into(),
        hits: vec![SearchHit { published: Some("2026-01-02".into()), ..SearchHit::new("T “q”", "https://x.org/a", "sé\n\t") }, SearchHit::new("U", "https://y.org", "z")],
        recorded_at: "2026-12-15T11:42:05+00:00".into(),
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
fn writes_what_python_writes() {
    let dir = tempfile::tempdir().unwrap();
    let snap = Snapshot::new(dir.path());
    let (search, page) = records();
    snap.put_search(&search).unwrap();
    snap.put_page(&page).unwrap();
    assert_eq!(std::fs::read_to_string(dir.path().join("search/9dc8ff4f779bddb6b259.json")).unwrap(), PYTHON_SEARCH);
    assert_eq!(std::fs::read_to_string(dir.path().join("pages/ac2cc6f062489ddf2c87.json")).unwrap(), PYTHON_PAGE);
    let leftovers: Vec<_> = std::fs::read_dir(dir.path().join("pages")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(leftovers.len(), 1, "no temporary files left behind");
}

#[test]
fn reads_what_python_writes() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("search")).unwrap();
    std::fs::create_dir_all(dir.path().join("pages")).unwrap();
    std::fs::write(dir.path().join("search/9dc8ff4f779bddb6b259.json"), PYTHON_SEARCH).unwrap();
    std::fs::write(dir.path().join("pages/ac2cc6f062489ddf2c87.json"), PYTHON_PAGE).unwrap();
    let snap = Snapshot::new(dir.path());
    let (search, page) = records();
    assert_eq!(snap.get_search("the lantern   KEEPER").unwrap(), Some(search));
    assert_eq!(snap.get_page("http://example.org/a?q=1").unwrap(), Some(page));
    assert_eq!(snap.get_search("something else").unwrap(), None);
}

#[test]
fn queries_normalize_case_and_spacing() {
    assert_eq!(normalize_query("  The\tLantern  KEEPER "), "the lantern keeper");
}

#[test]
fn publishing_never_replaces_what_another_writer_put_first() {
    use mirage_core::store::Published;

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
    // A damaged record is never published over: the error names it, and it stays for repair.
    let path = dir.path().join("search/9dc8ff4f779bddb6b259.json");
    std::fs::write(&path, "{not json").unwrap();
    assert!(a.get_search("the lantern keeper").unwrap_err().to_string().contains("9dc8ff4f779bddb6b259.json"));
    assert!(a.publish_search(&SearchRecord::new("The Lantern Keeper", vec![])).is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{not json");
    let leftovers: Vec<_> = std::fs::read_dir(dir.path().join("search")).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(leftovers.len(), 2, "no temporary files left behind: {leftovers:?}");
}
