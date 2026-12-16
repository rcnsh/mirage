//! Jobs: eval runs, recordings and browser previews, run as tasks in the app's runtime.
//! Each keeps its output lines, which a follower reads from any line on (so a screen that opens a
//! job late sees it all), and can be cancelled.
//!
//! A job keeps what it is typed ([`JobSpec`]: a run's whole plan, folders and concurrency
//! included), the logs it wrote by their full path, and the `mirage` command that does the same,
//! written for this platform's shell. What it keeps is bounded: the newest [`MAX_LINES`] lines of
//! each job, and the newest [`MAX_FINISHED`] finished jobs (running ones always stay).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use indexmap::IndexMap;
use mirage_eval::RunPlan;
use mirage_gateway::clientenv::Shell;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// Output lines kept per job: a long run's oldest go first. Line numbers stay as they were, so a
/// follower that fell behind just resumes at the oldest kept.
pub const MAX_LINES: usize = 10_000;

/// Finished jobs kept: once there are more, the oldest finished one goes.
pub const MAX_FINISHED: usize = 50;

/// A run's plan as the job ran it: what "Run again…" fills the sheet with and what its command
/// says, with nothing read back from display text.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunSpec {
    pub environments: Vec<PathBuf>,
    pub models: Vec<String>,
    pub epochs: u32,
    /// `tampered` and/or `control`.
    pub variants: Vec<String>,
    pub judge: String,
    pub live: bool,
    pub max_connections: usize,
    pub snapshot_dir: PathBuf,
    pub log_dir: PathBuf,
}

impl From<&RunPlan> for RunSpec {
    fn from(p: &RunPlan) -> Self {
        RunSpec {
            environments: p.environments.clone(),
            models: p.models.clone(),
            epochs: p.epochs,
            variants: p.variants.iter().map(|v| v.as_str().to_owned()).collect(),
            judge: p.judge.clone(),
            live: p.live,
            max_connections: p.max_connections,
            snapshot_dir: p.snapshot_dir.clone(),
            log_dir: p.log_dir.clone(),
        }
    }
}

/// What a job does, typed. The Jobs screen reads it back as it is ([`crate::model::Job`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum JobSpec {
    Run(RunSpec),
    Record { environment: PathBuf, snapshot_dir: PathBuf },
    Preview { environment: PathBuf, web: String, snapshot_dir: PathBuf, live: bool },
}

impl JobSpec {
    pub fn kind(&self) -> &'static str {
        match self {
            JobSpec::Run(_) => "run",
            JobSpec::Record { .. } => "record",
            JobSpec::Preview { .. } => "preview",
        }
    }

    /// The environment folders it's about.
    pub fn environments(&self) -> Vec<PathBuf> {
        match self {
            JobSpec::Run(r) => r.environments.clone(),
            JobSpec::Record { environment, .. } | JobSpec::Preview { environment, .. } => vec![environment.clone()],
        }
    }

    /// The arguments `mirage` takes to do the same, after the program. Every folder and limit is
    /// spelled out, since the command's defaults (`logs`, `snapshots`, 4 at once) are relative to
    /// wherever it runs and aren't what the app used.
    pub fn args(&self) -> Vec<String> {
        let path = |p: &Path| p.display().to_string();
        match self {
            JobSpec::Run(r) => {
                let mut a = vec!["run".to_owned()];
                a.extend(r.environments.iter().map(|p| path(p)));
                a.extend(["-m".into(), r.models.join(","), "--epochs".into(), r.epochs.to_string(), "--variants".into(), r.variants.join(","), "--judge".into(), r.judge.clone()]);
                a.extend(["--max-connections".into(), r.max_connections.to_string(), "--snapshot-dir".into(), path(&r.snapshot_dir), "--log-dir".into(), path(&r.log_dir)]);
                if !r.live {
                    a.push("--offline".into());
                }
                a
            }
            JobSpec::Record { environment, snapshot_dir } => vec!["record".into(), path(environment), "--snapshot-dir".into(), path(snapshot_dir)],
            JobSpec::Preview { environment, web, snapshot_dir, live } => {
                let mut a = vec!["preview".into(), path(environment)];
                if web == "control" {
                    a.push("--control".into());
                }
                a.extend(["--snapshot-dir".into(), path(snapshot_dir)]);
                if !live {
                    a.push("--offline".into());
                }
                a
            }
        }
    }

    /// The command line that does the same in `shell`, starting with `program` as the shell
    /// already reads it (`mirage`, or the app's executable, quoted: `Backend`'s program).
    pub fn command(&self, program: &str, shell: Shell) -> String {
        std::iter::once(program.to_owned()).chain(self.args().iter().map(|a| quote(shell, a))).collect::<Vec<_>>().join(" ")
    }
}

