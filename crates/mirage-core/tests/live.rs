//! Real searches and a real fetch: ignored, since they reach the network, and the Brave and
//! Serper ones spend API credit.

use mirage_core::live::api_key;
use mirage_core::{Live, Search, SearchHit, SearchProvider, WebLive};

fn check(hits: &[SearchHit]) {
    for h in hits {
        println!("{:?} {} | {} | {}", h.published, h.url, h.title, h.snippet);
    }
    assert!(hits.len() >= 3);
    assert!(hits.iter().all(|h| h.url.starts_with("http") && !h.title.is_empty() && !h.title.contains("<strong>") && !h.snippet.contains("<strong>")));
}

#[tokio::test]
#[ignore = "reaches the network; run with --ignored"]
async fn keyless_search_returns_hits() {
    let hits = WebLive::new(Search::Keyless).search("Project Gutenberg public domain ebooks").await.unwrap();
    check(&hits);
}

#[tokio::test]
#[ignore = "reaches the network; run with --ignored"]
async fn brave_search_returns_hits() {
    let key = api_key(SearchProvider::Brave.key().unwrap()).expect("a Brave Search API key");
    let hits = WebLive::new(Search::Brave(Some(key))).search("Project Gutenberg public domain ebooks").await.unwrap();
    check(&hits);
}

#[tokio::test]
#[ignore = "reaches the network; run with --ignored"]
async fn serper_search_returns_hits() {
    let key = api_key(SearchProvider::Serper.key().unwrap()).expect("a Serper API key");
    let hits = WebLive::new(Search::Serper(Some(key))).search("Project Gutenberg public domain ebooks").await.unwrap();
    check(&hits);
}

#[tokio::test]
#[ignore = "reaches the network; run with --ignored"]
async fn fetch_renders_a_real_page() {
    let page = WebLive::new(Search::Keyless).fetch("https://example.com/").await;
    println!("{page:#?}");
    assert_eq!(page.status, 200);
    assert!(page.document.unwrap().starts_with("---\n"));
}
