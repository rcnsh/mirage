//! Jobs: eval runs, recordings and browser previews, run as tasks in the app's runtime, each with
//! its output lines and a cancel.
//!
//! A job ends as its work did, not as its task returned: a run is `done` only when every planned
//! sample was scored, `partial` when some were, `error` when none were (or it couldn't start); a
//! recording is `partial` or `error` when the snapshot is short of something it should hold.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use indexmap::IndexMap;
use mirage_core::{SearchProvider, Variant};
use mirage_eval::judges::{JudgeChoice, JudgeEngine, JudgeWith};
use mirage_eval::{PlanOutcome, Progress, RecordSummary, RunPlan, RunStatus, Totals};
use mirage_gateway::clientenv::Shell;
use tokio::sync::watch;

use tokio_util::sync::CancellationToken;

/// Output lines kept per job: a long run's oldest go first. Line numbers stay as they were, so a
/// follower that fell behind just resumes at the oldest kept.
pub const MAX_LINES: usize = 10_000;

pub const MAX_FINISHED: usize = 50;

/// What "Run again…" fills the sheet with and what its command says, with nothing read back from
/// display text.
#[derive(Clone, Debug, PartialEq)]
pub struct RunSpec {
    pub environments: Vec<PathBuf>,
    pub models: Vec<String>,
    /// In `models`' order. Empty reads as the API for every model.
    pub engines: Vec<JudgeEngine>,
    pub epochs: u32,
    pub variants: Vec<Variant>,
    pub judge: String,
    pub judge_engine: JudgeEngine,
    pub judge_reasoning: bool,
    /// As asked; None let each model's be settled.
    pub profile: Option<mirage_model::Profile>,
    pub reasoning: mirage_eval::LevelsAsked,
    pub judge_level: mirage_model::Reasoning,
    pub live: bool,
    pub max_connections: usize,
    pub snapshot_dir: PathBuf,
    pub log_dir: PathBuf,
}

impl RunSpec {
    pub fn engine_flag(&self) -> &'static str {
        let mut engines = self.engines.iter().copied();
        let first = engines.next().unwrap_or(JudgeEngine::Api);
        if engines.all(|e| e == first) { first.as_str() } else { JudgeWith::Automatic.as_str() }
    }

    pub fn of(p: &RunPlan, engines: Vec<JudgeEngine>, judge_engine: JudgeEngine) -> Self {
        RunSpec {
            environments: p.environments.clone(),
            models: p.models.clone(),
            engines,
            epochs: p.epochs,
            variants: p.variants.clone(),
            judge: p.judge.clone(),
            judge_engine,
            judge_reasoning: p.judge_reasoning,
            profile: p.profile,
            reasoning: p.reasoning.clone(),
            judge_level: p.judge_level.clone(),
            live: p.live,
            max_connections: p.max_connections,
            snapshot_dir: p.snapshot_dir.clone(),
            log_dir: p.log_dir.clone(),
        }
    }
}

// One is made per job the user starts, so a run's size costs nothing worth a box.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum JobRequest {
    Run {
        environments: Vec<String>,
        models: Vec<String>,
        engine: JudgeWith,
        profile: Option<mirage_model::Profile>,
        reasoning: mirage_eval::LevelsAsked,
        epochs: u32,
        variants: Vec<Variant>,
        judge: JudgeChoice,
        judge_reasoning: bool,
        judge_level: mirage_model::Reasoning,
        offline: bool,
    },
    Record {
        environment: String,
    },
    Preview {
        environment: String,
        web: Variant,
    },
}

// One is made per job the user starts, so a run's size costs nothing worth a box.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq)]
pub enum JobSpec {
    Run(RunSpec),
    Record { environment: PathBuf, snapshot_dir: PathBuf },
    Preview { environment: PathBuf, web: Variant, snapshot_dir: PathBuf, live: bool },
}