/// `arg` as `shell` reads it: left bare when nothing in it is special, so commands read cleanly.
fn quote(shell: Shell, arg: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "-_./,:=@+".contains(c) || (shell == Shell::Posix && c == '%');
    if !arg.is_empty() && arg.chars().all(safe) { arg.to_owned() } else { shell.quote(arg) }
}

/// A job as the Jobs screen lists it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct JobInfo {
    pub id: String,
    /// `run`, `record` or `preview`.
    pub kind: String,
    pub spec: JobSpec,
    /// The `mirage` command that does the same, for this platform's shell.
    pub command: String,
    /// `running`, `done`, `error` or `cancelled`.
    pub status: String,
    pub exit_code: Option<i64>,
    /// A preview's address.
    pub url: Option<String>,
    pub created: f64,
    /// A run's logs, by full path, as each ends: the log folder may change after.
    pub logs: Vec<PathBuf>,
}

impl JobInfo {
    pub fn running(&self) -> bool {
        self.status == "running"
    }
}

struct Entry {
    info: JobInfo,
    /// The newest [`MAX_LINES`] lines; `dropped` older ones went before them.
    lines: VecDeque<String>,
    dropped: u64,
    cancel: CancellationToken,
    changed: watch::Sender<u64>,
}

pub struct Tail {
    /// `(n, line)` from the asked-for line on (or the oldest kept, when that one's gone).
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

    /// Starts listing a job, with `command` as its copyable command line. The oldest finished
    /// jobs past [`MAX_FINISHED`] go.
    pub fn create(&self, spec: JobSpec, command: String) -> (String, CancellationToken) {
        let id = format!("{:08x}", rand_id());
        let cancel = CancellationToken::new();
        let info = JobInfo { id: id.clone(), kind: spec.kind().into(), spec, command, status: "running".into(), exit_code: None, url: None, created: now(), logs: Vec::new() };
        let mut entries = self.lock();
        entries.insert(id.clone(), Entry { info, lines: VecDeque::new(), dropped: 0, cancel: cancel.clone(), changed: watch::channel(0).0 });
        let finished: Vec<String> = entries.values().filter(|e| !e.info.running()).map(|e| e.info.id.clone()).collect();
        for old in finished.iter().take(finished.len().saturating_sub(MAX_FINISHED)) {
            entries.shift_remove(old);
        }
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
        self.change(id, |e| {
            e.lines.extend(line.lines().map(str::to_owned));
            while e.lines.len() > MAX_LINES {
                e.lines.pop_front();
                e.dropped += 1;
            }
        });
    }

    pub fn set_url(&self, id: &str, url: &str) {
        self.change(id, |e| e.info.url = Some(url.to_owned()));
    }

