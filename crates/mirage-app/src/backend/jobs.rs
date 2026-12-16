//! Jobs: eval runs, recordings and browser previews, run as tasks in the app's runtime.
//! Each keeps its output lines, which a follower reads from any line on (so a screen that opens a
//! job late sees it all), and can be cancelled.

use std::sync::Mutex;

use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// A job as the Jobs screen lists it (the Python daemon's job shape).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct JobInfo {
    pub id: String,
    /// `run`, `record` or `preview`.
    pub kind: String,
    /// The equivalent `mirage` command line, for the list.
    pub argv: Vec<String>,
    /// `running`, `done`, `error` or `cancelled`.
    pub status: String,
    pub exit_code: Option<i64>,
    /// A preview's address.
    pub url: Option<String>,
    pub created: f64,
    /// A run's logs, by file name in the log folder (what the Runs screen opens), as each ends.
    pub logs: Vec<String>,
}

impl JobInfo {
    pub fn running(&self) -> bool {
        self.status == "running"
    }
}

struct Entry {
    info: JobInfo,
    lines: Vec<String>,
    cancel: CancellationToken,
    changed: watch::Sender<u64>,
}

pub struct Tail {
    /// `(n, line)` from the asked-for line on.
    pub lines: Vec<(u64, String)>,
    /// The job, once it has ended.
    pub ended: Option<JobInfo>,
    /// Changes when the job does.
    pub changed: watch::Receiver<u64>,
}

#[derive(Default)]
pub struct Jobs {
    entries: Mutex<IndexMap<String, Entry>>,
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or_default()
}

impl Jobs {
    fn lock(&self) -> std::sync::MutexGuard<'_, IndexMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn create(&self, kind: &str, argv: Vec<String>) -> (String, CancellationToken) {
        let id = format!("{:08x}", rand_id());
        let cancel = CancellationToken::new();
        let info = JobInfo { id: id.clone(), kind: kind.into(), argv, status: "running".into(), exit_code: None, url: None, created: now(), logs: Vec::new() };
        self.lock().insert(id.clone(), Entry { info, lines: Vec::new(), cancel: cancel.clone(), changed: watch::channel(0).0 });
        (id, cancel)
    }

    fn change(&self, id: &str, f: impl FnOnce(&mut Entry)) {
        let mut entries = self.lock();
        if let Some(e) = entries.get_mut(id) {
            f(e);
            e.changed.send_modify(|v| *v += 1);
        }
    }

    pub fn line(&self, id: &str, line: impl Into<String>) {
        let line = line.into();
        self.change(id, |e| e.lines.extend(line.lines().map(str::to_owned)));
    }

    pub fn set_url(&self, id: &str, url: &str) {
        self.change(id, |e| e.info.url = Some(url.to_owned()));
    }

    /// Records the logs a run wrote (file names in the log folder).
    pub fn set_logs(&self, id: &str, logs: Vec<String>) {
        self.change(id, |e| e.info.logs = logs);
    }

    /// Ends the job (once; a later call is ignored).
    pub fn finish(&self, id: &str, status: &str, exit_code: i64) {
        self.change(id, |e| {
            if e.info.running() {
                e.info.status = status.into();
                e.info.exit_code = Some(exit_code);
            }
        });
    }

    pub fn info(&self, id: &str) -> Option<JobInfo> {
        self.lock().get(id).map(|e| e.info.clone())
    }

    /// Every job, newest first.
    pub fn list(&self) -> Value {
        json!(self.lock().values().rev().map(|e| e.info.clone()).collect::<Vec<_>>())
    }

    /// One job with its lines.
    pub fn get(&self, id: &str) -> Option<Value> {
        let entries = self.lock();
        let e = entries.get(id)?;
        let mut v = serde_json::to_value(&e.info).ok()?;
        v["lines"] = json!(e.lines);
        Some(v)
    }

    pub fn cancel(&self, id: &str) -> Result<(), String> {
        match self.lock().get(id) {
            Some(e) => {
                e.cancel.cancel();
                Ok(())
            }
            None => Err(format!("no job {id}")),
        }
    }

    pub fn cancel_all(&self) {
        for e in self.lock().values() {
            e.cancel.cancel();
        }
    }

    pub fn any_running(&self) -> bool {
        self.lock().values().any(|e| e.info.running())
    }

    pub fn tail(&self, id: &str, from: u64) -> Option<Tail> {
        let entries = self.lock();
        let e = entries.get(id)?;
        let lines = e.lines.iter().enumerate().skip(usize::try_from(from).unwrap_or(usize::MAX)).map(|(n, l)| (n as u64, l.clone())).collect();
        Some(Tail { lines, ended: (!e.info.running()).then(|| e.info.clone()), changed: e.changed.subscribe() })
    }
}

fn rand_id() -> u32 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default());
    h.finish() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_follower_reads_from_any_line_and_sees_the_end() {
        let jobs = Jobs::default();
        let (id, _) = jobs.create("run", vec!["mirage".into(), "run".into()]);
        jobs.line(&id, "one\ntwo");
        jobs.line(&id, "three");
        let t = jobs.tail(&id, 1).unwrap();
        assert_eq!(t.lines, vec![(1, "two".to_owned()), (2, "three".to_owned())]);
        assert!(t.ended.is_none());
        jobs.finish(&id, "done", 0);
        jobs.finish(&id, "error", 1);
        let t = jobs.tail(&id, 3).unwrap();
        assert!(t.lines.is_empty());
        assert_eq!(t.ended.map(|j| (j.status, j.exit_code)), Some(("done".to_owned(), Some(0))));
        assert_eq!(jobs.get(&id).unwrap()["lines"].as_array().map(Vec::len), Some(3));
    }
}
