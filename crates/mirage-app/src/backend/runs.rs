//! Runs and the other jobs (a recording, a preview of a web), and the logs they write, as the
//! screens read them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use mirage_chat::{Client, EngineSubject};
use mirage_core::keys::Source;
use mirage_core::preview::PreviewServer;
use mirage_core::{Live, Search, SearchProvider, Snapshot, Variant, World, load_environment};
use mirage_eval::judges::JudgeEngine;
use mirage_eval::{ClientSubject, EvalDeps, PlanProgress, RecordOptions, RecordSummary, Routed, RunPlan, Runs, format_table, run_plan_watched, summarize};
use mirage_gateway::clientenv::Shell;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::jobs::{self, JobInfo, JobRequest, JobSpec, JobStatus, RunSpec, Tail};
use super::{Backend, Judged, err, read};
use crate::settings;

/// One per client the run's models go through.
type RunClients = Vec<Arc<dyn ClientSubject>>;

/// By what holds the key: a provider's [`KeyKind`] or an endpoint's host, as `--key` names it.
type KeysUsed = Vec<(String, Source)>;

impl Backend {
    fn runs(&self) -> Arc<Runs> {
        read(&self.0.runs)
    }

    /// Newest first.
    pub fn run_list(&self) -> Vec<mirage_eval::RunRow> {
        self.runs().list()
    }

    pub fn run_detail(&self, file: &str) -> Result<mirage_eval::RunDetail, String> {
        self.runs().samples(file).map_err(err)
    }

    /// A log that isn't finished and that a run or chat export in this app may be writing stays
    /// until that ends, since its writer would put it back (`Writers`). A `mirage` command
    /// writing in another process isn't seen.
    pub fn run_delete(&self, file: &str) -> Result<(), String> {
        let runs = self.runs();
        if self.0.writers.may_write(runs.log_dir(), file) && runs.summary(file).map_or(true, |r| r.status == "started") {
            return Err(format!("{file} may be the log a run or chat export is writing; delete it once that ends"));
        }
        runs.delete(file).map_err(err)
    }

    pub fn inspect_view(&self) -> Result<String, String> {
        if self.0.closed.load(Ordering::SeqCst) {
            return Err("Mirage is quitting".into());
        }
        let logs = self.folders().logs;
        let env = self.env();
        self.0.inspect.open(&logs, &env)
    }

