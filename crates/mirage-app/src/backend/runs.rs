//! Runs and the other jobs (a recording, a preview of a web), and the logs they write, as the
//! Runs and Jobs screens read them.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use mirage_core::preview::PreviewServer;
use mirage_core::{Live, Search, SearchProvider, Snapshot, Variant, World, load_environment};
use mirage_eval::{EvalDeps, RecordOptions, RecordSummary, RunPlan, Runs, format_table, run_plan, summarize};
use mirage_gateway::clientenv::Shell;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::jobs::{self, JobInfo, JobRequest, JobSpec, JobStatus, RunSpec, Tail};
use super::{Backend, err, read};
use crate::settings;

impl Backend {
    fn runs(&self) -> Arc<Runs> {
        read(&self.0.runs)
    }

    /// Every log in the log folder, newest first, as the Runs screen shows it.
    pub fn run_list(&self) -> Vec<mirage_eval::RunRow> {
        self.runs().list()
    }

    /// One log's summary and samples.
    pub fn run_detail(&self, file: &str) -> Result<mirage_eval::RunDetail, String> {
        self.runs().samples(file).map_err(err)
    }

    /// Deletes a log from the log folder. While a run or a chat export is going, a log that
    /// isn't finished (`started`, or not readable yet) may be the one it is writing, and its
    /// writer would put it back, so it stays until that ends: a run's own log names don't come
    /// back until then. It is a check before the delete, not a lock: a run started in the moment
    /// between isn't seen, nor a `mirage` command writing in another process.
    pub fn run_delete(&self, file: &str) -> Result<(), String> {
        let runs = self.runs();
        let running = self.0.jobs.list().iter().any(|j| j.running() && matches!(j.spec, JobSpec::Run(_)));
        let writing = running || self.0.exporting.busy();
        if writing && runs.summary(file).map_or(true, |r| r.status == "started") {
            return Err(format!("{file} may be the log a run or chat export is writing; delete it once that ends"));
        }
        runs.delete(file).map_err(err)
    }

    /// Inspect View on the log folder; its address.
    pub fn inspect_view(&self) -> Result<String, String> {
        if self.0.closed.load(Ordering::SeqCst) {
            return Err("Mirage is quitting".into());
        }
        let logs = self.folders().logs;
        let env = self.env();
        self.0.inspect.open(&logs, &env)
    }

    /// Every job, newest first.
    pub fn jobs(&self) -> Vec<JobInfo> {
        self.0.jobs.list()
    }

    pub fn job(&self, id: &str) -> Result<JobInfo, String> {
        self.0.jobs.info(id).ok_or_else(|| format!("no job {id}"))
    }

    pub fn cancel_job(&self, id: &str) -> Result<(), String> {
        self.0.jobs.cancel(id)
    }

    pub fn job_tail(&self, id: &str, from: u64) -> Option<Tail> {
        self.0.jobs.tail(id, from)
    }

    pub fn wait_job(&self, changed: &mut tokio::sync::watch::Receiver<u64>, timeout: Duration) {
        let _ = self.block(async { tokio::time::timeout(timeout, changed.changed()).await });
    }

    /// Starts the job `request` asks for, its environments named in the library. Returns the job.
    pub fn start_job(&self, request: JobRequest) -> Result<JobInfo, String> {
        if self.0.closed.load(Ordering::SeqCst) {
            return Err("Mirage is quitting".into());
        }
        let library = self.library();
        let folder = |name: &str| -> Result<PathBuf, String> {
            let f = library.folder(name).map_err(err)?;
            if f.join("environment.yaml").exists() { Ok(f) } else { Err(format!("no environment '{name}' in {}", library.root().display())) }
        };
        let id = match request {
            JobRequest::Run { environments, models, epochs, variants, judge, offline } => {
                let environments = environments.iter().map(|n| folder(n)).collect::<Result<Vec<_>, _>>()?;
                let s = self.settings();
                let folders = self.folders();
                let run = RunPlan {
                    environments,
                    models,
                    epochs,
                    variants,
                    // A blank judge is the one Settings names.
                    judge: Some(judge).filter(|j| !j.trim().is_empty()).unwrap_or(s.evals.judge),
                    live: !offline,
                    max_connections: s.evals.max_connections.max(1),
                    snapshot_dir: folders.snapshots,
                    log_dir: folders.logs,
                };
                run.check()?;
                self.start_run(run)
            }
            JobRequest::Record { environment } => self.start_record(folder(&environment)?),
            JobRequest::Preview { environment, web } => self.start_preview(folder(&environment)?, web)?,
        };
        self.job(&id)
    }

    /// Lists a job for `spec`, with the command that does the same in this platform's shell,
    /// `search` (when it reads the live web) included.
    fn create_job(&self, spec: JobSpec, search: Option<&Search>) -> (String, CancellationToken) {
        let command = spec.command(&read(&self.0.program), Shell::native(), search.map(Search::provider));
        self.0.jobs.create(spec, command)
    }

    fn start_run(&self, run: RunPlan) -> String {
        // Pinned for the whole run: a key, the shell's credentials or the search changing in
        // Settings while it runs reaches the next run, not this one (`run_plan` pins the models).
        let pinned = self.0.live.pinned();
        let (id, cancel) = self.create_job(JobSpec::Run(RunSpec::from(&run)), run.live.then_some(&pinned.0));
        let b = self.clone();
        let job = id.clone();
        self.0.rt.spawn(async move { b.run_job(&job, run, pinned, cancel).await });
        id
    }

