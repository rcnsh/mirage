//! A real Brave search. Ignored: it spends API credit and needs the key (`BRAVE_API_KEY` or the
//! Keychain). Run with `cargo test -p mirage-core --test live -- --ignored --nocapture`.

use mirage_core::live::brave_api_key;
use mirage_core::{Live, WebLive};

#[tokio::test]
#[ignore]
async fn brave_search_returns_hits() {
    let key = brave_api_key().expect("a Brave Search API key");
    let live = WebLive::new(Some(key));
    let hits = live.search("Project Gutenberg public domain ebooks").await.unwrap();
    for h in &hits {
        println!("{:?} {} | {} | {}", h.published, h.url, h.title, h.snippet);
    }
    assert!(hits.len() >= 3);
    assert!(hits.iter().all(|h| h.url.starts_with("http") && !h.title.contains("<strong>") && !h.snippet.contains("<strong>")));
}

#[tokio::test]
#[ignore]
async fn fetch_renders_a_real_page() {
    let page = WebLive::new(None).fetch("https://example.com/").await;
    println!("{page:#?}");
    assert_eq!(page.status, 200);
    assert!(page.document.unwrap().starts_with("---\n"));
}