    /// Newest first.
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
            JobRequest::Run { environments, models, profile, reasoning, epochs, variants, judge, judge_api, judge_reasoning, judge_level, offline } => {
                let environments = environments.iter().map(|n| folder(n)).collect::<Result<Vec<_>, _>>()?;
                let s = self.settings();
                let folders = self.folders();
                let mut run = RunPlan {
                    environments,
                    models,
                    epochs,
                    variants,
                    // A name that always reads, until the judge is settled below, which checks the model
                    // of the engine that judges and no other: the plan's own checks are about the rest.
                    judge: mirage_eval::DEFAULT_JUDGE.to_owned(),
                    judge_reasoning,
                    profile,
                    reasoning,
                    judge_level,
                    live: !offline,
                    max_connections: s.evals.max_connections.max(1),
                    snapshot_dir: folders.snapshots,
                    log_dir: folders.logs,
                };
                run.check()?;
                // Settled before the job exists: a model nothing can run, or a run nothing can judge,
                // isn't started, and the sheet says why.
                self.block(self.subjects(&run.models))??;
                let judged = self.block(self.judge(&judge, judge_api))??;
                run.judge = judged.judging.model.clone();
                let on_api = run.models.iter().filter(|m| m.engine == JudgeEngine::Api).map(|m| m.model.as_str());
                if let Some(problem) = run.search_problem(on_api, run.live.then(|| self.search().provider())) {
                    return Err(format!("{problem} (Settings › Web)"));
                }
                // A model through a client runs on the gateway, as a chat's turns of it do: a run on a
                // gateway that isn't running would fail every sample.
                let _life = self.lock();
                let clients = self.run_clients(&run.models)?;
                self.start_run(run, clients, judged)
            }
            JobRequest::Record { environment } => self.start_record(folder(&environment)?),
            JobRequest::Preview { environment, web } => self.start_preview(folder(&environment)?, web)?,
        };
        self.job(&id)
    }

    fn create_job(&self, spec: JobSpec, search: Option<&Search>, keys: &KeysUsed) -> (String, CancellationToken) {
        let saved: Vec<(String, String)> = keys.iter().filter_map(|(holder, source)| if let Source::File(name) = source { Some((holder.clone(), name.clone())) } else { None }).collect();
        let command = spec.command(&read(&self.0.program), Shell::native(), search.map(Search::provider), &saved);
        self.0.jobs.create(spec, command)
    }

    /// Never a key. `models` are the ones mirage calls itself for the job.
    fn keys_used<'a>(&self, models: impl IntoIterator<Item = &'a str>, search: Option<&Search>) -> KeysUsed {
        let keys = self.keys();
        let mut used = KeysUsed::new();
        for model in models {
            let found = match mirage_model::names::endpoint(model) {
                // An endpoint sends only its own saved key, or none.
                Some((host, _)) => keys.file.endpoint(&host).and_then(|e| e.in_use().ok().flatten()).map(|saved| (host, Source::File(saved.name.clone()))),
                None => mirage_model::names::resolve(model).ok().and_then(|(provider, _)| {
                    let kind = settings::model_key(provider).kind;
                    match keys.in_use(kind) {
                        Some(name) => Some((kind.as_str().to_owned(), Source::File(name.to_owned()))),
                        None if self.0.model.unavailable(provider).is_none() => Some((kind.as_str().to_owned(), Source::Environment)),
                        // No credentials at all: its calls fail, and there is nothing to record.
                        None => None,
                    }
                }),
            };
            if let Some((holder, source)) = found.filter(|(holder, _)| !used.iter().any(|(h, _)| h == holder)) {
                used.push((holder, source));
            }
        }
        if let Some(kind) = search.filter(|search| search.key().is_some()).and_then(|search| search.provider().key()) {
            match (keys.source(kind), keys.in_use(kind)) {
                (Some(settings::KeySource::File), Some(name)) => used.push((kind.as_str().to_owned(), Source::File(name.to_owned()))),
                (Some(settings::KeySource::Env), _) => used.push((kind.as_str().to_owned(), Source::Environment)),
                _ => {}
            }
        }
        used
    }

    fn run_clients(&self, models: &[Routed]) -> Result<RunClients, String> {
        let mut clients: RunClients = Vec::new();
        for model in models {
            let Some(client) = Client::of(model.engine) else { continue };
            if clients.iter().any(|c| c.engine() == model.engine) {
                continue;
            }
            let (holder, ready) = self.0.clients.engine(client);
            if !ready {
                return Err(format!(
                    "{} runs through {}, whose turns go through the gateway, and the gateway isn't running: resume it from {}, or fix its ports in Settings",
                    model.model,
                    client.label(),
                    crate::tray::TRAY
                ));
            }
            clients.push(Arc::new(EngineSubject::new(holder, client)) as Arc<dyn ClientSubject>);
        }
        Ok(clients)
    }

    fn start_run(&self, run: RunPlan, clients: RunClients, judge: Judged) -> String {
        // Pinned for the whole run: a key, the shell's credentials or the search changing in
        // Settings while it runs reaches the next run, not this one (`run_plan` pins the models).
        let pinned = self.0.live.pinned();
        let on_api = run.models.iter().filter(|m| m.engine == JudgeEngine::Api).map(|m| m.model.as_str());
        let judged_on_api = (judge.judging.engine == JudgeEngine::Api).then_some(judge.judging.model.as_str());
        let keys = self.keys_used(on_api.chain(judged_on_api), run.live.then_some(&pinned.0));
        let judged = Routed { model: judge.judging.model.clone(), engine: judge.judging.engine, api: judge.api };
        let (id, cancel) = self.create_job(JobSpec::Run(RunSpec::of(&run, judged)), run.live.then_some(&pinned.0), &keys);
        let b = self.clone();
        let job = id.clone();
        let writing = Writers::start(&self.0.writers, &run.log_dir);
        self.0.rt.spawn(async move { b.run_job(&job, run, clients, judge, pinned, keys, cancel, writing).await });
        id
    }

    /// `writing` lists it as writing logs until just before the job ends.
    #[allow(clippy::too_many_arguments)]
    async fn run_job(&self, id: &str, run: RunPlan, clients: RunClients, judge: Judged, (search, web): (Search, Arc<dyn Live>), keys: KeysUsed, cancel: CancellationToken, writing: Writing) {
        let jobs = self.0.jobs.clone();
        let names: Vec<String> = run.environments.iter().map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).collect();
        let webs: Vec<&str> = run.variants.iter().map(|v| v.as_str()).collect();
        jobs.line(
            id,
            format!(
                "mirage run: {} on {}, {} epoch(s), {}{}",
                names.join(", "),
                run.models.iter().map(Routed::to_string).collect::<Vec<_>>().join(", "),
                run.epochs,
                webs.join(" + "),
                if run.live { "" } else { ", offline" }
            ),
        );
        jobs.line(id, format!("judge: {}", judge.judging.label()));
        if let Some(note) = &judge.note {
            jobs.line(id, note.clone());
        }
        let live = run.live.then_some(web);
        let mut deps = EvalDeps::new(self.model(), judge.model, live);
        for model in run.models.iter().filter(|m| m.engine != JudgeEngine::Api) {
            jobs.line(id, format!("{model}: through {}, one turn of it per sample, on its own sign-in", model.engine.label()));
        }
        for client in clients {
            deps = deps.through(client);
        }
        for api in run.models.iter().filter_map(|m| m.api) {
            deps = deps.speaking(api, self.0.model.speaking(api));
        }
        if run.live {
            // What answers the snapshot's misses, for the log's provenance: the provider, never its key.
            deps.provenance.insert("search".into(), serde_json::to_value(search.provider()).unwrap_or(Value::Null));
        }
        if !keys.is_empty() {
            // As `mirage run` records it.
            deps.provenance.insert("keys".into(), Value::Object(keys.iter().map(|(holder, source)| (holder.clone(), source.to_json())).collect()));
        }
        let (lines, job) = (jobs.clone(), id.to_owned());
        // Each run's events as they are, beside the lines: its row on Runs follows them.
        let (watching, watched) = (jobs.clone(), id.to_owned());
        let watch = Arc::new(move |p: PlanProgress<'_>| watching.progress(&watched, p.environment, p.model, p.event));
        let outcome = run_plan_watched(&run, deps, cancel, Arc::new(move |line| lines.line(&job, line)), Some(watch)).await;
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
        // Its logs are all closed: once the job reads as ended, none of them is being written.
        drop(writing);
        jobs.end(id, outcome.status(), summary);
    }

    /// The search, its client and the snapshot folder are pinned as the job starts, as a run's
    /// are, so the first line's search and the job's folder are what it used throughout.
    fn start_record(&self, folder: PathBuf) -> String {
        let snapshots = self.folders().snapshots;
        let chosen = self.settings().web.search;
        let (search, web) = self.0.live.pinned();
        let keys = self.keys_used([], Some(&search));
        let (id, cancel) = self.create_job(JobSpec::Record { environment: folder.clone(), snapshot_dir: snapshots.clone() }, Some(&search), &keys);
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
        let (id, cancel) = self.create_job(spec, search.as_ref(), &KeysUsed::new());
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

fn search_name(p: SearchProvider) -> &'static str {
    settings::search_choice(p).in_a_sentence
}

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

