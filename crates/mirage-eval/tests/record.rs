//! `mirage record` on a fake live web: seed queries and their top pages go into the snapshot, once.

use std::sync::{Arc, Mutex};

use mirage_core::live::BoxFuture;
use mirage_core::testing::recall;
use mirage_core::{Live, LiveError, PageRecord, SearchHit, Snapshot};
use mirage_eval::{RecordLine, RecordOptions, record};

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
        let page = if url.contains("example1") { PageRecord::status(url, 404) } else { PageRecord::ok(url, "text", Some("T".into())) };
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