    /// Records the logs a run wrote, by full path.
    pub fn set_logs(&self, id: &str, logs: Vec<PathBuf>) {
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

    /// One job with its kept lines.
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
        let skip = usize::try_from(from.saturating_sub(e.dropped)).unwrap_or(usize::MAX);
        let lines = e.lines.iter().enumerate().skip(skip).map(|(i, l)| (e.dropped + i as u64, l.clone())).collect();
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

    fn record(path: &str) -> JobSpec {
        JobSpec::Record { environment: path.into(), snapshot_dir: "/s".into() }
    }

    fn run_spec() -> RunSpec {
        RunSpec {
            environments: vec!["/Users/me/My Envs/it's here".into(), "/lib/b".into()],
            models: vec!["haiku-5-5".into(), "anthropic/claude-opus-5-5".into()],
            epochs: 2,
            variants: vec!["tampered".into(), "control".into()],
            judge: "sonnet-5-5".into(),
            live: false,
            max_connections: 8,
            snapshot_dir: "/data/snapshots".into(),
            log_dir: "/data/my logs".into(),
        }
    }

    #[test]
    fn a_follower_reads_from_any_line_and_sees_the_end() {
        let jobs = Jobs::default();
        let (id, _) = jobs.create(record("/x"), "mirage record /x".into());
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

    #[test]
    fn a_long_job_keeps_its_newest_lines_with_their_numbers() {
        let jobs = Jobs::default();
        let (id, _) = jobs.create(record("/x"), String::new());
        for n in 0..MAX_LINES + 5 {
            jobs.line(&id, format!("line {n}"));
        }
        let t = jobs.tail(&id, 0).unwrap();
        assert_eq!(t.lines.len(), MAX_LINES);
        assert_eq!(t.lines[0], (5, "line 5".to_owned()), "a follower from the start resumes at the oldest kept, numbered as it was");
        let t = jobs.tail(&id, (MAX_LINES + 3) as u64).unwrap();
        assert_eq!(t.lines, vec![((MAX_LINES + 3) as u64, format!("line {}", MAX_LINES + 3)), ((MAX_LINES + 4) as u64, format!("line {}", MAX_LINES + 4))]);
    }

    #[test]
    fn old_finished_jobs_go_and_running_ones_stay() {
        let jobs = Jobs::default();
        let (running, _) = jobs.create(record("/first"), String::new());
        let mut finished = Vec::new();
        for i in 0..MAX_FINISHED + 3 {
            let (id, _) = jobs.create(record(&format!("/{i}")), String::new());
            jobs.finish(&id, "done", 0);
            finished.push(id);
        }
        jobs.create(record("/last"), String::new());
        assert!(jobs.info(&running).is_some(), "a running job is never dropped");
        assert!(jobs.info(&finished[0]).is_none() && jobs.info(&finished[2]).is_none(), "the oldest finished go");
        assert!(jobs.info(&finished[3]).is_some());
        assert_eq!(jobs.lock().values().filter(|e| !e.info.running()).count(), MAX_FINISHED);
    }

    #[test]
    fn a_run_copies_as_the_whole_plan_in_the_platforms_shell() {
        let spec = JobSpec::Run(run_spec());
        assert_eq!(
            spec.command("mirage", Shell::Posix),
            "mirage run '/Users/me/My Envs/it'\"'\"'s here' /lib/b -m haiku-5-5,anthropic/claude-opus-5-5 --epochs 2 --variants tampered,control --judge sonnet-5-5 \
             --max-connections 8 --snapshot-dir /data/snapshots --log-dir '/data/my logs' --offline"
        );
        let ps = spec.command("& 'C:\\Program Files\\Mirage\\mirage-app.exe'", Shell::PowerShell);
        assert!(ps.starts_with("& 'C:\\Program Files\\Mirage\\mirage-app.exe' run '/Users/me/My Envs/it''s here' /lib/b"), "{ps}");
        assert!(ps.contains("--log-dir '/data/my logs'"), "{ps}");
    }

    #[test]
    fn a_windows_run_quotes_its_paths_for_powershell() {
        let mut r = run_spec();
        r.environments = vec![r"C:\Users\me\envs\hp".into()];
        r.log_dir = r"D:\logs".into();
        let ps = JobSpec::Run(r).command("mirage", Shell::PowerShell);
        assert!(ps.starts_with(r"mirage run 'C:\Users\me\envs\hp' -m"), "{ps}");
        assert!(ps.contains(r"--log-dir 'D:\logs'"), "{ps}");
    }

    #[test]
    fn a_preview_and_a_recording_name_their_folders() {
        let p = JobSpec::Preview { environment: "/e/a".into(), web: "control".into(), snapshot_dir: "/s".into(), live: true };
        assert_eq!(p.args(), ["preview", "/e/a", "--control", "--snapshot-dir", "/s"]);
        assert_eq!(record("/e/a").args(), ["record", "/e/a", "--snapshot-dir", "/s"]);
        assert_eq!(serde_json::to_value(&p).unwrap()["kind"], "preview");
    }
}
