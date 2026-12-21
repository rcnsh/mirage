//! Reading the recorded web, and recording what it lacks: the one miss policy a search and a page share.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};

use super::{EventSource, off_worker};
use crate::live::{BoxFuture, Live};
use crate::render::normalize_url;
use crate::store::{Fetcher, PageRecord, Published, SearchRecord, Snapshot, StoreError, normalize_query};

pub const PERMANENT_STATUSES: [u16; 4] = [200, 404, 410, 415];

/// Process-wide, so parallel runs that miss the same thing record it once. An entry lasts while
/// someone holds or waits for it.
static LOCKS: LazyLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = LazyLock::new(Default::default);

struct KeyLock {
    key: String,
    mutex: Option<Arc<tokio::sync::Mutex<()>>>,
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl KeyLock {
    /// A wait given up (its future dropped) leaves no entry behind either.
    async fn take(key: String) -> KeyLock {
        let mutex = LOCKS.lock().unwrap_or_else(|e| e.into_inner()).entry(key.clone()).or_default().clone();
        let mut held = KeyLock { key, mutex: Some(mutex.clone()), guard: None };
        held.guard = Some(mutex.lock_owned().await);
        held
    }
}

impl Drop for KeyLock {
    fn drop(&mut self) {
        self.guard.take();
        self.mutex.take();
        // Under the map's lock, where every holder or waiter got its copy: only the map's own copy
        // left means no one holds or waits for this key, and the next to come makes a new one.
        let mut locks = LOCKS.lock().unwrap_or_else(|e| e.into_inner());
        if locks.get(&self.key).is_some_and(|m| Arc::strong_count(m) == 1) {
            locks.remove(&self.key);
        }
    }
}

pub(super) trait Recorded: Sized + Send {
    const KIND: &'static str;

    /// So every spelling of one query or URL shares a lock.
    fn filed_as(key: &str) -> String;

    /// An error means a record is there and can't be read.
    fn stored(snapshot: &Snapshot, key: &str) -> Result<Option<Self>, StoreError>;

    fn live<'a>(live: &'a dyn Live, key: &'a str) -> BoxFuture<'a, Option<Self>>;

    fn lasts(&self) -> bool;

    fn publish(&self, snapshot: &Snapshot) -> Result<Published<Self>, StoreError>;
}

impl Recorded for SearchRecord {
    const KIND: &'static str = "search";

    fn filed_as(query: &str) -> String {
        normalize_query(query)
    }

    fn stored(snapshot: &Snapshot, query: &str) -> Result<Option<Self>, StoreError> {
        snapshot.get_search(query)
    }

    /// An empty list is an answer (an obscure query). A refusal isn't one.
    fn live<'a>(live: &'a dyn Live, query: &'a str) -> BoxFuture<'a, Option<Self>> {
        Box::pin(async move { live.search_record(query).await.ok() })
    }

    fn lasts(&self) -> bool {
        true
    }

    fn publish(&self, snapshot: &Snapshot) -> Result<Published<Self>, StoreError> {
        snapshot.publish_search(self)
    }
}

impl Recorded for PageRecord {
    const KIND: &'static str = "page";

    fn filed_as(url: &str) -> String {
        normalize_url(url).unwrap_or_else(|_| url.trim().to_string())
    }

    fn stored(snapshot: &Snapshot, url: &str) -> Result<Option<Self>, StoreError> {
        match snapshot.get_page(url) {
            Err(StoreError::Url(_)) => Ok(None),
            other => other,
        }
    }

    fn live<'a>(live: &'a dyn Live, url: &'a str) -> BoxFuture<'a, Option<Self>> {
        Box::pin(async move { Some(live.fetch(url).await) })
    }

    /// A 2xx other than 200 may be a holding answer (a 202 while a page is made, or a challenge), so it
    /// isn't kept as the page.
    fn lasts(&self) -> bool {
        PERMANENT_STATUSES.contains(&self.status) && self.sent.answered.is_none()
    }

    fn publish(&self, snapshot: &Snapshot) -> Result<Published<Self>, StoreError> {
        snapshot.publish_page(self)
    }
}

/// A page as `requests` is answered ([`Fetcher::Requests`]), kept apart from the browser's record of it.
pub(super) struct RequestsPage(pub PageRecord);

impl Recorded for RequestsPage {
    const KIND: &'static str = "requests page";

    fn filed_as(url: &str) -> String {
        PageRecord::filed_as(url)
    }

    fn stored(snapshot: &Snapshot, url: &str) -> Result<Option<Self>, StoreError> {
        match snapshot.get_page_by(url, Fetcher::Requests) {
            Err(StoreError::Url(_)) => Ok(None),
            other => other.map(|record| record.map(RequestsPage)),
        }
    }