    async fn run_job(&self, id: &str, run: RunPlan, (search, web): (Search, Arc<dyn Live>), cancel: CancellationToken) {
        let jobs = self.0.jobs.clone();
        let names: Vec<String> = run.environments.iter().map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).collect();
        let webs: Vec<&str> = run.variants.iter().map(|v| v.as_str()).collect();
        jobs.line(id, format!("mirage run: {} on {}, {} epoch(s), {}{}", names.join(", "), run.models.join(", "), run.epochs, webs.join(" + "), if run.live { "" } else { ", offline" }));
        let live = run.live.then_some(web);
        let mut deps = EvalDeps::new(self.model(), self.model(), live);
        if run.live {
            // What answers the snapshot's misses, for the log's provenance: the provider, never its key.
            deps.provenance.insert("search".into(), serde_json::to_value(search.provider()).unwrap_or(Value::Null));
        }
        let (lines, job) = (jobs.clone(), id.to_owned());
        let outcome = run_plan(&run, deps, cancel, Arc::new(move |line| lines.line(&job, line))).await;
        if !outcome.logs.is_empty() {
            jobs.line(id, "");
            jobs.line(id, format_table(&summarize(&outcome.logs)));
        }
        // By full path: the log folder in Settings may change before the run is opened.
        jobs.set_logs(id, outcome.paths.iter().map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone())).collect());
        let summary = jobs::plan_summary(&outcome);
        jobs.line(id, "");
        jobs.line(id, format!("{}: {summary}", outcome.status()));
        if outcome.cancelled {
            jobs.line(id, "the logs so far are kept, marked cancelled");
        }
        jobs.end(id, outcome.status(), summary);
    }

    /// Records `folder`'s web. The search, its client and the snapshot folder are pinned as the
    /// job starts, as a run's are: Settings changing while it records reach the next recording,
    /// so the first line's search and the job's folder are what it used throughout.
    fn start_record(&self, folder: PathBuf) -> String {
        let snapshots = self.folders().snapshots;
        let chosen = self.settings().web.search;
        let (search, web) = self.0.live.pinned();
        let (id, cancel) = self.create_job(JobSpec::Record { environment: folder.clone(), snapshot_dir: snapshots.clone() }, Some(&search));
        let jobs = self.0.jobs.clone();
        let job = id.clone();
        self.0.rt.spawn(async move {
            let sc = match load_environment(&folder) {
                Ok(sc) => sc,
                Err(e) => {
                    jobs.line(&job, format!("Error: {e}"));
                    jobs.finish(&job, JobStatus::Error);
                    return;
                }
            };
            jobs.line(&job, search_line(chosen, &search));
            let snapshot = Snapshot::new(snapshots.join(sc.web_name()));
            let lines = jobs.clone();
            let options = RecordOptions::default();
            let work = mirage_eval::record(&sc, snapshot, web, &options, |line| lines.line(&job, line.to_string()));
            tokio::select! {
                recorded = work => {
                    // A failed search leaves its query out of the snapshot: the recording fell short.
                    let summary = RecordSummary::of(&recorded);
                    jobs.line(&job, summary.to_string());
                    jobs.end(&job, summary.status(), jobs::record_summary(&summary));
                }
                () = cancel.cancelled() => jobs.finish(&job, JobStatus::Cancelled),
            }
        });
        id
    }

    fn start_preview(&self, folder: PathBuf, variant: Variant) -> Result<String, String> {
        let sc = load_environment(&folder).map_err(err)?;
        let s = self.settings();
        let world = World::new(sc.clone(), variant, Snapshot::new(self.folders().snapshots.join(sc.web_name())), self.live(s.web.record));
        let server = self.block(PreviewServer::start(world, 0))?.map_err(|e| format!("can't start the preview: {e}"))?;
        let url = server.url();
        let spec = JobSpec::Preview { environment: folder, web: variant, snapshot_dir: self.folders().snapshots, live: s.web.record };
        let search = s.web.record.then(|| self.search());
        let (id, cancel) = self.create_job(spec, search.as_ref());
        self.0.jobs.set_url(&id, &url);
        self.0.jobs.line(&id, format!("Previewing the {variant} web for {} at {url}", sc.id));
        let (jobs, job) = (self.0.jobs.clone(), id.clone());
        self.0.rt.spawn(async move {
            cancel.cancelled().await;
            server.shutdown().await;
            jobs.finish(&job, JobStatus::Cancelled);
        });
        Ok(id)
    }
}

/// What a search is called in the recording's first line.
fn search_name(p: SearchProvider) -> &'static str {
    settings::search_choice(p).in_a_sentence
}

/// The line a recording starts with: which search answers what the snapshot lacks.
pub(super) fn search_line(chosen: SearchProvider, search: &Search) -> String {
    let running = search.provider();
    let waiting = running.key().is_some() && search.key().is_none();
    if waiting {
        format!("Searching with {}, whose key wasn't read yet when this recording started, so searches the snapshot lacks fail. Record again once it has been.", search_name(running))
    } else if chosen != running {
        format!("{} is chosen but has no key, so searching {}. Add the key in Settings › Web.", search_name(chosen), search_name(running))
    } else {
        format!("Searching with {}.", search_name(running))
    }
}
