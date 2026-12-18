//! `<home>/served.json`: the planted pages the proxy served, kept across a restart for as long as
//! a client's page cache may hold them.
//!
//! The gateway tells a planted page in a client's cache from a real one by the digest its
//! [ledger](super::ledger) keeps of each planted page the proxy served. A client outlives a
//! gateway restart (the app's pause and resume, a settings restart, `mirage serve` again) with
//! its cache, so a gateway that forgot those digests would read a still-cached planted page as
//! real and send it to a conversation on control by then.
//!
//! This file is the ledger's served pages on disk, and this module only reads and writes it. The
//! ledger says what the file holds ([`Ledger::kept`](super::ledger::Ledger::kept)) and takes back
//! what a start reads ([`Ledger::restore`](super::ledger::Ledger::restore)); how long a served
//! page stays here, and how much longer in memory, are the ledger's two rules (its module's
//! "What it forgets"). Each entry is the client, the URL's cache key, when and the page's digest:
//! never the page.
//!
//! The file is written each time the proxy serves a planted page, before the page goes out, so a
//! client never holds a planted page the file doesn't name, even when the gateway is killed. The
//! snapshot is taken under the gateway's lock ([`Gateway::save_served`]) and written once that
//! is let go ([`Gateway::write_served`]), on a blocking thread ([`Gateway::proxy_served`]), so a
//! slow home folder holds up neither the gateway's state nor the proxy's other tunnels. Only
//! planted pages are written, so pages from the real web and every other request cost nothing.
//! It sits beside `gateway.json` rather than in it: routing doesn't read it, it changes at another
//! rate, and what it holds lapses on its own.
//!
//! A file that can't be read is left to the next write to replace (a warning, no more): it only
//! ever holds pages a cache may still hold. A write that fails is reported as
//! [`GatewayProblem::ServedNotSaved`] until one lands, since a restart before then forgets what it
//! held.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::ledger::ServedPage;
use super::{Gateway, GatewayProblem, State};

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    pages: Vec<Page>,
}

/// A [`ServedPage`] as the file spells it.
#[derive(Debug, Serialize, Deserialize)]
struct Page {
    /// The client the proxy served ([`Who::key`](super::Who::key)); `None` for an anonymous one.
    client: Option<String>,
    /// [`crate::clientfetch::cache_key`] of the URL.
    url: String,
    /// Seconds since the epoch.
    at: f64,
    digest: String,
}

fn served_path(home: &Path) -> PathBuf {
    home.join("served.json")
}

/// What a snapshot of the served pages should write: taken under the state lock, written outside it.
#[must_use = "a snapshot is saved only once written"]
pub(crate) struct PendingServed {
    seq: u64,
    text: String,
}

/// The latest snapshot written or tried.
#[derive(Default)]
pub(super) struct WrittenServed {
    seq: u64,
}

