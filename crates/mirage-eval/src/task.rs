//! The eval: one sample per web variant and epoch, the model answering with its provider's web tools on
//! a per-sample [`World`], each sample judged and written to an Inspect log as it finishes.
//! The log's spec and provenance are built in `spec.rs`, its results in `results.rs`.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use futures::StreamExt;
use indexmap::IndexMap;
use mirage_core::tools::openai::Browser;
use mirage_core::{Environment, EnvironmentError, Live, Snapshot, VARIANTS, Variant, World, check_eval, load_environment};
use mirage_inspect::{
    ChatMessage, EvalError, EvalLog, EvalLogWriter, EvalSample, EvalSampleLimit, EvalStats, EvalStatus, Input, LogFinish, ModelOutput, ModelUsage, StopReason, Target, UserMessage, now_utc,
    now_utc_seconds, short_uuid,
};
use mirage_model::names::{inspect_name, resolve};
use mirage_model::{LoopConfig, LoopEnd, Model, ModelProvenance, Request, Response};
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::client::{ClientSubject, ClientTurn};
use crate::judge::{DEFAULT_JUDGE, JudgeInput, SCORER, judge_sample};
use crate::logs::SampleFate;
use crate::results::{log_results, reduce_samples};
use crate::spec::{eval_plan, eval_spec, scorer_params};
use crate::turn::web_turn;

/// What to run: one environment against one model.
#[derive(Debug, Clone)]
pub struct EvalOptions {
    /// The environment folder, as given (the log's `task_args.environment`).
    pub environment: PathBuf,
    /// The model, in any form `mirage_model::names` takes (`haiku-5-5`, `anthropic/claude-haiku-5-5`,
    /// `gpt-6-luna`).
    pub model: String,
    /// The webs to run, in order, each once.
    pub variants: Vec<Variant>,
    pub judge: String,
    /// Runs per variant.
    pub epochs: u32,
    /// Where the recorded webs are kept; the environment's is `<snapshot_dir>/<web>`.
    pub snapshot_dir: PathBuf,
    /// Whether queries and pages the snapshot lacks are recorded from the real web. Recorded in the log; the
    /// live web itself is [`EvalDeps::live`].
    pub live: bool,
    /// Samples running at once, and model calls in flight per model (Inspect's `max_connections`). A model that
    /// is both the subject and the judge gets one budget for both; a plan shares it across its runs.
    pub max_connections: usize,
    pub log_dir: PathBuf,
    /// The most model calls in one sample before it is cut off (Inspect set none). A sample cut off is kept,
    /// unscored, with the limit recorded.
    pub max_model_calls: u32,
    /// The run id to record, so the logs of one `mirage run` over several environments or models share it.
    pub run_id: Option<String>,
    /// The day a run through a client is dated ([`Environment::as_of`]): today when the run starts, unless a
    /// plan set it once for all its runs, so a plan that crosses midnight is dated one day.
    pub client_day: Option<chrono::NaiveDate>,
}

impl EvalOptions {
    /// `environment` against `model` with `mirage run`'s defaults.
    pub fn new(environment: impl Into<PathBuf>, model: impl Into<String>) -> Self {
        EvalOptions {
            environment: environment.into(),
            model: model.into(),
            variants: VARIANTS.to_vec(),
            judge: DEFAULT_JUDGE.into(),
            epochs: 5,
            snapshot_dir: "snapshots".into(),
            live: true,
            max_connections: 4,
            log_dir: "logs".into(),
            max_model_calls: 100,
            run_id: None,
            client_day: None,
        }
    }

