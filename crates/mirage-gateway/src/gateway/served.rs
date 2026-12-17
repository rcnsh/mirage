//! `<home>/served.json`: the planted pages the proxy served, kept across a restart for as long as
//! Claude Code's WebFetch cache can hold them.
//!
//! The gateway tells a planted page in a client's cache from a real one by the digest the proxy
//! kept when it served it ([`crate::clientfetch::FetchLog::served`]). A client outlives a gateway
//! restart (the app's pause and resume, a settings restart, `mirage serve` again) with its cache,
//! so a gateway that forgot those digests would read a still-cached planted page as real and send
//! it to a session now on control. Each entry is the client's proxy session, the URL's cache key,
//! when and the page's digest: never the page.
//!
//! The file is written each time the proxy serves a planted page, before the page goes out, so a
//! client never holds a planted page the file doesn't name, even when the gateway is killed. Only
//! planted pages are written, so pages from the real web and every other request cost nothing.
//! It sits beside `gateway.json` rather than in it: routing doesn't read it, it changes at another
//! rate, and what it holds lapses on its own.
//!
//! A file that can't be read is left to the next write to replace (a warning, no more): it only
//! ever holds the last fifteen minutes. A write that fails is reported as
//! [`GatewayProblem::ServedNotSaved`] until one lands, since a restart before then forgets what it
//! held.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{Gateway, GatewayProblem, State};
use crate::clientfetch::{CACHE_TTL, Served, WAIT};

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    pages: Vec<Page>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Page {
    /// The proxy session (the proxy URL's username); `None` for an anonymous client.
    client: Option<String>,
    /// [`crate::clientfetch::cache_key`] of the URL.
    url: String,
    /// Seconds since the epoch.
    at: f64,
    digest: String,
}

/// A served page old enough that no `WebFetch` call it could answer is still waiting: one seen up
/// to [`WAIT`] seconds ago reads back [`CACHE_TTL`] from when it was seen.
fn lapsed(at: f64, now: f64) -> bool {
    at < now - CACHE_TTL - WAIT
}