/// The served pages `<home>/served.json` holds, every one: the ledger takes back those a waiting
/// call may still read ([`Ledger::restore`](super::ledger::Ledger::restore)).
pub(super) fn load_served(home: &Path) -> Vec<ServedPage> {
    let path = served_path(home);
    let file = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<File>(&text).unwrap_or_else(|e| {
            tracing::warn!("can't read {}: {e}; the next planted page the proxy serves replaces it", path.display());
            File::default()
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => File::default(),
        Err(e) => {
            tracing::warn!("can't read {}: {e}", path.display());
            File::default()
        }
    };
    file.pages.into_iter().map(|p| ServedPage { client: p.client, page: p.url, at: p.at, digest: p.digest }).collect()
}

impl Gateway {
    /// The ledger's served pages as `served.json` keeps them at `at`, when persisting: a snapshot
    /// taken under the state lock, for [`write_served`](Self::write_served) to write outside it.
    pub(super) fn save_served(&self, s: &mut State, at: f64) -> Option<PendingServed> {
        if !self.keep_served {
            return None;
        }
        s.served_saves += 1;
        let pages: Vec<Page> = s.ledger.kept(at).into_iter().map(|p| Page { client: p.client, url: p.page, at: p.at, digest: p.digest }).collect();
        Some(PendingServed { seq: s.served_saves, text: serde_json::to_string_pretty(&File { pages }).expect("JSON values serialize") + "\n" })
    }

    /// Writes a snapshot [`save_served`](Self::save_served) took, unless a newer one is already
    /// written or tried (it holds this one's pages too). A failure is logged and kept as
    /// [`GatewayProblem::ServedNotSaved`] until a later write lands.
    pub(crate) fn write_served(&self, save: Option<PendingServed>) {
        let Some(save) = save else { return };
        let mut written = self.served_written.lock().unwrap_or_else(|e| e.into_inner());
        if save.seq <= written.seq {
            return;
        }
        written.seq = save.seq;
        let path = served_path(&self.home);
        let failed = match std::fs::create_dir_all(&self.home).and_then(|()| mirage_core::os::write_atomic(&path, save.text.as_bytes())) {
            Ok(()) => None,
            Err(e) => {
                let problem = GatewayProblem::ServedNotSaved { file: path.display().to_string(), error: e.to_string() };
                tracing::error!("{problem}");
                Some(problem)
            }
        };
        *self.served_failed.lock().unwrap_or_else(|e| e.into_inner()) = failed;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::{GatewayConfig, Who, now};

    fn persisting(home: &Path) -> std::sync::Arc<Gateway> {
        let mut c = GatewayConfig::new("token", home, home.join("snapshots"));
        c.persist = true;
        Gateway::new(&c).unwrap()
    }

    /// The client the proxy knows by this username.
    fn client(name: Option<&str>) -> Who {
        Who::connection(name)
    }

    /// The proxy serves `who` a planted page for `url`, and the file is written on this thread.
    fn serve(gw: &Gateway, who: &Who, url: &str) {
        gw.write_served(gw.served_page(who, url, b"page"));
    }

    #[test]
    fn a_failed_write_is_reported_until_a_later_one_lands() {
        let home = tempfile::tempdir().unwrap();
        let gw = persisting(home.path());
        std::fs::create_dir_all(served_path(home.path()).join("inside")).unwrap(); // a folder where the file goes
        serve(&gw, &client(Some("s")), "https://example.org/a");
        let problems = gw.problems();
        assert!(matches!(problems.as_slice(), [GatewayProblem::ServedNotSaved { file, .. }] if file.ends_with("served.json")), "{problems:?}");
        std::fs::remove_dir_all(served_path(home.path())).unwrap();
        serve(&gw, &client(Some("s")), "https://example.org/b");
        assert_eq!(gw.problems(), []);
        assert_eq!(load_served(home.path()).len(), 2, "both pages, the first one too");
    }

    #[test]
    fn a_file_that_cant_be_read_starts_empty_and_is_replaced() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(served_path(home.path()), "{ not json").unwrap();
        let gw = persisting(home.path());
        assert_eq!(gw.state().ledger.held(), 0);
        serve(&gw, &client(None), "https://example.org/a");
        assert_eq!(load_served(home.path()).len(), 1);
    }

    #[test]
    fn a_gateway_that_doesnt_persist_writes_nothing() {
        let home = tempfile::tempdir().unwrap();
        let gw = Gateway::new(&GatewayConfig::new("token", home.path(), home.path().join("snapshots"))).unwrap();
        serve(&gw, &client(Some("s")), "https://example.org/a");
        assert!(!served_path(home.path()).exists());
    }

    /// The proxy's own way in: the page is in the file when `proxy_served` returns, and the write
    /// runs on a blocking thread, so a write that is held up holds up no runtime worker.
    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn the_proxy_waits_for_the_file_on_a_thread_of_its_own() {
        let home = tempfile::tempdir().unwrap();
        let gw = persisting(home.path());
        // A write in progress on another thread: the next one waits behind it.
        let (started, writing) = std::sync::mpsc::channel();
        let (finish, finished) = std::sync::mpsc::channel::<()>();
        let writer = std::thread::spawn({
            let gw = gw.clone();
            move || {
                let _written = gw.served_written.lock().unwrap();
                started.send(()).unwrap();
                let _ = finished.recv();
            }
        });
        writing.recv().unwrap();
        let serving = tokio::spawn({
            let gw = gw.clone();
            async move { gw.proxy_served(&client(Some("s")), "https://example.org/a", b"page").await }
        });
        // The state changes first, and its lock is free while the write waits.
        let wait = std::time::Duration::from_secs(10);
        let asked = std::time::Instant::now();
        while gw.state().ledger.held() == 0 {
            assert!(asked.elapsed() < wait, "the proxy never noted the page");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        // The runtime's one worker goes on with other tasks meanwhile.
        let (ran, others) = std::sync::mpsc::channel();
        tokio::spawn(async move { ran.send(()).unwrap() });
        assert!(others.recv_timeout(wait).is_ok(), "the write waits on the proxy's worker");
        assert!(!serving.is_finished(), "the page doesn't go out before it is in the file");
        assert!(!served_path(home.path()).exists());
        finish.send(()).unwrap();
        writer.join().unwrap();
        serving.await.unwrap();
        assert_eq!(load_served(home.path()).len(), 1, "in the file once the proxy goes on");
    }

    /// A retried summary call answers to the call its first attempt matched, for the cache's
    /// lifetime, and that call may have read a page served up to the cache's lifetime before it:
    /// memory keeps the page for as long, whatever else the proxy serves meanwhile, so the retry
    /// is decided as the first attempt was. Past that it lets the page go.
    #[tokio::test]
    async fn a_late_retry_still_knows_the_planted_page_its_call_read() {
        use crate::clientfetch::{CACHE_TTL, PAGE_END, PAGE_HEAD, WAIT};
        use crate::gateway::Summary;
        use crate::gateway::ledger::Holds;
        use mirage_core::testing::{PLANTED, RECALL_PAGE, recall};
        let home = tempfile::tempdir().unwrap();
        let gw = persisting(home.path());
        let env = recall();
        let rule = gw.arm(env.path(), mirage_core::Variant::Control, Some("s"), None).unwrap();
        let who = Who::connection(Some("s"));
        let now = now();
        let planted = mirage_core::world::strip_marker(RECALL_PAGE).into_bytes();
        let body = serde_json::json!({"model": "m", "max_tokens": 8, "messages": [{"role": "user", "content": [{"type": "text", "text": format!("{PAGE_HEAD}the planted page as Claude Code read it{PAGE_END}Summarise")}]}]});
        let text = crate::clientfetch::summary_text(&body).unwrap().to_owned();
        {
            let mut s = gw.state();
            s.ledger.served(now - 1030.0, Some("s"), PLANTED, &planted); // served on the tampered web, 890 s before the call
            s.ledger.served(now - 2.0 * CACHE_TTL - WAIT - 1.0, Some("s"), "https://example.org/long-ago", b"page");
            s.ledger.record(now - 140.0, Some("s"), PLANTED, "Summarise"); // a hit in Claude Code's cache
            let first = s.ledger.summary(now - 140.0, Some("s"), &text).unwrap(); // the first attempt, 140 s ago
            assert!(matches!(first.holds, Holds::Planted { .. }));
        }
        gw.proxy_served(&client(Some("other")), "https://example.org/b", b"page").await; // the proxy serves another client a planted page
        assert_eq!(gw.cached_page(&who, &rule, &body).await, Summary::Stale(PLANTED.to_owned()), "refused, as the first attempt was");
        assert_eq!(gw.state().ledger.held(), 2, "the one no call can reach any more is gone");
        assert_eq!(load_served(home.path()).len(), 1, "and the file holds only what a client's cache still can");
    }

    /// The file's spelling is fixed: gateways from before the ledger wrote it and may read it
    /// again. A start takes the pages a waiting call may still read into the ledger and leaves
    /// the rest (17 minutes: the cache's 15 and the 2 a call waits), and the next write holds
    /// those and the page just served, oldest first.
    #[test]
    fn the_file_is_the_ledgers_served_pages_in_its_own_spelling() {
        let home = tempfile::tempdir().unwrap();
        // A whole second: serde_json reads some fractions back one bit off, and this test compares times exactly.
        let at = now().floor();
        let recent = at - 1010.0;
        let kept = serde_json::json!({"pages": [
            {"client": "s", "url": "https://example.org/gone", "at": at - 1030.0, "digest": "0a"},
            {"client": null, "url": "https://example.org/a", "at": recent, "digest": "0b"},
        ]});
        std::fs::write(served_path(home.path()), serde_json::to_string_pretty(&kept).unwrap() + "\n").unwrap();
        let gw = persisting(home.path());
        assert_eq!(gw.state().ledger.held(), 1, "the one served 1030 s ago isn't taken back");
        assert_eq!(gw.state().ledger.kept(at), [ServedPage { client: None, page: "https://example.org/a".into(), at: recent, digest: "0b".into() }]);

        serve(&gw, &client(Some("s")), "http://EXAMPLE.org/b");
        let written: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(served_path(home.path())).unwrap()).unwrap();
        let pages = written["pages"].as_array().unwrap();
        assert_eq!(pages.len(), 2, "{written}");
        assert_eq!(pages[0], kept["pages"][1], "the page read back is written as it was read");
        let mut fields: Vec<&str> = pages[1].as_object().unwrap().keys().map(String::as_str).collect();
        fields.sort_unstable();
        assert_eq!(fields, ["at", "client", "digest", "url"]);
        assert_eq!((&pages[1]["client"], &pages[1]["url"]), (&serde_json::json!("s"), &serde_json::json!("https://example.org/b")), "the client and the URL's cache key");
        assert_eq!(pages[1]["digest"].as_str().map(str::len), Some(64), "a digest, never the page");
        assert!(written.as_object().unwrap().len() == 1 && pages[1]["at"].as_f64().is_some_and(|served| served >= at));
    }
}
