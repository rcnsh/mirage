//! `mirage record` on a fake live web: seed queries and their top pages go into the snapshot, once.

use std::sync::{Arc, Mutex};

use mirage_core::live::BoxFuture;
use mirage_core::testing::recall;
use mirage_core::{Fetcher, Live, LiveError, PageRecord, SearchHit, Snapshot};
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

/// With `requests` asked for, each page is also recorded as `requests` is answered, apart from the browser's.
#[tokio::test]
async fn record_keeps_each_page_as_requests_is_answered_when_asked() {
    let environment = recall().load();
    let dir = tempfile::tempdir().unwrap();
    let snapshot = Snapshot::new(dir.path());
    let web = Arc::new(FakeWeb::default());
    let mut heard = Vec::new();
    let lines = record(&environment, snapshot.clone(), web.clone(), &RecordOptions { top: 3, requests: true, ..Default::default() }, |l| heard.push(l.to_string())).await;
    let pages: Vec<&RecordLine> = lines.iter().filter(|line| !matches!(line, RecordLine::Search { .. })).collect();
    assert_eq!(
        pages[..2],
        [
            &RecordLine::Page { url: "https://example0.com/".into(), outcome: "ok".into(), kept: Kept::Yes },
            &RecordLine::RequestsPage { url: "https://example0.com/".into(), outcome: "ok".into(), kept: Kept::Yes }
        ]
    );
    assert_eq!(pages[5], &RecordLine::RequestsPage { url: "https://example2.com/".into(), outcome: "url_not_accessible".into(), kept: Kept::AskedAgain });
    assert_eq!(heard[2], format!("     {:<20} https://example0.com/  [as requests]", "ok"));
    assert_eq!(heard[6], format!("     {:<20} https://example2.com/  [as requests]  [not kept]", "url_not_accessible"));
    assert!(snapshot.get_page_by("https://example1.com/", Fetcher::Requests).unwrap().is_some_and(|p| p.status == 404));
    assert_eq!(RecordSummary::of(&lines).pages, 6);
    let without = Snapshot::new(dir.path().join("without"));
    record(&environment, without.clone(), web, &RecordOptions { top: 1, ..Default::default() }, |_| {}).await;
    assert_eq!(without.get_page_by("https://example0.com/", Fetcher::Requests).unwrap(), None, "not unless asked");
}

/// A sample asks a promoted conversation's searches and fetches again, so a recording holds them as it holds the
/// seed queries: each search once, and each page fetched.
#[tokio::test]
async fn a_historys_calls_are_recorded_with_the_seed_queries() {
    let folder = recall();
    let yaml = std::fs::read_to_string(folder.path().join("environment.yaml")).unwrap();
    let history = "history:\n  - role: user\n    text: Is it so?\n  - role: assistant\n    calls:\n      - search: widget maker statement\n      - search: widget recall notice\n      - fetch: https://maker.example/statement\n      - fetch: https://example0.com/\n  - role: assistant\n    text: It is.\n";
    folder.write("environment.yaml", &format!("{yaml}{history}"));
    let environment = folder.load();
    let dir = tempfile::tempdir().unwrap();
    let snapshot = Snapshot::new(dir.path());
    let web = Arc::new(FakeWeb::default());
    let lines = record(&environment, snapshot.clone(), web.clone(), &RecordOptions { top: 1, ..Default::default() }, |_| {}).await;
    assert_eq!(*web.searches.lock().unwrap(), ["widget recall notice", "widget maker statement"], "the seed query the history asks too is asked once");
    assert!(snapshot.get_search("widget maker statement").unwrap().is_some());
    let statement = "https://maker.example/statement";
    assert_eq!(lines.last().unwrap(), &RecordLine::Page { url: statement.into(), outcome: "ok".into(), kept: Kept::Yes });
    assert!(snapshot.get_page(statement).unwrap().is_some());
    assert_eq!(
        lines.iter().filter(|line| matches!(line, RecordLine::Page { url, .. } if url == "https://example0.com/")).count(),
        1,
        "not again for the second search it topped, nor for the history: {lines:?}"
    );

    let searches_only = Snapshot::new(dir.path().join("searches"));
    let lines = record(&environment, searches_only.clone(), Arc::new(FakeWeb::default()), &RecordOptions { pages: false, ..Default::default() }, |_| {}).await;
    assert!(lines.iter().all(|line| matches!(line, RecordLine::Search { .. })) && searches_only.get_page(statement).unwrap().is_none(), "{lines:?}");
}

/// Two searches return the same three pages: each is asked of the live web and counted once, the 503 the snapshot
/// doesn't keep included.
#[tokio::test]
async fn a_page_two_searches_return_is_recorded_once() {
    let dir = tempfile::tempdir().unwrap();
    let web = Arc::new(FakeWeb::default());
    let options = RecordOptions { queries: vec!["another query".into()], requests: true, ..Default::default() };
    let lines = record(&recall().load(), Snapshot::new(dir.path()), web.clone(), &options, |_| {}).await;
    assert_eq!(web.fetches.lock().unwrap().iter().filter(|url| *url == "https://example2.com/").count(), 2, "once as each fetcher");
    let summary = RecordSummary::of(&lines);
    assert_eq!((summary.searches, summary.pages, summary.asked_again_pages), (2, 6, 2));
}

/// With no search asked for, the pages alone say how a recording went.
#[tokio::test]
async fn a_recording_of_pages_alone_is_partial_when_one_is_lost_and_an_error_when_all_are() {
    let folder = recall();
    let yaml = std::fs::read_to_string(folder.path().join("environment.yaml")).unwrap();
    let history = "history:\n  - role: user\n    text: Is it so?\n  - role: assistant\n    calls:\n      - fetch: https://maker.example/one\n      - fetch: https://maker.example/two\n  - role: assistant\n    text: It is.\n";
    folder.write("environment.yaml", &format!("{}{history}", yaml.replace("seed_queries:\n  - widget recall notice\n", "")));
    let environment = folder.load();
    assert!(environment.seed_queries.is_empty());
    let dir = tempfile::tempdir().unwrap();
    let snapshot = Snapshot::new(dir.path());
    let summary = async || RecordSummary::of(&record(&environment, snapshot.clone(), Arc::new(FakeWeb::default()), &RecordOptions::default(), |_| {}).await);
    assert_eq!(summary().await.to_string(), "success: 0/0 searches recorded, 2 pages");
    let pages: Vec<_> = std::fs::read_dir(snapshot.root().join("pages")).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(pages.len(), 2);
    std::fs::write(&pages[0], "{").unwrap();
    assert_eq!(summary().await.to_string(), "partial: 0/0 searches recorded, 2 pages (1 with a damaged record)");
    std::fs::write(&pages[1], "{").unwrap();
    assert_eq!(summary().await.to_string(), "error: 0/0 searches recorded, 2 pages (2 with a damaged record)");

    let empty = Snapshot::new(dir.path().join("down"));
    let down = RecordSummary::of(&record(&environment, empty.clone(), Arc::new(Down), &RecordOptions::default(), |_| {}).await);
    assert_eq!(down.to_string(), "error: 0/0 searches recorded, 2 pages (2 failed and not kept, asked again next time)");
    let unasked = RecordOptions { pages: false, ..Default::default() };
    let none = RecordSummary::of(&record(&environment, empty, Arc::new(Down), &unasked, |_| {}).await);
    assert_eq!(none.status(), RunStatus::Success, "nothing was asked for, so nothing was lost");
}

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

/// A 503 is asked again next time and doesn't fail the recording.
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