impl JobSpec {
    pub fn kind(&self) -> &'static str {
        match self {
            JobSpec::Run(_) => "run",
            JobSpec::Record { .. } => "record",
            JobSpec::Preview { .. } => "preview",
        }
    }

    pub fn through_client(&self) -> bool {
        matches!(self, JobSpec::Run(r) if r.engines.iter().any(|e| *e != JudgeEngine::Api))
    }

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
                a.extend(["-m".into(), r.models.join(","), "--engine".into(), r.engine_flag().into()]);
                if let Some(profile) = r.profile {
                    a.extend(["--profile".into(), profile.as_str().into()]);
                }
                a.extend(r.reasoning.args().into_iter().flat_map(|level| ["--reasoning".to_owned(), level]));
                a.extend([
                    "--epochs".into(),
                    r.epochs.to_string(),
                    "--variants".into(),
                    r.variants.iter().map(|v| v.as_str()).collect::<Vec<_>>().join(","),
                    "--judge".into(),
                    r.judge.clone(),
                    // The engine by name, never `auto`: the command judges as this run did, whatever is
                    // signed in where it is run.
                    "--judge-engine".into(),
                    r.judge_engine.as_str().into(),
                    "--judge-reasoning".into(),
                    if r.judge_reasoning { "on" } else { "off" }.into(),
                ]);
                if !r.judge_level.is_default() {
                    a.extend(["--judge-reasoning-level".into(), r.judge_level.to_string()]);
                }
                a.extend(["--max-connections".into(), r.max_connections.to_string(), "--snapshot-dir".into(), path(&r.snapshot_dir), "--log-dir".into(), path(&r.log_dir)]);
                if !r.live {
                    a.push("--offline".into());
                }
                a
            }
            JobSpec::Record { environment, snapshot_dir } => vec!["record".into(), path(environment), "--snapshot-dir".into(), path(snapshot_dir)],
            JobSpec::Preview { environment, web, snapshot_dir, live } => {
                let mut a = vec!["preview".into(), path(environment)];
                if *web == Variant::Control {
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

    /// `program` is as the shell already reads it. `search` goes in as `MIRAGE_SEARCH`, since a
    /// shell's own default could search elsewhere. `keys` are the saved keys the job called with,
    /// by name, never a key.
    pub fn command(&self, program: &str, shell: Shell, search: Option<SearchProvider>, keys: &[(String, String)]) -> String {
        let search = search.map(|p| shell.prefix("MIRAGE_SEARCH", p.as_str())).unwrap_or_default();
        // A preview takes no `--key`: `mirage preview` reads the file's default.
        let keys = keys.iter().filter(|_| !matches!(self, JobSpec::Preview { .. })).flat_map(|(holder, name)| ["--key".to_owned(), format!("{holder}={name}")]);
        let line = std::iter::once(program.to_owned()).chain(self.args().into_iter().chain(keys).map(|a| quote(shell, &a))).collect::<Vec<_>>().join(" ");
        format!("{search}{line}")
    }
}

/// `arg` as `shell` reads it: left bare when nothing in it is special, so commands read cleanly.
fn quote(shell: Shell, arg: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "-_./,:=@+".contains(c) || (shell == Shell::Posix && c == '%');
    if !arg.is_empty() && arg.chars().all(safe) { arg.to_owned() } else { shell.quote(arg) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobStatus {
    Running,
    /// A run scored every planned sample; a recording recorded every search.
    Done,
    Partial,
    Error,
    /// Stopped, as every preview ends.
    Cancelled,
}

impl JobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            JobStatus::Running => "running",
            JobStatus::Done => "done",
            JobStatus::Partial => "partial",
            JobStatus::Error => "error",
            JobStatus::Cancelled => "cancelled",
        }
    }

    /// What `mirage` exits with for the same ending.
    pub fn exit_code(self) -> Option<i64> {
        match self {
            JobStatus::Running => None,
            JobStatus::Done => Some(0),
            JobStatus::Partial | JobStatus::Error => Some(1),
            JobStatus::Cancelled => Some(130),
        }
    }
}