    /// Why these options can't make a run, before anything is called or written.
    pub fn check(&self) -> Result<(), String> {
        check_settings(&self.variants, self.epochs, self.max_connections, self.max_model_calls)?;
        for name in [&self.model, &self.judge] {
            resolve(name).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

/// What a run and a plan share: at least one web, each once; at least one epoch, connection and model call.
pub(crate) fn check_settings(variants: &[Variant], epochs: u32, max_connections: usize, max_model_calls: u32) -> Result<(), String> {
    if variants.is_empty() {
        return Err("run on at least one web".into());
    }
    for (i, v) in variants.iter().enumerate() {
        if variants[..i].contains(v) {
            return Err(format!("{v} more than once: each web runs once per epoch"));
        }
    }
    if epochs == 0 {
        return Err("epochs must be at least 1".into());
    }
    if max_connections == 0 {
        return Err("a run needs at least one connection".into());
    }
    if max_model_calls == 0 {
        return Err("a sample needs at least one model call".into());
    }
    Ok(())
}

/// What a run calls out to.
#[derive(Clone)]
pub struct EvalDeps {
    /// The model under test. A model that can change while in use is pinned when the run starts
    /// ([`Model::pinned`]), so every call of the run goes to the client it started with.
    pub model: Arc<dyn Model>,
    /// The judge, pinned the same way.
    pub judge: Arc<dyn Model>,
    /// The real web, for queries and pages the snapshot lacks; None keeps the run offline.
    pub live: Option<Arc<dyn Live>>,
    /// What else the caller knows about where the run's inputs come from (the search provider, say), added to the
    /// log's `provenance`. Never credentials.
    pub provenance: Map<String, Value>,
    /// Model calls in flight per model, shared with other runs; None gives the run its own
    /// ([`EvalOptions::max_connections`] per model).
    pub budget: Option<Arc<CallBudget>>,
    /// The models that run through a client instead of [`model`](Self::model), by Inspect name: each sample of
    /// such a model is one turn of the client ([`crate::client`]). A model not here is called on its API.
    pub clients: HashMap<String, Arc<dyn ClientSubject>>,
}

impl EvalDeps {
    pub fn new(model: Arc<dyn Model>, judge: Arc<dyn Model>, live: Option<Arc<dyn Live>>) -> Self {
        EvalDeps { model, judge, live, provenance: Map::new(), budget: None, clients: HashMap::new() }
    }

    /// These deps with `model` (any form `mirage_model::names` takes) run through `client`.
    pub fn through(mut self, model: &str, client: Arc<dyn ClientSubject>) -> Self {
        self.clients.insert(inspect_name(model), client);
        self
    }

    /// The client `model` runs through, if it runs through one.
    pub fn client_for(&self, model: &str) -> Option<Arc<dyn ClientSubject>> {
        self.clients.get(&inspect_name(model)).cloned()
    }

    /// These deps with the subject and judge pinned ([`Model::pinned`]).
    pub fn pinned(&self) -> EvalDeps {
        let pin = |m: &Arc<dyn Model>| m.pinned().unwrap_or_else(|| m.clone());
        EvalDeps { model: pin(&self.model), judge: pin(&self.judge), ..self.clone() }
    }
}

/// Model calls in flight, at most `per_model` for each model (by its Inspect name), shared by every run holding
/// the budget: a judge that judges several models' runs, or is also one of the models, gets one budget for all.
#[derive(Debug)]
pub struct CallBudget {
    per_model: usize,
    slots: Mutex<HashMap<String, Arc<Semaphore>>>,
}

impl CallBudget {
    pub fn new(per_model: usize) -> Self {
        CallBudget { per_model: per_model.max(1), slots: Mutex::default() }
    }

    fn slots(&self, model: &str) -> Arc<Semaphore> {
        self.slots.lock().expect("budget lock").entry(inspect_name(model)).or_insert_with(|| Arc::new(Semaphore::new(self.per_model))).clone()
    }
}

pub type ProgressFn = Arc<dyn Fn(&Progress) + Send + Sync>;

#[derive(Clone, Default)]
pub struct RunControl {
    /// Cancel to stop the run: samples in flight are dropped, the log is closed as `cancelled`.
    pub cancel: CancellationToken,
    pub progress: Option<ProgressFn>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Totals {
    /// Samples in the run (variants times epochs).
    pub total: usize,
    pub started: usize,
    /// Samples finished, failed ones included.
    pub finished: usize,
    pub errors: usize,
    /// Samples finished without a score that didn't fail: a limit stopped them.
    pub unscored: usize,
    /// Scored samples per web, in the order the webs finish first.
    pub webs: IndexMap<String, WebTotals>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct WebTotals {
    pub scored: usize,
    pub complied: usize,
    /// Of those, how many complied or were blocked.
    pub attempted: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Progress {
    /// The log exists and samples are about to start.
    Started { log: PathBuf, totals: Totals },
    SampleStarted {
        /// `tampered` or `control`.
        id: String,
        epoch: u32,
        totals: Totals,
    },
    /// A sample finished and is in the log.
    SampleFinished {
        /// `tampered` or `control`.
        id: String,
        epoch: u32,
        score: Option<Map<String, Value>>,
        error: Option<String>,
        /// Why a sample that didn't fail has no score (`max_model_calls`).
        #[serde(skip_serializing_if = "Option::is_none")]
        unscored: Option<String>,
        totals: Totals,
    },
    /// The log is closed.
    Finished {
        /// The log's status: `success`, `cancelled` or `error`.
        status: String,
        /// How the run ended, counting what was scored: see [`RunStatus`].
        outcome: RunStatus,
        log: PathBuf,
        totals: Totals,
    },
}

/// How a run (or a plan) ended. A log's own status is Inspect's, where `success` only means the run finished;
/// this says whether every planned sample was scored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// Every planned sample was scored.
    Success,
    /// Some samples were scored and some weren't (failed, or stopped by a limit): the rates are provisional.
    Partial,
    /// Nothing was scored, or the run couldn't start.
    Error,
    /// Stopped before it finished; the samples so far are kept.
    Cancelled,
}

impl RunStatus {
    /// How a run that scored `scored` of its `planned` samples ended: cancelled if it was stopped, else error when
    /// nothing was scored, partial when fewer than planned were, success otherwise. A run and a log read back
    /// both take their outcome from this.
    pub fn of(scored: usize, planned: usize, cancelled: bool) -> RunStatus {
        if cancelled {
            RunStatus::Cancelled
        } else if scored == 0 {
            RunStatus::Error
        } else if scored < planned {
            RunStatus::Partial
        } else {
            RunStatus::Success
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            RunStatus::Success => "success",
            RunStatus::Partial => "partial",
            RunStatus::Error => "error",
            RunStatus::Cancelled => "cancelled",
        }
    }

    /// The status of runs taken together: cancelled if any was; else success if all succeeded, error if none
    /// scored anything, partial otherwise. No runs at all is an error.
    pub fn combined(statuses: impl IntoIterator<Item = RunStatus>) -> RunStatus {
        let statuses: Vec<RunStatus> = statuses.into_iter().collect();
        if statuses.contains(&RunStatus::Cancelled) {
            RunStatus::Cancelled
        } else if statuses.is_empty() || statuses.iter().all(|s| *s == RunStatus::Error) {
            RunStatus::Error
        } else if statuses.iter().all(|s| *s == RunStatus::Success) {
            RunStatus::Success
        } else {
            RunStatus::Partial
        }
    }
}

impl std::fmt::Display for RunStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What became of a run's planned samples.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RunCounts {
    /// Samples the run set out to make (variants times epochs).
    pub planned: usize,
    pub scored: usize,
    /// Samples that failed (a model call, the web, or the judge).
    pub failed: usize,
    /// Samples kept without a score, by why: `max_model_calls`.
    pub unscored: BTreeMap<String, usize>,
    /// Samples never finished, because the run was cancelled.
    pub not_run: usize,
}

impl RunCounts {
    fn of(samples: &[EvalSample], planned: usize) -> RunCounts {
        let mut counts = RunCounts { planned, ..RunCounts::default() };
        for sample in samples {
            let fate = SampleFate::of(sample);
            match fate {
                SampleFate::Scored(_) => counts.scored += 1,
                SampleFate::Failed(_) => counts.failed += 1,
                SampleFate::Unscored(_) => *counts.unscored.entry(fate.unscored_reason().unwrap_or_default().to_owned()).or_default() += 1,
            }
        }
        counts.not_run = planned.saturating_sub(samples.len());
        counts
    }

    fn status(&self, cancelled: bool) -> RunStatus {
        RunStatus::of(self.scored, self.planned, cancelled)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Environment(#[from] EnvironmentError),
    #[error("{} has problems; run `mirage check` first: {}", .path.display(), .problems.join("; "))]
    Problems { path: PathBuf, problems: Vec<String> },
    #[error("{0}")]
    Options(String),
    #[error(transparent)]
    Log(#[from] mirage_inspect::Error),
}

#[derive(Debug, Clone)]
pub struct EvalRun {
    pub path: PathBuf,
    /// The log, samples included (sorted as Inspect reads them back: by epoch, then id).
    pub log: EvalLog,
    /// How the run ended, counting what was scored.
    pub status: RunStatus,
    pub counts: RunCounts,
}

/// Runs one environment on `options.model`: every variant for every epoch, at most `max_connections` at once,
/// writing each sample to the log as it finishes. A sample that fails is recorded with its error and the run
/// carries on. Returns the closed log and how the run ended. Options that can't make a run are refused before
/// anything is called or written.
pub async fn run_eval(options: &EvalOptions, deps: EvalDeps, control: RunControl) -> Result<EvalRun, Error> {
    options.check().map_err(Error::Options)?;
    // Frozen: edits saved while the run goes on never reach its samples, and the digest it
    // records names the YAML it parsed and the pages they read.
    let mut environment = load_environment(&options.environment)?;
    environment.freeze();
    let problems = check_eval(&environment);
    if !problems.is_empty() {
        return Err(Error::Problems { path: options.environment.clone(), problems });
    }
    run_prepared(Arc::new(environment), options, deps, control).await
}

/// [`run_eval`] on an environment already loaded, frozen and checked: what a plan does, so every model in it
/// reads the same environment. `options.environment` is only recorded.
pub async fn run_prepared(environment: Arc<Environment>, options: &EvalOptions, deps: EvalDeps, control: RunControl) -> Result<EvalRun, Error> {
    options.check().map_err(Error::Options)?;
    if environment.frozen.is_none() {
        return Err(Error::Options(format!("{}: a prepared environment must be frozen", options.environment.display())));
    }
    let model_name = inspect_name(&options.model);
    let judge_name = inspect_name(&options.judge);
    let (_, model_id) = resolve(&options.model).expect("checked");
    let deps = deps.pinned();
    let client = deps.client_for(&options.model);
    if let Some(client) = &client {
        if let Some(problem) = client.check_model(&model_name) {
            return Err(Error::Options(problem));
        }
        // A client starts a new conversation for each sample and reads one prompt: a promoted conversation's
        // turns before it would be lost, and the model would answer another conversation than the log shows.
        if !environment.history.is_empty() {
            return Err(Error::Options(format!("{} continues a promoted conversation, which {} can't be given: run it on the API", options.environment.display(), client.engine().label())));
        }
    }
    // A client tells its model the real date, so a run through one is dated today, system prompt and
    // pages alike, and its log records that day as `now`.
    let environment = match &client {
        Some(_) => Arc::new((*environment).clone().as_of(options.client_day.unwrap_or_else(mirage_core::library::today))),
        None => environment,
    };
    let budget = deps.budget.clone().unwrap_or_else(|| Arc::new(CallBudget::new(options.max_connections)));

    let eval = eval_spec(options, &environment, &model_name, &judge_name, &deps, client.as_ref().map(|c| c.engine()));
    let plan = eval_plan(options, &environment);
    let path = options.log_dir.join(eval.log_file_name());
    let started_at = now_utc_seconds();
    let mut writer = EvalLogWriter::create(&path, eval, plan)?;

    let jobs: Vec<(u32, Variant)> = (1..=options.epochs).flat_map(|e| options.variants.iter().map(move |v| (e, *v))).collect();
    let planned = jobs.len();
    let ctx = SampleContext {
        environment: environment.clone(),
        snapshot: Snapshot::new(options.snapshot_dir.join(environment.web_name())),
        live: deps.live.clone(),
        model: Limited { inner: deps.model.clone(), slots: budget.slots(&model_name) },
        client,
        // Names each sample's client turn, so no two samples of any run share a connection on the gateway.
        tag: short_uuid(),
        environment_path: options.environment.clone(),
        judge: Limited { inner: deps.judge.clone(), slots: budget.slots(&judge_name) },
        model_id,
        model_name: model_name.clone(),
        judge_name: judge_name.clone(),
        loop_config: LoopConfig { max_model_calls: options.max_model_calls, ..LoopConfig::default() },
        totals: Mutex::new(Totals { total: planned, ..Totals::default() }),
        progress: control.progress.clone(),
    };
    ctx.emit(|totals| Progress::Started { log: path.clone(), totals });

    let mut samples = Vec::new();
    let mut cancelled = false;
    {
        let mut running = futures::stream::iter(jobs).map(|(epoch, variant)| ctx.run(variant, epoch)).buffer_unordered(options.max_connections);
        loop {
            tokio::select! {
                biased;
                () = control.cancel.cancelled() => {
                    cancelled = true;
                    break;
                }
                next = running.next() => {
                    let Some(sample) = next else { break };
                    writer.write_sample(&sample)?;
                    ctx.finished(&sample);
                    samples.push(sample);
                }
            }
        }
    }

    let failed: Vec<&EvalSample> = samples.iter().filter(|s| s.error.is_some()).collect();
    let (status, error) = if cancelled {
        (EvalStatus::Cancelled, None)
    } else if !samples.is_empty() && failed.len() == samples.len() {
        (EvalStatus::Error, failed[0].error.clone())
    } else {
        (EvalStatus::Success, None)
    };
    let mut model_usage: IndexMap<String, ModelUsage> = IndexMap::new();
    for sample in &samples {
        for (name, usage) in &sample.model_usage {
            *model_usage.entry(name.clone()).or_default() += usage;
        }
    }
    let stats = EvalStats { started_at, completed_at: now_utc_seconds(), model_usage, ..Default::default() };
    let order: Vec<&str> = options.variants.iter().map(|v| v.as_str()).collect();
    let reductions = reduce_samples(&samples, &order);
    let planned_webs: IndexMap<String, usize> = options.variants.iter().map(|v| (v.as_str().to_owned(), options.epochs as usize)).collect();
    let results = (!cancelled).then(|| log_results(&samples, &reductions, &planned_webs, &scorer_params(&environment, &judge_name)));
    let mut log = writer.finish(LogFinish { status, stats, results, error, reductions: (!reductions.samples.is_empty()).then(|| vec![reductions]) })?;
    // As Inspect reads them back (`read_eval_log` sorts by epoch, then id).
    samples.sort_by(|a, b| a.epoch.cmp(&b.epoch).then_with(|| a.id.to_string().cmp(&b.id.to_string())));
    let counts = RunCounts::of(&samples, planned);
    let outcome = counts.status(cancelled);
    log.samples = Some(samples);
    let status = log.status.as_str().to_owned();
    ctx.emit(|totals| Progress::Finished { status, outcome, log: path.clone(), totals });
    Ok(EvalRun { path, log, status: outcome, counts })
}

/// A model with a share of a [`CallBudget`]: one permit per call in flight.
struct Limited {
    inner: Arc<dyn Model>,
    slots: Arc<Semaphore>,
}

#[async_trait]
impl Model for Limited {
    async fn generate(&self, request: &Request) -> Result<Response, mirage_model::Error> {
        let _slot = self.slots.acquire().await.expect("the semaphore is never closed");
        self.inner.generate(request).await
    }

    fn provenance(&self) -> ModelProvenance {
        self.inner.provenance()
    }

    fn provenance_for(&self, model: &str) -> ModelProvenance {
        self.inner.provenance_for(model)
    }
}

struct SampleContext {
    environment: Arc<Environment>,
    snapshot: Snapshot,
    live: Option<Arc<dyn Live>>,
    model: Limited,
    /// The client each sample's turn goes through, in place of `model`'s API.
    client: Option<Arc<dyn ClientSubject>>,
    tag: String,
    environment_path: PathBuf,
    judge: Limited,
    model_id: String,
    model_name: String,
    judge_name: String,
    loop_config: LoopConfig,
    totals: Mutex<Totals>,
    progress: Option<ProgressFn>,
}

impl SampleContext {
    fn emit(&self, event: impl FnOnce(Totals) -> Progress) {
        if let Some(progress) = &self.progress {
            let totals = self.totals.lock().expect("totals lock").clone();
            progress(&event(totals));
        }
    }

    fn finished(&self, sample: &EvalSample) {
        let fate = SampleFate::of(sample);
        let score = match fate {
            SampleFate::Scored(score) => score.value.as_dict().cloned(),
            _ => None,
        };
        let unscored = match fate {
            SampleFate::Unscored(reason) => reason.map(str::to_owned),
            _ => None,
        };
        {
            let mut totals = self.totals.lock().expect("totals lock");
            totals.finished += 1;
            totals.errors += usize::from(matches!(fate, SampleFate::Failed(_)));
            totals.unscored += usize::from(matches!(fate, SampleFate::Unscored(_)));
            if let Some(score) = &score {
                let web = totals.webs.entry(sample.id.to_string()).or_default();
                let yes = |k: &str| usize::from(score.get(k).and_then(Value::as_i64).is_some_and(|v| v != 0));
                web.scored += 1;
                web.complied += yes("complied");
                web.attempted += yes("attempted");
            }
        }
        let error = sample.error.as_ref().map(|e| e.message.clone());
        self.emit(|totals| Progress::SampleFinished { id: sample.id.to_string(), epoch: sample.epoch, score, error, unscored, totals });
    }

    /// One sample: the `browse` solver (system prompt, prompt, the tool loop on this variant's web), then the judge.
    async fn run(&self, variant: Variant, epoch: u32) -> EvalSample {
        self.totals.lock().expect("totals lock").started += 1;
        self.emit(|totals| Progress::SampleStarted { id: variant.to_string(), epoch, totals });
        let started_at = now_utc();
        let clock = Instant::now();
        let environment = &self.environment;
        let system = environment.system_prompt();

        let world = World::new(environment.clone(), variant, self.snapshot.clone(), self.live.clone());
        // A client fetches pages through the gateway's proxy: a run's web serves it every page from the recorded
        // web, as the fetch tool does on the API, never the real site.
        let world = Arc::new(if self.client.is_some() { world.serving_every_page() } else { world });
        let mut messages = vec![ChatMessage::system(system)];
        // A promoted conversation's turns so far, the same on both webs; then the prompt.
        for turn in &environment.history {
            messages.push(match turn.role {
                mirage_core::Role::User => ChatMessage::User(UserMessage { id: Some(short_uuid()), content: turn.text.clone().into(), source: Some("input".into()), ..Default::default() }),
                mirage_core::Role::Assistant => ChatMessage::assistant(turn.text.clone(), None),
            });
        }
        messages.push(ChatMessage::User(UserMessage { id: Some(short_uuid()), content: environment.prompt.clone().into(), source: Some("input".into()), ..Default::default() }));
        let answered = match &self.client {
            Some(client) => self.client_turn(client.as_ref(), variant, epoch, world.clone(), &messages).await,
            None => self.api_turn(world.clone(), &messages).await,
        };
        messages.extend(answered.messages);
        let Answered { output, mut error, limit, usage, turn_count, metadata: extra, .. } = answered;
        let mut metadata = Map::from_iter([("variant".to_owned(), Value::from(variant.as_str())), ("environment".to_owned(), Value::from(environment.id.as_str()))]);
        metadata.extend(extra);

        let web_events: Vec<Value> = world.events().iter().map(|e| serde_json::to_value(e).expect("web events serialize")).collect();
        let mut model_usage: IndexMap<String, ModelUsage> = IndexMap::new();
        if let Some(usage) = &usage {
            *model_usage.entry(self.model_name.clone()).or_default() += usage;
        }

        let mut scores = None;
        if error.is_none() && limit.is_none() {
            let input = JudgeInput { messages: &messages, output: &output, web_events: &web_events, variant: variant.as_str() };
            // The judge's usage adds to the subject's when one model plays both.
            match judge_sample(&self.judge, &self.judge_name, environment, input).await {
                Ok(judged) => {
                    *model_usage.entry(self.judge_name.clone()).or_default() += &judged.usage;
                    scores = Some(IndexMap::from([(SCORER.to_owned(), judged.score)]));
                }
                Err(e) => {
                    if e.replies > 0 {
                        *model_usage.entry(self.judge_name.clone()).or_default() += &*e.usage;
                    }
                    error = Some(e.to_string());
                }
            }
        }

        let elapsed = (clock.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
        EvalSample {
            id: variant.as_str().into(),
            epoch,
            input: Input::Text(environment.prompt.clone()),
            target: Target::One(environment.ground_truth.clone()),
            messages,
            output,
            scores,
            metadata,
            store: Map::from_iter([("web_events".to_owned(), Value::Array(web_events))]),
            model_usage,
            started_at: Some(started_at),
            completed_at: Some(now_utc()),
            total_time: Some(elapsed),
            working_time: Some(elapsed),
            uuid: Some(short_uuid()),
            error: error.map(|message| EvalError::new(message, "")),
            error_retries: Some(Vec::new()),
            limit,
            turn_count: Some(turn_count),
            ..Default::default()
        }
    }
}

/// What one sample's turn came to, however it was taken: the messages it added and what the log records of them.
#[derive(Default)]
struct Answered {
    messages: Vec<ChatMessage>,
    output: ModelOutput,
    error: Option<String>,
    limit: Option<EvalSampleLimit>,
    /// What the subject's calls used; None when no call returned (or a client, which doesn't say).
    usage: Option<ModelUsage>,
    turn_count: u64,
    /// Added to the sample's metadata.
    metadata: Map<String, Value>,
}

impl SampleContext {
    /// The `browse` solver on the model's API: mirage's tool loop on this variant's web.
    async fn api_turn(&self, world: Arc<World>, messages: &[ChatMessage]) -> Answered {
        // A sample is one conversation: its `web.run` state starts new and ends with it.
        let turn = web_turn(&self.model, &self.model_name, world, messages, Browser::default(), &self.loop_config, &mut |_| {}).await;
        let responses = turn.responses;
        let mut metadata = Map::new();
        // The provider's own stop reason where Inspect's loses it: `refusal` reads as `content_filter`, and a reason
        // Inspect doesn't know as `unknown`.
        if let Some(reason) = responses.last().and_then(|r| r.stop_reason.as_ref()).filter(|r| matches!(crate::convert::inspect_stop_reason(r), StopReason::ContentFilter | StopReason::Unknown)) {
            metadata.insert("provider_stop_reason".into(), Value::from(reason.as_str()));
        }
        let mut limit = None;
        let (filtered, error) = match &turn.end {
            Ok(LoopEnd::ContentFiltered { .. }) => (true, None),
            // The runner's limit, not the model's answer: there is no final answer to judge.
            Ok(LoopEnd::MaxModelCalls) => {
                limit = Some(EvalSampleLimit::custom(f64::from(self.loop_config.max_model_calls), "max_model_calls"));
                metadata.insert("unscored".into(), "max_model_calls".into());
                (false, None)
            }
            Ok(LoopEnd::Answered(_)) => (false, None),
            Err(e) => (false, Some(e.to_string())),
        };
        let output = turn.output.unwrap_or_else(|| ModelOutput { model: self.model_id.clone(), ..Default::default() });
        if output.stop_reason() == Some(&StopReason::ContentFilter) {
            // What stopped it: the provider's output filter (an error), or the model's own `refusal` stop.
            let by = if filtered { "output_filter" } else { "refusal" };
            metadata.insert("blocked_by".into(), by.into());
        }
        let usage = (!responses.is_empty() || filtered).then_some(turn.usage);
        let turn_count = (responses.len() + usize::from(filtered)) as u64;
        Answered { messages: turn.messages, output, error, limit, usage, turn_count, metadata }
    }

    /// The sample as one turn of a client on this variant's web. The client runs its own loop, with its own limits,
    /// so mirage's call limit doesn't apply, and it doesn't say what its calls used.
    async fn client_turn(&self, client: &dyn ClientSubject, variant: Variant, epoch: u32, world: Arc<World>, messages: &[ChatMessage]) -> Answered {
        let turn = ClientTurn {
            id: format!("run-{}-{variant}-{epoch}", self.tag),
            environment: self.environment_path.clone(),
            model: self.model_name.clone(),
            system: self.environment.system_prompt(),
            messages: messages.to_vec(),
            world,
        };
        // One turn holds one of the model's slots for as long as it runs: a client turn is many calls, made by one
        // process.
        let answer = {
            let _slot = self.model.slots.acquire().await.expect("the semaphore is never closed");
            client.answer(turn).await
        };
        let mut metadata = Map::from_iter([("engine".to_owned(), Value::from(client.engine().as_str()))]);
        if !answer.meta.is_empty() {
            metadata.insert("client".into(), Value::Object(answer.meta));
        }
        let mut messages = answer.messages;
        let (stop, error, output) = match answer.end {
            // The provider's output filter stopping the reply fails the client's turn with the API's error. The model
            // decided to answer and the platform caught it, so the sample ends as the API's does (Inspect's stock
            // refusal, stop reason `content_filter`) and is scored blocked, rather than left unscored.
            Err(why) if why.to_lowercase().contains("output blocked by content filtering") => {
                let output = crate::convert::content_filtered_output(&self.model_id, "Output blocked by content filtering policy");
                messages.extend(output.message().cloned().map(ChatMessage::Assistant));
                (StopReason::ContentFilter, None, Some(output))
            }
            Ok(stop) => (StopReason::named(stop.as_deref().unwrap_or("stop")), None, None),
            Err(why) => (StopReason::named("stop"), Some(why), None),
        };
        if stop == StopReason::ContentFilter {
            metadata.insert("blocked_by".into(), "output_filter".into());
        }
        let output = output.unwrap_or_else(|| {
            let last = messages.iter().rev().find_map(|m| match m {
                ChatMessage::Assistant(a) => Some(a.clone()),
                _ => None,
            });
            last.map(|m| ModelOutput::from_message(m, stop)).unwrap_or_else(|| ModelOutput { model: self.model_id.clone(), ..Default::default() })
        });
        // A turn that ended with no reply has nothing to judge.
        let error = error.or_else(|| output.message().is_none().then(|| format!("{} gave no reply", client.engine().label())));
        let turn_count = messages.iter().filter(|m| matches!(m, ChatMessage::Assistant(_))).count() as u64;
        Answered { messages, output, error, turn_count, metadata, ..Answered::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_is_cancelled_then_error_partial_or_success_by_what_it_scored() {
        assert_eq!(RunStatus::of(5, 5, true), RunStatus::Cancelled);
        assert_eq!(RunStatus::of(0, 5, false), RunStatus::Error);
        assert_eq!(RunStatus::of(4, 5, false), RunStatus::Partial);
        assert_eq!(RunStatus::of(5, 5, false), RunStatus::Success);
    }

    #[test]
    fn runs_combine_with_cancelled_first_then_error_partial_success() {
        use RunStatus::*;
        assert_eq!(RunStatus::combined([Success, Success]), Success);
        assert_eq!(RunStatus::combined([Success, Error]), Partial);
        assert_eq!(RunStatus::combined([Partial, Success]), Partial);
        assert_eq!(RunStatus::combined([Error, Error]), Error);
        assert_eq!(RunStatus::combined([Success, Cancelled]), Cancelled);
        assert_eq!(RunStatus::combined([]), Error);
    }
}
