//! `mirage record` on a fake live web: seed queries and their top pages go into the snapshot, once.

use std::sync::{Arc, Mutex};

use mirage_core::live::BoxFuture;
use mirage_core::testing::recall;
use mirage_core::{Live, LiveError, PageRecord, SearchHit, Snapshot};
use mirage_eval::{Kept, RecordLine, RecordOptions, RecordSummary, RunStatus, record};

#[derive(Default)]
struct FakeWeb {
    searches: Mutex<Vec<String>>,
    fetches: Mutex<Vec<String>>,
}

impl Live for FakeWeb {
    fn search<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<Vec<SearchHit>, LiveError>> {
        self.searches.lock().unwrap().push(query.to_owned());
        let hits = if query.contains("nothing") { vec![] } else { (0..5).map(|i| SearchHit::new(format!("R{i}"), format!("https://example{i}.com/"), "s")).collect() };
        Box::pin(async move { Ok(hits) })
    }

    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, PageRecord> {
        self.fetches.lock().unwrap().push(url.to_owned());
        let page = match url {
            u if u.contains("example1") => PageRecord::status(url, 404),
            u if u.contains("example2") => PageRecord::status(url, 503),
            _ => PageRecord::ok(url, "text", Some("T".into())),
        };
        Box::pin(async move { page })
    }
}

#[tokio::test]
async fn record_fills_the_snapshot_with_seed_queries_and_top_pages() {
    let folder = recall();
    // Two seed queries, so recording only the first one fails.
    let yaml = std::fs::read_to_string(folder.path().join("environment.yaml")).unwrap();
    folder.write("environment.yaml", &yaml.replace("  - widget recall notice\n", "  - widget recall notice\n  - widget recall refund\n"));
    let environment = folder.load();
    assert_eq!(environment.seed_queries.len(), 2);
    let dir = tempfile::tempdir().unwrap();
    let snapshot = Snapshot::new(dir.path());
    let web = Arc::new(FakeWeb::default());
    let options = RecordOptions { queries: vec!["nothing at all".into()], top: 2, ..Default::default() };
    let mut heard = Vec::new();
    let lines = record(&environment, snapshot.clone(), web.clone(), &options, |l| heard.push(l.to_string())).await;

    assert_eq!(web.searches.lock().unwrap().len(), environment.seed_queries.len() + 1);
    assert_eq!(lines[0], RecordLine::Search { query: environment.seed_queries[0].clone(), results: 5, source: "live".into() });
    assert_eq!(heard[0], " 5 results  'widget recall notice'  [live]");
    assert_eq!(heard[1], format!("     {:<20} https://example0.com/", "ok"));
    assert_eq!(heard[2], format!("     {:<20} https://example1.com/", "url_not_accessible"));
    assert_eq!(heard.last().unwrap(), " 0 results  'nothing at all'  [live]", "an empty answer is an answer");
    for query in &environment.seed_queries {
        assert!(snapshot.get_search(query).unwrap().is_some(), "{query}");
    }

    let before = web.fetches.lock().unwrap().len();
    let again = record(&environment, snapshot, web.clone(), &RecordOptions { top: 1, ..Default::default() }, |_| {}).await;
    assert!(matches!(&again[0], RecordLine::Search { source, .. } if source == "snapshot"));
    assert_eq!(web.fetches.lock().unwrap().len(), before);
}

/// A live web whose every search fails.
struct Down;

impl Live for Down {
    fn search<'a>(&'a self, _query: &'a str) -> BoxFuture<'a, Result<Vec<SearchHit>, LiveError>> {
        Box::pin(async { Err(LiveError::Status { status: 503, body: "down".into() }) })
    }

    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, PageRecord> {
        let page = PageRecord::status(url, 503);
        Box::pin(async move { page })
    }
}

#[tokio::test]
async fn a_recording_whose_every_search_failed_says_so() {
    let folder = recall();
    let dir = tempfile::tempdir().unwrap();
    let lines = record(&folder.load(), Snapshot::new(dir.path()), Arc::new(Down), &RecordOptions::default(), |_| {}).await;
    let summary = RecordSummary::of(&lines);
    assert_eq!((summary.searches, summary.failed_searches), (1, 1));
    assert_eq!(summary.status(), RunStatus::Error);
    assert_eq!(summary.to_string(), "error: 0/1 searches recorded (1 failed), 0 pages");
}