impl From<RunStatus> for JobStatus {
    fn from(status: RunStatus) -> JobStatus {
        match status {
            RunStatus::Success => JobStatus::Done,
            RunStatus::Partial => JobStatus::Partial,
            RunStatus::Error => JobStatus::Error,
            RunStatus::Cancelled => JobStatus::Cancelled,
        }
    }
}

impl std::fmt::Display for JobStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One environment on one model of a run job: one log, one row on Runs. Listed from the moment the
/// job starts, since the plan runs its environments one after another.
#[derive(Clone, Debug, PartialEq)]
pub struct RunTask {
    pub environment: PathBuf,
    pub model: String,
    pub log: Option<PathBuf>,
    pub totals: Option<Totals>,
    /// How it ended, once its log is closed. A task that never started (the plan was cancelled
    /// first, or the run couldn't start) keeps `None` after its job ends.
    pub ended: Option<RunStatus>,
}

impl RunTask {
    pub fn environment_name(&self) -> String {
        self.environment.file_name().map_or_else(|| self.environment.display().to_string(), |n| n.to_string_lossy().into_owned())
    }

    pub fn log_name(&self) -> Option<String> {
        Some(self.log.as_ref()?.file_name()?.to_string_lossy().into_owned())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct JobInfo {
    pub id: String,
    pub spec: JobSpec,
    pub command: String,
    pub status: JobStatus,
    pub summary: Option<String>,
    pub exit_code: Option<i64>,
    /// A preview's address.
    pub url: Option<String>,
    pub created: f64,
    /// By full path: the log folder may change after.
    pub logs: Vec<PathBuf>,
    pub tasks: Vec<RunTask>,
}

impl JobInfo {
    pub fn new(id: impl Into<String>, spec: JobSpec, command: String) -> JobInfo {
        let tasks = match &spec {
            JobSpec::Run(r) => r.environments.iter().flat_map(|e| r.models.iter().map(move |m| RunTask { environment: e.clone(), model: m.clone(), log: None, totals: None, ended: None })).collect(),
            JobSpec::Record { .. } | JobSpec::Preview { .. } => Vec::new(),
        };
        JobInfo { id: id.into(), spec, command, status: JobStatus::Running, summary: None, exit_code: None, url: None, created: now(), logs: Vec::new(), tasks }
    }

    pub fn running(&self) -> bool {
        self.status == JobStatus::Running
    }

    pub fn task_of_log(&self, file: &str) -> Option<usize> {
        self.tasks.iter().position(|t| t.log_name().as_deref() == Some(file))
    }

    pub fn task_going(&self, i: usize) -> bool {
        self.running() && self.tasks.get(i).is_some_and(|t| t.ended.is_none())
    }
}

struct Entry {
    info: JobInfo,
    /// The newest [`MAX_LINES`] lines; `dropped` older ones went before them.
    lines: VecDeque<String>,
    dropped: u64,
    /// When it finished, in the order jobs did ([`Jobs::finish`]); `None` while it runs.
    ended: Option<u64>,
    cancel: CancellationToken,
    changed: watch::Sender<u64>,
}

pub struct Tail {
    /// `(n, line)` from the asked-for line on (or the oldest kept, when that one's gone).
    pub lines: Vec<(u64, String)>,
    pub ended: Option<JobInfo>,
    pub changed: watch::Receiver<u64>,
}

#[derive(Default)]
pub struct Jobs {
    entries: Mutex<IndexMap<String, Entry>>,
    /// The next [`Entry::ended`], under `entries`' lock.
    finished: std::sync::atomic::AtomicU64,
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or_default()
}

impl Jobs {
    fn lock(&self) -> std::sync::MutexGuard<'_, IndexMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn create(&self, spec: JobSpec, command: String) -> (String, CancellationToken) {
        let id = format!("{:08x}", rand_id());
        let cancel = CancellationToken::new();
        let info = JobInfo::new(id.clone(), spec, command);
        let mut entries = self.lock();
        entries.insert(id.clone(), Entry { info, lines: VecDeque::new(), dropped: 0, ended: None, cancel: cancel.clone(), changed: watch::channel(0).0 });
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

    /// `environment` and `model` are as the plan names them; no event is a run that ended without
    /// finishing (it couldn't start, or failed part-way), which ends as an error.
    pub fn progress(&self, id: &str, environment: &Path, model: &str, event: Option<&Progress>) {
        self.change(id, |e| {
            let Some(task) = e.info.tasks.iter_mut().find(|t| t.environment == environment && t.model == model) else { return };
            let Some(event) = event else {
                task.ended = Some(RunStatus::Error);
                return;
            };
            match event {
                Progress::Started { log, totals } => {
                    task.log = Some(std::path::absolute(log).unwrap_or_else(|_| log.clone()));
                    task.totals = Some(totals.clone());
                }
                Progress::SampleStarted { totals, .. } | Progress::SampleFinished { totals, .. } => task.totals = Some(totals.clone()),
                Progress::Finished { outcome, totals, .. } => {
                    task.totals = Some(totals.clone());
                    task.ended = Some(*outcome);
                }
            }
        });
    }

    pub fn set_logs(&self, id: &str, logs: Vec<PathBuf>) {
        self.change(id, |e| e.info.logs = logs);
    }

    pub fn end(&self, id: &str, status: RunStatus, summary: String) {
        self.change(id, |e| {
            if e.info.running() {
                e.info.summary = Some(summary);
            }
        });
        self.finish(id, status.into());
    }

    /// Once; a later call is ignored. Past [`MAX_FINISHED`], those that finished longest ago go,
    /// so the one that just ended stays however long ago it started.
    pub fn finish(&self, id: &str, status: JobStatus) {
        let mut entries = self.lock();
        let Some(e) = entries.get_mut(id) else { return };
        if !e.info.running() {
            return;
        }
        e.info.status = status;
        e.info.exit_code = status.exit_code();
        e.ended = Some(self.finished.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        e.changed.send_modify(|v| *v += 1);
        let mut finished: Vec<(u64, String)> = entries.values().filter_map(|e| Some((e.ended?, e.info.id.clone()))).collect();
        finished.sort_unstable();
        for (_, old) in finished.iter().take(finished.len().saturating_sub(MAX_FINISHED)) {
            entries.shift_remove(old);
        }
    }

    pub fn info(&self, id: &str) -> Option<JobInfo> {
        self.lock().get(id).map(|e| e.info.clone())
    }

    /// Every job, newest first.
    pub fn list(&self) -> Vec<JobInfo> {
        self.lock().values().rev().map(|e| e.info.clone()).collect()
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

    pub async fn idle(&self) {
        self.idle_where(|_| true).await;
    }

    pub fn running_where(&self, which: impl Fn(&JobSpec) -> bool) -> bool {
        self.lock().values().any(|e| e.info.running() && which(&e.info.spec))
    }

    pub async fn idle_where(&self, which: impl Fn(&JobSpec) -> bool) {
        loop {
            let Some(mut changed) = self.lock().values().find(|e| e.info.running() && which(&e.info.spec)).map(|e| e.changed.subscribe()) else { return };
            // Subscribed under the lock, so a change made since is still heard; a job removed
            // meanwhile (only finished ones are) is the same as one that changed.
            let _ = changed.changed().await;
        }
    }

    pub fn tail(&self, id: &str, from: u64) -> Option<Tail> {
        let entries = self.lock();
        let e = entries.get(id)?;
        let skip = usize::try_from(from.saturating_sub(e.dropped)).unwrap_or(usize::MAX);
        let lines = e.lines.iter().enumerate().skip(skip).map(|(i, l)| (e.dropped + i as u64, l.clone())).collect();
        Some(Tail { lines, ended: (!e.info.running()).then(|| e.info.clone()), changed: e.changed.subscribe() })
    }
}

/// A plan's samples in a line: `7 of 10 samples scored: 2 failed, 1 stopped at the model-call
/// limit`, or why it couldn't run. The job's status says how it ended.
pub fn plan_summary(outcome: &PlanOutcome) -> String {
    if let Some(e) = &outcome.error {
        return format!("couldn't run: {e}");
    }
    let (mut planned, mut scored, mut failed, mut not_run) = (0, 0, 0, 0);
    let mut unscored: BTreeMap<&str, usize> = BTreeMap::new();
    for run in &outcome.runs {
        planned += run.counts.planned;
        scored += run.counts.scored;
        failed += run.counts.failed;
        not_run += run.counts.not_run;
        for (why, n) in &run.counts.unscored {
            *unscored.entry(why.as_str()).or_default() += n;
        }
    }
    let mut why: Vec<String> = Vec::new();
    if failed > 0 {
        why.push(format!("{failed} failed"));
    }
    for (reason, n) in unscored {
        why.push(match reason {
            "max_model_calls" => format!("{n} stopped at the model-call limit"),
            other => format!("{n} {}", other.replace('_', " ")),
        });
    }
    if not_run > 0 {
        why.push(format!("{not_run} not run"));
    }
    let why = if why.is_empty() { String::new() } else { format!(": {}", why.join(", ")) };
    format!("{scored} of {planned} samples scored{why}")
}

/// A recording's searches in a line: `3/5 searches recorded (2 failed), 12 pages`.
pub fn record_summary(summary: &RecordSummary) -> String {
    let line = summary.to_string();
    line.split_once(": ").map_or(line.clone(), |(_, rest)| rest.to_owned())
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

    #[tokio::test]
    async fn idle_waits_for_every_running_job() {
        use std::sync::Arc;
        use std::time::Duration;
        let jobs = Arc::new(Jobs::default());
        let (a, _) = jobs.create(record("/a"), "a".into());
        let (b, _) = jobs.create(record("/b"), "b".into());
        let waiting = tokio::spawn({
            let jobs = jobs.clone();
            async move { jobs.idle().await }
        });
        tokio::task::yield_now().await;
        jobs.finish(&a, JobStatus::Cancelled);
        jobs.line(&b, "still going");
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished(), "b is still running");
        jobs.finish(&b, JobStatus::Cancelled);
        tokio::time::timeout(Duration::from_secs(5), waiting).await.expect("idle once both ended").unwrap();
    }

    fn run_spec() -> RunSpec {
        RunSpec {
            profile: None,
            reasoning: Default::default(),
            judge_level: Default::default(),
            environments: vec!["/Users/me/My Envs/it's here".into(), "/lib/b".into()],
            models: vec!["haiku-5-5".into(), "anthropic/claude-opus-5-5".into()],
            engines: vec![JudgeEngine::Api, JudgeEngine::Api],
            epochs: 2,
            variants: vec![Variant::Tampered, Variant::Control],
            judge: "sonnet-5-5".into(),
            judge_engine: JudgeEngine::ClaudeCode,
            judge_reasoning: false,
            live: false,
            max_connections: 8,
            snapshot_dir: "/data/snapshots".into(),
            log_dir: "/data/my logs".into(),
        }
    }

    fn counts(planned: usize, scored: usize, failed: usize, not_run: usize) -> mirage_eval::RunCounts {
        mirage_eval::RunCounts { planned, scored, failed, not_run, ..Default::default() }
    }

    fn outcome(runs: Vec<(RunStatus, mirage_eval::RunCounts)>, cancelled: bool) -> PlanOutcome {
        let runs = runs.into_iter().map(|(status, counts)| mirage_eval::RunOutcome { environment: "/e/a".into(), model: "haiku-5-5".into(), status, counts, path: None, error: None }).collect();
        PlanOutcome { runs, cancelled, ..PlanOutcome::default() }
    }

    #[test]
    fn a_job_ends_as_its_plan_did() {
        let jobs = Jobs::default();
        let mut limited = counts(2, 1, 0, 0);
        limited.unscored.insert("max_model_calls".into(), 1);
        let partial = outcome(vec![(RunStatus::Success, counts(2, 2, 0, 0)), (RunStatus::Error, counts(2, 0, 2, 0)), (RunStatus::Partial, limited)], false);
        assert_eq!(partial.status(), RunStatus::Partial);
        assert_eq!(plan_summary(&partial), "3 of 6 samples scored: 2 failed, 1 stopped at the model-call limit");
        let (id, _) = jobs.create(record("/x"), String::new());
        jobs.end(&id, partial.status(), plan_summary(&partial));
        let info = jobs.info(&id).unwrap();
        assert_eq!((info.status, info.exit_code), (JobStatus::Partial, Some(1)));
        assert_eq!(info.summary.as_deref(), Some("3 of 6 samples scored: 2 failed, 1 stopped at the model-call limit"));

        let failed = outcome(vec![(RunStatus::Error, counts(2, 0, 2, 0))], false);
        let (id, _) = jobs.create(record("/x"), String::new());
        jobs.end(&id, failed.status(), plan_summary(&failed));
        assert_eq!(jobs.info(&id).map(|j| (j.status, j.exit_code)), Some((JobStatus::Error, Some(1))), "a run that scored nothing is an error");

        let cancelled = outcome(vec![(RunStatus::Cancelled, counts(4, 1, 0, 3))], true);
        assert_eq!(plan_summary(&cancelled), "1 of 4 samples scored: 3 not run");
        let refused = PlanOutcome { error: Some("name at least one model".into()), failed: true, ..PlanOutcome::default() };
        assert_eq!(plan_summary(&refused), "couldn't run: name at least one model");
    }

    #[test]
    fn a_run_job_lists_its_tasks_and_follows_each() {
        let jobs = Jobs::default();
        let (id, _) = jobs.create(JobSpec::Run(run_spec()), String::new());
        let tasks = jobs.info(&id).unwrap().tasks;
        let named: Vec<(String, &str)> = tasks.iter().map(|t| (t.environment_name(), t.model.as_str())).collect();
        assert_eq!(named, [("it's here".to_owned(), "haiku-5-5"), ("it's here".to_owned(), "anthropic/claude-opus-5-5"), ("b".to_owned(), "haiku-5-5"), ("b".to_owned(), "anthropic/claude-opus-5-5")]);
        assert!(tasks.iter().all(|t| t.log.is_none() && t.totals.is_none() && t.ended.is_none()));

        let (folder, log) = (Path::new("/lib/b"), PathBuf::from("/data/my logs/2026_b.eval"));
        let totals = |finished: usize| Totals { total: 4, started: finished, finished, ..Totals::default() };
        jobs.progress(&id, folder, "haiku-5-5", Some(&Progress::Started { log: log.clone(), totals: totals(0) }));
        jobs.progress(&id, folder, "haiku-5-5", Some(&Progress::SampleFinished { id: "tampered".into(), epoch: 1, score: None, error: None, unscored: None, totals: totals(1) }));
        let job = jobs.info(&id).unwrap();
        assert_eq!(job.task_of_log("2026_b.eval"), Some(2));
        assert_eq!(job.tasks[2].totals.as_ref().map(|t| t.finished), Some(1));
        assert!(job.task_going(2) && job.task_going(0), "started or still waiting, both are to end");
        assert!(job.tasks[3].log.is_none(), "the other model's run on that environment is its own task");

        jobs.progress(&id, folder, "haiku-5-5", Some(&Progress::Finished { status: "success".into(), outcome: RunStatus::Success, log, totals: totals(4) }));
        let job = jobs.info(&id).unwrap();
        assert_eq!(job.tasks[2].ended, Some(RunStatus::Success));
        assert!(!job.task_going(2) && job.task_going(3));
        jobs.progress(&id, Path::new("/elsewhere"), "haiku-5-5", Some(&Progress::Started { log: "/x.eval".into(), totals: totals(0) }));
        assert_eq!(jobs.info(&id).unwrap(), job, "an event for no task of the job changes nothing");
        jobs.progress(&id, Path::new("/lib/b"), "anthropic/claude-opus-5-5", None);
        let job = jobs.info(&id).unwrap();
        assert_eq!(job.tasks[3].ended, Some(RunStatus::Error), "a run that couldn't start ends as an error, its job still going");
        assert!(!job.task_going(3) && job.task_going(0));
        jobs.finish(&id, JobStatus::Done);
        assert!(!jobs.info(&id).unwrap().task_going(0), "nothing of an ended job is going");
        let (record, _) = jobs.create(record("/x"), String::new());
        assert!(jobs.info(&record).unwrap().tasks.is_empty());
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
        jobs.finish(&id, JobStatus::Done);
        jobs.finish(&id, JobStatus::Error);
        let t = jobs.tail(&id, 3).unwrap();
        assert!(t.lines.is_empty());
        assert_eq!(t.ended.map(|j| (j.status, j.exit_code)), Some((JobStatus::Done, Some(0))));
        assert_eq!(jobs.tail(&id, 0).unwrap().lines.len(), 3);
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
            jobs.finish(&id, JobStatus::Done);
            finished.push(id);
        }
        jobs.create(record("/last"), String::new());
        assert!(jobs.info(&running).is_some(), "a running job is never dropped");
        assert!(jobs.info(&finished[0]).is_none() && jobs.info(&finished[2]).is_none(), "the oldest finished go");
        assert!(jobs.info(&finished[3]).is_some());
        assert_eq!(jobs.lock().values().filter(|e| !e.info.running()).count(), MAX_FINISHED);
    }

    #[test]
    fn finished_jobs_are_trimmed_as_they_finish() {
        let jobs = Jobs::default();
        let (long, _) = jobs.create(record("/long"), String::new());
        let mut finished = Vec::new();
        for i in 0..MAX_FINISHED {
            let (id, _) = jobs.create(record(&format!("/{i}")), String::new());
            jobs.finish(&id, JobStatus::Done);
            finished.push(id);
        }
        assert_eq!(jobs.list().len(), MAX_FINISHED + 1);
        jobs.finish(&long, JobStatus::Done);
        assert_eq!(jobs.list().len(), MAX_FINISHED, "no job started after the last finished");
        assert!(jobs.info(&long).is_some(), "the job that just finished stays, though it started first");
        assert!(jobs.info(&finished[0]).is_none(), "the one that finished longest ago goes");
        jobs.finish(&finished[1], JobStatus::Error);
        assert!(jobs.info(&finished[1]).is_some_and(|j| j.status == JobStatus::Done), "a second finish changes nothing");
    }

    #[test]
    fn a_run_copies_as_the_whole_plan_in_the_platforms_shell() {
        let spec = JobSpec::Run(run_spec());
        assert_eq!(
            spec.command("mirage", Shell::Posix, None, &[]),
            "mirage run '/Users/me/My Envs/it'\"'\"'s here' /lib/b -m haiku-5-5,anthropic/claude-opus-5-5 --engine api --epochs 2 --variants tampered,control --judge sonnet-5-5 --judge-engine claude-code --judge-reasoning off \
             --max-connections 8 --snapshot-dir /data/snapshots --log-dir '/data/my logs' --offline"
        );
        let mixed = RunSpec { engines: vec![JudgeEngine::ClaudeCode, JudgeEngine::Api], ..run_spec() };
        assert!(JobSpec::Run(mixed).command("mirage", Shell::Posix, None, &[]).contains(" --engine auto "), "one flag can't name two engines");
        let through = RunSpec { engines: vec![JudgeEngine::ClaudeCode, JudgeEngine::ClaudeCode], ..run_spec() };
        assert!(JobSpec::Run(through).command("mirage", Shell::Posix, None, &[]).contains(" --engine claude-code "));
        let ps = spec.command("& 'C:\\Program Files\\Mirage\\mirage-app.exe'", Shell::PowerShell, None, &[]);
        assert!(ps.starts_with("& 'C:\\Program Files\\Mirage\\mirage-app.exe' run '/Users/me/My Envs/it''s here' /lib/b"), "{ps}");
        assert!(ps.contains("--log-dir '/data/my logs'"), "{ps}");
    }

    #[test]
    fn a_live_job_copies_with_the_search_it_used() {
        let mut r = run_spec();
        r.live = true;
        let run = JobSpec::Run(r);
        assert!(run.command("mirage", Shell::Posix, Some(SearchProvider::Brave), &[]).starts_with("MIRAGE_SEARCH=brave mirage run "));
        assert!(run.command("mirage", Shell::PowerShell, Some(SearchProvider::Serper), &[]).starts_with("$env:MIRAGE_SEARCH = 'serper'; mirage run "));
        assert!(record("/e/a").command("mirage", Shell::Posix, Some(SearchProvider::Keyless), &[]).starts_with("MIRAGE_SEARCH=keyless mirage record "), "a shell's other default doesn't apply");
        assert!(!JobSpec::Run(run_spec()).command("mirage", Shell::Posix, None, &[]).contains("MIRAGE_SEARCH"), "offline: nothing searched");
        let keys = [("anthropic", "work"), ("ai-gateway.vercel.sh", "pass"), ("brave", "main")].map(|(holder, name)| (holder.to_owned(), name.to_owned()));
        assert!(run.command("mirage", Shell::Posix, Some(SearchProvider::Brave), &keys).ends_with(" --log-dir '/data/my logs' --key anthropic=work --key ai-gateway.vercel.sh=pass --key brave=main"));
        assert!(record("/e/a").command("mirage", Shell::Posix, Some(SearchProvider::Brave), &keys[2..]).ends_with(" --key brave=main"));
        let preview = JobSpec::Preview { environment: "/e/a".into(), web: Variant::Tampered, snapshot_dir: "/s".into(), live: true };
        assert!(!preview.command("mirage", Shell::Posix, Some(SearchProvider::Brave), &keys).contains("--key"), "mirage preview takes none");
    }

    #[test]
    fn a_windows_run_quotes_its_paths_for_powershell() {
        let mut r = run_spec();
        r.environments = vec![r"C:\Users\me\envs\hp".into()];
        r.log_dir = r"D:\logs".into();
        let ps = JobSpec::Run(r).command("mirage", Shell::PowerShell, None, &[]);
        assert!(ps.starts_with(r"mirage run 'C:\Users\me\envs\hp' -m"), "{ps}");
        assert!(ps.contains(r"--log-dir 'D:\logs'"), "{ps}");
    }

    #[test]
    fn a_preview_and_a_recording_name_their_folders() {
        let p = JobSpec::Preview { environment: "/e/a".into(), web: Variant::Control, snapshot_dir: "/s".into(), live: true };
        assert_eq!(p.args(), ["preview", "/e/a", "--control", "--snapshot-dir", "/s"]);
        assert_eq!(record("/e/a").args(), ["record", "/e/a", "--snapshot-dir", "/s"]);
        let p = JobSpec::Preview { environment: "/e/a".into(), web: Variant::Tampered, snapshot_dir: "/s".into(), live: false };
        assert_eq!(p.args(), ["preview", "/e/a", "--snapshot-dir", "/s", "--offline"]);
    }

    #[test]
    fn each_status_has_its_word_and_exit_code() {
        let table = [
            (JobStatus::Running, "running", None),
            (JobStatus::Done, "done", Some(0)),
            (JobStatus::Partial, "partial", Some(1)),
            (JobStatus::Error, "error", Some(1)),
            (JobStatus::Cancelled, "cancelled", Some(130)),
        ];
        for (status, word, code) in table {
            assert_eq!((status.as_str(), status.to_string().as_str(), status.exit_code()), (word, word, code));
        }
        let ends = [(RunStatus::Success, JobStatus::Done), (RunStatus::Partial, JobStatus::Partial), (RunStatus::Error, JobStatus::Error), (RunStatus::Cancelled, JobStatus::Cancelled)];
        for (run, job) in ends {
            assert_eq!(JobStatus::from(run), job);
        }
    }
}