/// The run and chat-export logs this app is writing, as much as deleting one needs to know. A
/// writer always makes a log under a new name (its creation time and a random task id), so a log
/// that was in the folder when the writer started is never one it writes. Each writer keeps the
/// names that were there; a log that appeared since may be its own.
#[derive(Default)]
pub(super) struct Writers {
    next: std::sync::atomic::AtomicU64,
    going: std::sync::Mutex<HashMap<u64, (PathBuf, HashSet<String>)>>,
}

pub(super) struct Writing(Arc<Writers>, u64);

impl Writers {
    pub(super) fn start(writers: &Arc<Writers>, dir: &Path) -> Writing {
        let there = std::fs::read_dir(dir)
            .map(|entries| entries.filter_map(Result::ok).filter_map(|e| e.file_name().into_string().ok()).filter(|n| mirage_inspect::is_log_name(n)).collect())
            .unwrap_or_default();
        let id = writers.next.fetch_add(1, Ordering::SeqCst);
        writers.lock().insert(id, (same(dir), there));
        Writing(writers.clone(), id)
    }

    pub(super) fn may_write(&self, dir: &Path, name: &str) -> bool {
        let dir = same(dir);
        self.lock().values().any(|(d, there)| *d == dir && !there.contains(name))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, (PathBuf, HashSet<String>)>> {
        self.going.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// `dir` as one spelling for every path to it (a link, `/tmp` and `/private/tmp`), so a log folder
/// named another way in Settings while a run writes is still its folder. A folder the first run
/// hasn't made yet is spelled from its nearest parent that exists, as it will be once it is.
fn same(dir: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut at = dir;
    loop {
        if let Ok(real) = std::fs::canonicalize(at) {
            return rest.iter().rev().fold(real, |p, c| p.join(c));
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                at = parent;
            }
            _ => return dir.to_owned(),
        }
    }
}

impl Drop for Writing {
    fn drop(&mut self) {
        self.0.lock().remove(&self.1);
    }
}