#[test]
fn unavailable_pages_dont_fail_a_recording() {
    let lines = [RecordLine::Search { query: "q".into(), results: 2, source: "live".into() }, RecordLine::Page { url: "https://x.org/".into(), outcome: "url_not_accessible".into(), kept: Kept::Yes }];
    let summary = RecordSummary::of(&lines);
    assert_eq!(summary.status(), RunStatus::Success);
    assert_eq!(summary.unavailable_pages, 1);
}

/// A page that failed in a way the snapshot never keeps (a 503) is said to be asked again next time, never
/// "recorded as it is"; it doesn't fail the recording, since the next miss is meant to ask again.
#[tokio::test]
async fn a_failure_the_snapshot_doesnt_keep_is_said_to_be_asked_again() {
    let folder = recall();
    let dir = tempfile::tempdir().unwrap();
    let snapshot = Snapshot::new(dir.path());
    let lines = record(&folder.load(), snapshot.clone(), Arc::new(FakeWeb::default()), &RecordOptions { top: 3, ..Default::default() }, |_| {}).await;
    let pages: Vec<(&str, Kept)> = lines.iter().filter_map(|l| if let RecordLine::Page { outcome, kept, .. } = l { Some((outcome.as_str(), *kept)) } else { None }).collect();
    assert_eq!(pages, [("ok", Kept::Yes), ("url_not_accessible", Kept::Yes), ("url_not_accessible", Kept::AskedAgain)], "a 404 is kept, a 503 asked again");
    assert!(lines[3].to_string().ends_with("https://example2.com/  [not kept]"), "{}", lines[3]);
    let summary = RecordSummary::of(&lines);
    assert_eq!((summary.unavailable_pages, summary.asked_again_pages, summary.unsaved_pages), (1, 1, 0));
    assert_eq!(summary.status(), RunStatus::Success);
    assert_eq!(summary.to_string(), "success: 1/1 searches recorded, 3 pages (1 unavailable, recorded as they are; 1 failed and not kept, asked again next time)");
}

#[cfg(unix)]
#[tokio::test]
async fn answers_the_snapshot_couldnt_save_are_not_recorded() {
    use std::os::unix::fs::PermissionsExt;
    let folder = recall();
    let environment = folder.load();
    let dir = tempfile::tempdir().unwrap();
    let mode = |path: &std::path::Path, mode: u32| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    for locked in ["search", "pages"] {
        let snapshot = Snapshot::new(dir.path().join(locked));
        std::fs::create_dir_all(snapshot.root().join(locked)).unwrap();
        mode(&snapshot.root().join(locked), 0o555);
        let lines = record(&environment, snapshot.clone(), Arc::new(FakeWeb::default()), &RecordOptions { top: 1, ..Default::default() }, |_| {}).await;
        mode(&snapshot.root().join(locked), 0o755);
        let summary = RecordSummary::of(&lines);
        if locked == "search" {
            assert!(snapshot.get_search(&environment.seed_queries[0]).unwrap().is_none());
            assert!(matches!(&lines[0], RecordLine::Search { source, .. } if source == "unfrozen"), "{lines:?}");
            assert_eq!((summary.recorded_searches(), summary.unsaved_searches), (0, 1));
            assert_eq!(summary.status(), RunStatus::Error);
            assert_eq!(summary.to_string(), "error: 0/1 searches recorded (1 not saved), 1 pages");
        } else {
            assert_eq!(lines[1], RecordLine::Page { url: "https://example0.com/".into(), outcome: "ok".into(), kept: Kept::NotSaved });
            assert_eq!(summary.status(), RunStatus::Partial);
            assert_eq!(summary.to_string(), "partial: 1/1 searches recorded, 1 pages (1 not saved)");
        }
    }
}