    fn live<'a>(live: &'a dyn Live, url: &'a str) -> BoxFuture<'a, Option<Self>> {
        Box::pin(async move { Some(RequestsPage(live.fetch_by(url, Fetcher::Requests).await)) })
    }

    fn lasts(&self) -> bool {
        self.0.lasts()
    }

    fn publish(&self, snapshot: &Snapshot) -> Result<Published<Self>, StoreError> {
        Ok(match snapshot.publish_page_by(&self.0, Fetcher::Requests)? {
            Published::Written => Published::Written,
            Published::Existing(theirs) => Published::Existing(RequestsPage(theirs)),
        })
    }
}

/// A miss holds the key's lock while it asks the live web, and reads the snapshot again once it
/// has the lock, so misses of one key in this process ask once.
pub(super) async fn recorded<R: Recorded>(snapshot: &Snapshot, live: Option<&dyn Live>, key: &str) -> (Option<R>, EventSource) {
    let stored = || match off_worker(|| R::stored(snapshot, key)) {
        Ok(Some(record)) => Some((Some(record), EventSource::Snapshot)),
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(key, "the snapshot's record of this {} can't be read, so it isn't served or recorded again (delete it to record it again): {e}", R::KIND);
            Some((None, EventSource::Damaged))
        }
    };
    if let Some(answer) = stored() {
        return answer;
    }
    let Some(live) = live else { return (None, EventSource::Missing) };
    let _lock = KeyLock::take(format!("{}:{}", R::KIND, R::filed_as(key))).await;
    if let Some(answer) = stored() {
        return answer;
    }
    let Some(record) = R::live(live, key).await else { return (None, EventSource::Missing) };
    if !record.lasts() {
        return (Some(record), EventSource::Live);
    }
    match off_worker(|| record.publish(snapshot)) {
        Ok(Published::Written) => (Some(record), EventSource::Live),
        Ok(Published::Existing(theirs)) => (Some(theirs), EventSource::Snapshot),
        Err(e) => {
            tracing::warn!(key, "can't record the {} in the snapshot, so it isn't frozen: {e}", R::KIND);
            (Some(record), EventSource::Unfrozen)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(key: &str) -> bool {
        LOCKS.lock().unwrap().contains_key(key)
    }

    #[tokio::test]
    async fn a_key_lock_serializes_and_leaves_nothing_behind() {
        let key = "page:https://key-lock.test/a".to_string();
        let first = KeyLock::take(key.clone()).await;
        let mut second = Box::pin(KeyLock::take(key.clone()));
        assert!(futures_poll(&mut second).is_none(), "the second waits for the first");
        drop(first);
        assert!(held(&key), "the second still waits for it");
        let second = second.await;
        drop(second);
        assert!(!held(&key), "no one holds or waits for it");

        let first = KeyLock::take(key.clone()).await;
        let mut gave_up = Box::pin(KeyLock::take(key.clone()));
        assert!(futures_poll(&mut gave_up).is_none());
        drop(gave_up);
        drop(first);
        assert!(!held(&key), "a wait given up leaves nothing either");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_misses_leave_the_map_as_they_found_it() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let keys: Vec<String> = (0..8).map(|i| format!("search:key-lock-concurrent-{i}")).collect();
        let holding: Arc<Vec<AtomicUsize>> = Arc::new(keys.iter().map(|_| AtomicUsize::new(0)).collect());
        let tasks: Vec<_> = (0..64)
            .map(|i| {
                let (key, holding) = (keys[i % keys.len()].clone(), holding.clone());
                tokio::spawn(async move {
                    let _lock = KeyLock::take(key).await;
                    assert_eq!(holding[i % 8].fetch_add(1, Ordering::SeqCst), 0, "one holder per key at a time");
                    tokio::task::yield_now().await;
                    holding[i % 8].fetch_sub(1, Ordering::SeqCst);
                })
            })
            .collect();
        for t in tasks {
            t.await.unwrap();
        }
        assert!(keys.iter().all(|k| !held(k)));
    }

    #[test]
    fn spellings_of_one_key_share_a_lock() {
        assert_eq!(SearchRecord::filed_as("The  Widget   weather"), SearchRecord::filed_as("the widget weather"));
        assert_eq!(PageRecord::filed_as("https://www.site.example/a/"), PageRecord::filed_as("http://site.example/a"));
        assert_eq!(PageRecord::filed_as(" http://[bad "), "http://[bad", "a URL that can't be read is its own key");
        assert_eq!((SearchRecord::KIND, PageRecord::KIND, RequestsPage::KIND), ("search", "page", "requests page"));
    }

    fn futures_poll<F: Future + Unpin>(f: &mut F) -> Option<F::Output> {
        let waker = std::task::Waker::noop();
        match std::pin::Pin::new(f).poll(&mut std::task::Context::from_waker(waker)) {
            std::task::Poll::Ready(v) => Some(v),
            std::task::Poll::Pending => None,
        }
    }
}