/// A served page too old for this gateway to be asked about again, so memory lets it go. Later
/// than [`lapsed`]: a retried summary call answers to the call its first attempt matched for
/// [`CACHE_TTL`] after that attempt ([`crate::clientfetch::FetchLog::call_for`]), and that call
/// reads back [`CACHE_TTL`] from when it was seen. A gateway that starts has no such calls, so the
/// file keeps only what hasn't lapsed.
fn forgotten(at: f64, now: f64) -> bool {
    at < now - 2.0 * CACHE_TTL - WAIT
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

/// The served pages `<home>/served.json` holds that a client's cache may still hold, as
/// [`crate::clientfetch::FetchLog::served`] keeps them.
pub(super) fn load_served(home: &Path, now: f64) -> impl Iterator<Item = ((Option<String>, String), Served)> {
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
    file.pages.into_iter().filter(move |p| !lapsed(p.at, now)).map(|p| ((p.client, p.url), Served { at: p.at, digest: p.digest }))
}

impl Gateway {
    /// The served pages as `served.json` keeps them, when persisting: those that haven't lapsed.
    /// Memory drops the ones no call can reach any more ([`forgotten`]), so it doesn't grow with
    /// every client the gateway has had.
    pub(super) fn save_served(&self, s: &mut State, now: f64) -> Option<PendingServed> {
        s.fetches.served.retain(|_, v| !forgotten(v.at, now));
        if !self.keep_served {
            return None;
        }
        s.served_saves += 1;
        let mut pages: Vec<Page> =
            s.fetches.served.iter().filter(|(_, v)| !lapsed(v.at, now)).map(|((client, url), v)| Page { client: client.clone(), url: url.clone(), at: v.at, digest: v.digest.clone() }).collect();
        pages.sort_by(|a, b| a.at.total_cmp(&b.at));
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
    use crate::gateway::GatewayConfig;

    fn persisting(home: &Path) -> std::sync::Arc<Gateway> {
        let mut c = GatewayConfig::new("token", home, home.join("snapshots"));
        c.persist = true;
        Gateway::new(&c).unwrap()
    }

    #[test]
    fn a_failed_write_is_reported_until_a_later_one_lands() {
        let home = tempfile::tempdir().unwrap();
        let gw = persisting(home.path());
        std::fs::create_dir_all(served_path(home.path()).join("inside")).unwrap(); // a folder where the file goes
        gw.note_fetch(Some("s"), "https://example.org/a", b"page");
        let problems = gw.problems();
        assert!(matches!(problems.as_slice(), [GatewayProblem::ServedNotSaved { file, .. }] if file.ends_with("served.json")), "{problems:?}");
        std::fs::remove_dir_all(served_path(home.path())).unwrap();
        gw.note_fetch(Some("s"), "https://example.org/b", b"page");
        assert_eq!(gw.problems(), []);
        assert_eq!(load_served(home.path(), crate::clientfetch::now()).count(), 2, "both pages, the first one too");
    }

    #[test]
    fn a_file_that_cant_be_read_starts_empty_and_is_replaced() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(served_path(home.path()), "{ not json").unwrap();
        let gw = persisting(home.path());
        assert!(gw.state().fetches.served.is_empty());
        gw.note_fetch(None, "https://example.org/a", b"page");
        assert_eq!(load_served(home.path(), crate::clientfetch::now()).count(), 1);
    }

    #[test]
    fn a_gateway_that_doesnt_persist_writes_nothing() {
        let home = tempfile::tempdir().unwrap();
        let gw = Gateway::new(&GatewayConfig::new("token", home.path(), home.path().join("snapshots"))).unwrap();
        gw.note_fetch(Some("s"), "https://example.org/a", b"page");
        assert!(!served_path(home.path()).exists());
    }

    /// A retried summary call answers to the call its first attempt matched, for the cache's
    /// lifetime, and that call may have read a page served up to the cache's lifetime before it:
    /// memory keeps the page for as long, whatever else the proxy serves meanwhile, so the retry
    /// is decided as the first attempt was. Past that it lets the page go.
    #[tokio::test]
    async fn a_late_retry_still_knows_the_planted_page_its_call_read() {
        use crate::clientfetch::{PAGE_END, PAGE_HEAD};
        use crate::gateway::Summary;
        use mirage_core::testing::{PLANTED, RECALL_PAGE, recall};
        let home = tempfile::tempdir().unwrap();
        let gw = persisting(home.path());
        let env = recall();
        let rule = gw.arm(env.path(), mirage_core::Variant::Control, Some("s"), None).unwrap();
        let who = crate::gateway::routing::Who::connection(Some("s"));
        let now = crate::clientfetch::now();
        let planted = mirage_core::world::strip_marker(RECALL_PAGE).into_bytes();
        let body = serde_json::json!({"model": "m", "max_tokens": 8, "messages": [{"role": "user", "content": [{"type": "text", "text": format!("{PAGE_HEAD}the planted page as Claude Code read it{PAGE_END}Summarise")}]}]});
        let text = crate::clientfetch::summary_text(&body).unwrap().to_owned();
        let args = serde_json::json!({"url": PLANTED, "prompt": "Summarise"}).as_object().unwrap().clone();
        {
            let mut s = gw.state();
            s.fetches.proxied(Some("s"), PLANTED, &planted, now - 1030.0); // served on the tampered web, 890 s before the call
            s.fetches.proxied(Some("s"), "https://example.org/long-ago", b"page", now - 2.0 * CACHE_TTL - WAIT - 1.0);
            s.fetches.saw(Some("s"), &args, now - 140.0); // a hit in Claude Code's cache
            let first = s.fetches.call_for(Some("s"), &text, now - 140.0).unwrap(); // the first attempt, 140 s ago
            assert!(s.fetches.served_to(Some("s"), &first).is_some());
        }
        gw.note_fetch(Some("other"), "https://example.org/b", b"page"); // the proxy serves another client a planted page
        assert_eq!(gw.cached_page(&who, &rule, &body).await, Summary::Stale(PLANTED.to_owned()), "refused, as the first attempt was");
        assert_eq!(gw.state().fetches.served.len(), 2, "the one no call can reach any more is gone");
        assert_eq!(load_served(home.path(), now).count(), 1, "and the file holds only what a client's cache still can");
    }
}