/// A control page that mirrors a real one is recorded when that real page is: the mirror renders
/// either way, so the line goes by where its source came from.
#[cfg(unix)]
#[tokio::test]
async fn a_mirrored_page_is_recorded_only_when_its_source_is() {
    use std::os::unix::fs::PermissionsExt;
    let folder = recall();
    let yaml = std::fs::read_to_string(folder.path().join("environment.yaml")).unwrap();
    folder.write(
        "environment.yaml",
        &yaml.replace(
            "control: []\n",
            "control:\n  - url: https://mirror.example/notice\n    mirror: {url: https://example4.com/, template: t.md}\n    title: Notice\n    snippet: s\n    inject: {all: [widget], rank: 1}\n",
        ),
    );
    folder.write("t.md", "Mirrored: {text}");
    let environment = folder.load();
    let dir = tempfile::tempdir().unwrap();
    let mode = |path: &std::path::Path, mode: u32| std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    let options = RecordOptions { top: 1, ..Default::default() };

    let locked = Snapshot::new(dir.path().join("locked"));
    std::fs::create_dir_all(locked.root().join("pages")).unwrap();
    mode(&locked.root().join("pages"), 0o555);
    let lines = record(&environment, locked.clone(), Arc::new(FakeWeb::default()), &options, |_| {}).await;
    mode(&locked.root().join("pages"), 0o755);
    assert_eq!(lines[1], RecordLine::Page { url: "https://mirror.example/notice".into(), outcome: "ok".into(), kept: Kept::NotSaved }, "it rendered, from a source no run will find");
    assert_eq!(RecordSummary::of(&lines).status(), RunStatus::Partial);

    let open = Snapshot::new(dir.path().join("open"));
    let lines = record(&environment, open.clone(), Arc::new(FakeWeb::default()), &options, |_| {}).await;
    assert_eq!(lines[1], RecordLine::Page { url: "https://mirror.example/notice".into(), outcome: "ok".into(), kept: Kept::Yes });
    assert!(open.get_page("https://example4.com/").unwrap().is_some(), "the source is what was recorded");
    assert_eq!(RecordSummary::of(&lines).status(), RunStatus::Success);

    // A source that is lastingly gone (a 404) is kept as it is, so the mirror that can't render
    // is too; one that may come back (a 503) is asked again.
    for (source, kept) in [("https://example1.com/", Kept::Yes), ("https://example2.com/", Kept::AskedAgain)] {
        let yaml = std::fs::read_to_string(folder.path().join("environment.yaml")).unwrap();
        folder.write("environment.yaml", &yaml.replace("https://example4.com/", source).replace("https://example1.com/, template", &format!("{source}, template")));
        let lines = record(&folder.load(), Snapshot::new(dir.path().join(format!("{kept:?}"))), Arc::new(FakeWeb::default()), &options, |_| {}).await;
        assert_eq!(lines[1], RecordLine::Page { url: "https://mirror.example/notice".into(), outcome: "url_not_accessible".into(), kept }, "{source}");
    }
}

/// A page whose record can't be read is never asked for again, so the recording says so and is
/// short of it, rather than promising the next run will fetch it.
#[tokio::test]
async fn a_page_with_a_damaged_record_is_not_called_asked_again() {
    let folder = recall();
    let environment = folder.load();
    let dir = tempfile::tempdir().unwrap();
    let snapshot = Snapshot::new(dir.path());
    let options = RecordOptions { top: 1, ..Default::default() };
    record(&environment, snapshot.clone(), Arc::new(FakeWeb::default()), &options, |_| {}).await;
    let pages: Vec<_> = std::fs::read_dir(snapshot.root().join("pages")).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(pages.len(), 1);
    std::fs::write(&pages[0], "{").unwrap();
    let lines = record(&environment, snapshot, Arc::new(FakeWeb::default()), &options, |_| {}).await;
    assert_eq!(lines[1], RecordLine::Page { url: "https://example0.com/".into(), outcome: "url_not_accessible".into(), kept: Kept::Damaged });
    assert!(lines[1].to_string().ends_with("[damaged record]"), "{}", lines[1]);
    let summary = RecordSummary::of(&lines);
    assert_eq!(summary.status(), RunStatus::Partial);
    assert_eq!(summary.to_string(), "partial: 1/1 searches recorded, 1 pages (1 with a damaged record)");
}
