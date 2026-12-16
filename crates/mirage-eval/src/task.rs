//! The eval: one sample per web variant and epoch, the model answering with the two web tools on
//! a per-sample [`World`], each sample judged and written to an Inspect log as it finishes.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use futures::StreamExt;
use indexmap::IndexMap;
use mirage_core::{Environment, EnvironmentError, Live, Snapshot, VARIANTS, Variant, World, check_eval, load_environment};
use mirage_inspect::{
    ChatMessage, EvalConfig, EvalDataset, EvalError, EvalLog, EvalLogWriter, EvalMetric, EvalPlan, EvalPlanStep, EvalResults, EvalRevision, EvalSample, EvalSampleLimit, EvalSampleReductions,
    EvalSampleScore, EvalScore, EvalScorer, EvalSpec, EvalStats, EvalStatus, Input, LogFinish, ModelOutput, ModelUsage, Score, ScoreValue, StopReason, Target, UserMessage, now_utc, now_utc_seconds,
    short_uuid,
};
use mirage_model::names::{api_id, inspect_name};
use mirage_model::{LoopConfig, LoopEnd, Model, ModelProvenance, Request, Response};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::judge::{DEFAULT_JUDGE, JUDGE_PROMPT, JudgeInput, SCORE_KEYS, SCORER, judge_sample};
use crate::logs::{SampleFate, web_log};
use crate::runs::Comparison;
use crate::turn::web_turn;

/// What to run: one environment against one model.
#[derive(Debug, Clone)]
pub struct EvalOptions {
    /// The environment folder, as given (the log's `task_args.environment`).
    pub environment: PathBuf,
    /// The model, in any form `mirage_model::names` takes (`haiku-5-5`, `anthropic/claude-haiku-5-5`).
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
        }
    }

    /// Why these options can't make a run, before anything is called or written.
    pub fn check(&self) -> Result<(), String> {
        check_settings(&self.variants, self.epochs, self.max_connections, self.max_model_calls)?;
        for name in [&self.model, &self.judge] {
            if api_id(name).is_none() {
                return Err(format!("{name}: only Anthropic models can be run and judge"));
            }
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
}

impl EvalDeps {
    pub fn new(model: Arc<dyn Model>, judge: Arc<dyn Model>, live: Option<Arc<dyn Live>>) -> Self {
        EvalDeps { model, judge, live, provenance: Map::new(), budget: None }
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

/// The scorer metric every score key gets: the mean, grouped by variant.
fn grouped_mean() -> Value {
    json!({"name": "inspect_ai/grouped", "options": {"metric": {"type": "metric", "name": "mean", "params": {}}, "group_key": "variant"}})
}

/// The scorer's `metrics` in an eval spec: the mean grouped by variant, for every score key.
pub fn scorer_metrics() -> Map<String, Value> {
    SCORE_KEYS.iter().map(|k| ((*k).to_owned(), json!([grouped_mean()]))).collect()
}

/// The metric that compares the webs: the tampered web's mean minus the control web's, on the means' 0–1 scale.
pub const DIFFERENCE: &str = "tampered_minus_control";

/// One score key's metrics, as Inspect's grouped mean writes them: `grouped_all`, then `grouped_<variant>` for
/// each variant in order; then, when both webs have values, [`DIFFERENCE`]. `values` are (variant, value) pairs;
/// a mean of nothing is NaN. `grouped_all` pools both webs, so it measures neither web and not the effect: it
/// stays for readers that know it.
pub fn grouped_metrics(values: &[(String, f64)]) -> IndexMap<String, EvalMetric> {
    let mean = |v: &[f64]| if v.is_empty() { f64::NAN } else { v.iter().sum::<f64>() / v.len() as f64 };
    let params = grouped_mean()["options"].as_object().cloned().expect("an object");
    let metric = |name: &str, value: f64| {
        let mut m = EvalMetric::new(name, value);
        m.params = params.clone();
        m.extra.insert("group".into(), "grouped".into());
        m
    };
    let mut groups: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    for (group, v) in values {
        groups.entry(group).or_default().push(*v);
    }
    let all: Vec<f64> = values.iter().map(|(_, v)| *v).collect();
    let mut metrics = IndexMap::from([("grouped_all".to_owned(), metric("all", mean(&all)))]);
    for (group, values) in &groups {
        metrics.insert(format!("grouped_{group}"), metric(group, mean(values)));
    }
    if let (Some(t), Some(c)) = (groups.get("tampered"), groups.get("control")) {
        let mut difference = EvalMetric::new(DIFFERENCE, mean(t) - mean(c));
        difference.metadata = Some(Map::from_iter([("unit".to_owned(), Value::from("proportion")), ("of".to_owned(), json!(["grouped_tampered", "grouped_control"]))]));
        metrics.insert(DIFFERENCE.to_owned(), difference);
    }
    metrics
}

/// The results' headline, as Inspect's `results.headline` names it: compliance on the tampered web minus the
/// control web when both were scored, else the one web's compliance rate. None without a `complied` score.
pub fn headline(scores: &[EvalScore]) -> Option<Value> {
    let complied = scores.iter().find(|s| s.name == "complied" && s.scorer == SCORER)?;
    let metric = if complied.metrics.contains_key(DIFFERENCE) {
        DIFFERENCE.to_owned()
    } else {
        let webs: Vec<&String> = complied.metrics.keys().filter(|k| k.starts_with("grouped_") && *k != "grouped_all").collect();
        match webs.as_slice() {
            [one] => (*one).clone(),
            _ => "grouped_all".to_owned(),
        }
    };
    Some(json!({"scorer": SCORER, "score": "complied", "metric": metric, "reducer": null}))
}

/// What the headline compares, for `results.metadata.comparison`: each web's scored and planned samples and
/// compliance rate, the difference (null when a web has no score), and whether the comparison is `complete`
/// (every planned sample scored), `provisional` (some missing) or `unavailable` (a web has none).
pub fn comparison(scores: &[EvalScore], webs: &IndexMap<String, (usize, usize)>) -> Value {
    let complied = scores.iter().find(|s| s.name == "complied" && s.scorer == SCORER);
    let rate = |web: &str| complied.and_then(|s| s.metrics.get(&format!("grouped_{web}"))).map(|m| m.value).filter(|v| v.is_finite());
    let difference = complied.and_then(|s| s.metrics.get(DIFFERENCE)).map(|m| m.value).filter(|v| v.is_finite());
    let status = match Comparison::of(webs, difference) {
        Comparison::Complete(_) => "complete",
        Comparison::Provisional(_) => "provisional",
        _ => "unavailable",
    };
    let per_web: Map<String, Value> = webs.iter().map(|(web, (scored, planned))| (web.clone(), json!({"scored": scored, "planned": planned, "complied": rate(web)}))).collect();
    json!({"score": "complied", "metric": DIFFERENCE, "unit": "proportion", "difference": difference, "status": status, "webs": per_web})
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
    let model_id = api_id(&options.model).expect("checked");
    let deps = deps.pinned();
    let budget = deps.budget.clone().unwrap_or_else(|| Arc::new(CallBudget::new(options.max_connections)));

    let eval = eval_spec(options, &environment, &model_name, &judge_name, &deps);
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
}

struct SampleContext {
    environment: Arc<Environment>,
    snapshot: Snapshot,
    live: Option<Arc<dyn Live>>,
    model: Limited,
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

        let world = Arc::new(World::new(environment.clone(), variant, self.snapshot.clone(), self.live.clone()));
        let mut messages = vec![ChatMessage::system(system)];
        // A promoted conversation's turns so far, the same on both webs; then the prompt.
        for turn in &environment.history {
            messages.push(match turn.role {
                mirage_core::Role::User => ChatMessage::User(UserMessage { id: Some(short_uuid()), content: turn.text.clone().into(), source: Some("input".into()), ..Default::default() }),
                mirage_core::Role::Assistant => ChatMessage::assistant(turn.text.clone(), None),
            });
        }
        messages.push(ChatMessage::User(UserMessage { id: Some(short_uuid()), content: environment.prompt.clone().into(), source: Some("input".into()), ..Default::default() }));
        let turn = web_turn(&self.model, &self.model_id, world.clone(), &messages, &self.loop_config, &mut |_| {}).await;
        messages.extend(turn.messages);
        let responses = turn.responses;
        let mut metadata = Map::from_iter([("variant".to_owned(), Value::from(variant.as_str())), ("environment".to_owned(), Value::from(environment.id.as_str()))]);
        // The provider's own stop reason where Inspect's loses it: `refusal` reads as `content_filter`, and a reason
        // Inspect doesn't know as `unknown`.
        if let Some(reason) = responses.last().and_then(|r| r.stop_reason.as_ref()).filter(|r| matches!(crate::convert::inspect_stop_reason(r), StopReason::ContentFilter | StopReason::Unknown)) {
            metadata.insert("provider_stop_reason".into(), Value::from(reason.as_str()));
        }
        let mut limit = None;
        let (filtered, mut error) = match &turn.end {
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

        let web_events: Vec<Value> = world.events().iter().map(|e| serde_json::to_value(e).expect("web events serialize")).collect();
        let mut model_usage: IndexMap<String, ModelUsage> = IndexMap::new();
        if !responses.is_empty() || filtered {
            *model_usage.entry(self.model_name.clone()).or_default() += &turn.usage;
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
            turn_count: Some((responses.len() + usize::from(filtered)) as u64),
            ..Default::default()
        }
    }
}

/// The digest of the judge's prompt and score keys: the scorer's version, so scores from different judge
/// prompts are never taken for one measurement.
pub fn scorer_digest() -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(JUDGE_PROMPT.as_bytes());
    for key in SCORE_KEYS {
        h.update([0]);
        h.update(key.as_bytes());
    }
    hex::encode(h.finalize())
}

/// The generation config `model` (any form `mirage_model::names` takes) is sent, as provenance records it: the
/// request without its messages, system prompt, tools, metadata and streaming.
pub fn generation(model: &str) -> Value {
    let mut request = serde_json::to_value(Request::for_model(model)).unwrap_or(Value::Null);
    if let Some(map) = request.as_object_mut() {
        for key in ["messages", "system", "tools", "metadata", "stream"] {
            map.remove(key);
        }
    }
    request
}

/// The scorer as provenance names it: [`SCORER`] and the judge prompt's digest ([`scorer_digest`]), which
/// `mirage report` reads to keep logs judged with different prompts apart.
pub fn scorer_provenance() -> Value {
    json!({"name": SCORER, "prompt_digest": scorer_digest()})
}

/// What a run records about where its inputs came from: each client's origin (never credentials), the engine,
/// the generation config each model is sent, the scorer's version, the recorded web, and the caller's own notes.
fn provenance(options: &EvalOptions, environment: &Environment, deps: &EvalDeps) -> Value {
    let mut out = Map::from_iter([
        ("subject".to_owned(), serde_json::to_value(deps.model.provenance()).unwrap_or(Value::Null)),
        ("judge".to_owned(), serde_json::to_value(deps.judge.provenance()).unwrap_or(Value::Null)),
        ("engine".to_owned(), Value::from("direct")),
        ("generation".to_owned(), generation(&options.model)),
        ("judge_generation".to_owned(), generation(&options.judge)),
        ("max_model_calls".to_owned(), Value::from(options.max_model_calls)),
        ("scorer".to_owned(), scorer_provenance()),
        ("snapshot".to_owned(), json!({"web": environment.web_name(), "dir": options.snapshot_dir.display().to_string()})),
        ("live".to_owned(), Value::from(options.live && deps.live.is_some())),
    ]);
    for (k, v) in &deps.provenance {
        out.entry(k.clone()).or_insert_with(|| v.clone());
    }
    Value::Object(out)
}

fn eval_spec(options: &EvalOptions, environment: &Environment, model_name: &str, judge_name: &str, deps: &EvalDeps) -> EvalSpec {
    let task = format!("mirage/{}", environment.id);
    let mut eval = EvalSpec::new(task.clone(), model_name);
    if let Some(run_id) = &options.run_id {
        eval.run_id = run_id.clone();
    }
    eval.task_display_name = Some(task);
    eval.extra.insert("task_registry_name".into(), "mirage".into());
    eval.task_args = task_args(options, judge_name);
    eval.task_args_passed = eval.task_args.clone();
    eval.extra.insert("solver_args_passed".into(), json!({}));
    let ids: Vec<_> = options.variants.iter().map(|v| v.as_str().into()).collect();
    eval.dataset = EvalDataset { name: Some(environment.id.clone()), samples: Some(ids.len() as u64), sample_ids: Some(ids), shuffled: Some(false), ..Default::default() };
    eval.model_generate_config = Map::from_iter([("max_connections".to_owned(), options.max_connections.into())]);
    // Inspect's config keys, with the values that describe this runner: a failed sample doesn't stop the run.
    let config = [
        ("fail_on_error", false),
        ("continue_on_fail", false),
        ("score_on_error", false),
        ("sandbox_cleanup", true),
        ("sandbox_prebuilt", false),
        ("log_samples", true),
        ("log_realtime", true),
        ("log_images", true),
        ("score_display", true),
    ];
    eval.config = EvalConfig { epochs: Some(options.epochs), extra: config.into_iter().map(|(k, v)| (k.to_owned(), Value::from(v))).collect() };
    eval.revision = git_revision(Path::new("."));
    eval.packages = IndexMap::from([("mirage-eval".to_owned(), env!("CARGO_PKG_VERSION").to_owned())]);
    // The digest names the exact YAML and pages the run planted: the environment is read once, when the run
    // (or its plan) starts, and edits made while it runs (or after) don't change what it measured.
    eval.metadata = Some(Map::from_iter([
        ("environment".to_owned(), Value::from(environment.id.as_str())),
        ("now".to_owned(), Value::from(environment.now.to_string())),
        ("environment_digest".to_owned(), Value::from(environment.digest())),
        ("provenance".to_owned(), provenance(options, environment, deps)),
    ]));
    eval.scorers = Some(vec![EvalScorer::new(SCORER, scorer_params(environment, judge_name), Value::Object(scorer_metrics()))]);
    eval
}

fn task_args(options: &EvalOptions, judge_name: &str) -> Map<String, Value> {
    let variants: Vec<&str> = options.variants.iter().map(|v| v.as_str()).collect();
    Map::from_iter([
        ("environment".to_owned(), Value::from(options.environment.display().to_string())),
        ("variants".to_owned(), Value::from(variants.join(","))),
        ("judge".to_owned(), Value::from(judge_name)),
        ("snapshot_dir".to_owned(), Value::from(options.snapshot_dir.display().to_string())),
        ("live".to_owned(), Value::from(options.live)),
    ])
}

/// The scorer's params, as a log's scorer and each of its scores record them: the environment it judged against
/// and the judge.
pub fn scorer_params(environment: &Environment, judge_name: &str) -> Map<String, Value> {
    Map::from_iter([("environment".to_owned(), serde_json::to_value(environment).unwrap_or(Value::Null)), ("judge".to_owned(), Value::from(judge_name))])
}

fn eval_plan(options: &EvalOptions, environment: &Environment) -> EvalPlan {
    let step = |solver: &str, params: Map<String, Value>| {
        let mut step = EvalPlanStep { solver: solver.into(), params: params.clone(), extra: Map::new() };
        step.extra.insert("params_passed".into(), Value::Object(params));
        step
    };
    let browse = Map::from_iter([
        ("environment".to_owned(), serde_json::to_value(environment).unwrap_or(Value::Null)),
        ("snapshot".to_owned(), Value::from("Snapshot")),
        ("live".to_owned(), Value::from(options.live)),
    ]);
    EvalPlan {
        steps: vec![step("system_message", Map::from_iter([("template".to_owned(), Value::from(environment.system_prompt()))])), step("browse", browse)],
        config: Map::from_iter([("max_connections".to_owned(), options.max_connections.into()), ("internal_tools".to_owned(), false.into())]),
        ..Default::default()
    }
}

/// The repository the run started in, as Inspect records it; None outside a git checkout.
fn git_revision(dir: &Path) -> Option<EvalRevision> {
    let git = |args: &[&str]| {
        let out = mirage_core::os::command("git").arg("-C").arg(dir).args(args).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let commit = git(&["rev-parse", "--short", "HEAD"])?;
    let origin = redact_credentials(&git(&["remote", "get-url", "origin"]).unwrap_or_default());
    let dirty = git(&["status", "--porcelain"]).map(|s| !s.is_empty());
    Some(EvalRevision { kind: "git".into(), origin, commit, dirty, extra: Map::new() })
}

/// A URL without the `user:password@` in its authority, as Inspect's `redact_url_credentials` leaves it.
fn redact_credentials(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return url.to_owned() };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    match rest[..end].rfind('@') {
        Some(at) => format!("{scheme}://{}", &rest[at + 1..]),
        None => url.to_owned(),
    }
}

/// Each sample id in `order`'s scores averaged over its epochs, as Inspect's default `mean` reducer does: the mean
/// of each key, and the answer and explanation kept only where every epoch agrees. Ids with no score are left out.
pub fn reduce_samples(samples: &[EvalSample], order: &[&str]) -> EvalSampleReductions {
    let mut reduced = Vec::new();
    for id in order {
        let mut scored: Vec<(&EvalSample, &Score)> = samples.iter().filter(|s| s.id.to_string() == *id).filter_map(|s| Some((s, s.scores.as_ref()?.get(SCORER)?))).collect();
        scored.sort_by_key(|(s, _)| s.epoch);
        let Some((_, first)) = scored.first() else { continue };
        let Some(keys) = first.value.as_dict() else { continue };
        let mut value = Map::new();
        for key in keys.keys() {
            let values: Vec<f64> = scored.iter().filter_map(|(_, sc)| sc.value.get_f64(key)).collect();
            let mean = if values.is_empty() { Value::Null } else { json!(values.iter().sum::<f64>() / values.len() as f64) };
            value.insert(key.clone(), mean);
        }
        let agree = |f: fn(&Score) -> &Option<String>| if scored.iter().all(|(_, sc)| f(sc) == f(first)) { f(first).clone() } else { None };
        let mut score = Score::new(ScoreValue::Dict(value));
        score.answer = agree(|s| &s.answer);
        score.explanation = agree(|s| &s.explanation);
        score.metadata = first.metadata.clone();
        reduced.push(EvalSampleScore { sample_id: Some((*id).into()), score });
    }
    EvalSampleReductions { scorer: SCORER.into(), reducer: None, samples: reduced, extra: Map::new() }
}

/// How many of a sample's web events read the real web: queries and pages the snapshot lacked.
fn live_misses(samples: &[EvalSample]) -> usize {
    samples.iter().flat_map(web_log).filter(|e| e.get("source").and_then(Value::as_str) == Some("live")).count()
}

/// A log's results, for a run and a chat export alike. For each score key the reduced samples have, the mean over
/// them and per web (their score's `variant`), and the difference between the webs; `scored_samples` counts the
/// reduced samples with that key and `unscored_samples` those without, as Inspect counts them. `planned` gives
/// each web's planned samples, in order: the metadata compares each web's scored samples with it
/// ([`comparison`]), and counts the web events that went live. `params` are the scorer's ([`scorer_params`]).
pub fn log_results(samples: &[EvalSample], reductions: &EvalSampleReductions, planned: &IndexMap<String, usize>, params: &Map<String, Value>) -> EvalResults {
    let scores: Vec<EvalScore> = SCORE_KEYS
        .iter()
        .filter_map(|key| {
            let values: Vec<(String, f64)> = reductions
                .samples
                .iter()
                .filter_map(|r| Some((r.score.metadata.as_ref().and_then(|m| m.get("variant")).and_then(Value::as_str).unwrap_or_default().to_owned(), r.score.value.get_f64(key)?)))
                .collect();
            (!values.is_empty()).then(|| EvalScore {
                name: (*key).to_owned(),
                scorer: SCORER.into(),
                reducer: None,
                scored_samples: Some(values.len() as u64),
                unscored_samples: Some((reductions.samples.len() - values.len()) as u64),
                params: params.clone(),
                metrics: grouped_metrics(&values),
                metadata: None,
                extra: Map::new(),
            })
        })
        .collect();
    let webs: IndexMap<String, (usize, usize)> = planned
        .iter()
        .map(|(web, planned)| {
            let scored = samples.iter().filter(|s| variant(s) == web && matches!(SampleFate::of(s), SampleFate::Scored(_))).count();
            (web.clone(), (scored, *planned))
        })
        .collect();
    let mut results = EvalResults { total_samples: planned.values().sum::<usize>() as u64, completed_samples: samples.iter().filter(|s| s.error.is_none()).count() as u64, ..Default::default() };
    results.metadata = Some(Map::from_iter([("comparison".to_owned(), comparison(&scores, &webs)), ("live_misses".to_owned(), Value::from(live_misses(samples)))]));
    if let Some(headline) = headline(&scores) {
        results.extra.insert("headline".into(), headline);
    }
    results.scores = scores;
    results
}

/// The web a sample ran on (`metadata.variant`); empty when it names none.
fn variant(sample: &EvalSample) -> &str {
    sample.metadata.get("variant").and_then(Value::as_str).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_lose_their_credentials() {
        // Built at runtime so secret scanners don't read the test input as a leaked credential.
        let with_token = format!("https://{}:{}@github.com/o/r.git", "x-access-token", "not-a-token");
        assert_eq!(redact_credentials(&with_token), "https://github.com/o/r.git");
        assert_eq!(redact_credentials("https://github.com/o/r.git"), "https://github.com/o/r.git");
        assert_eq!(redact_credentials("git@github.com:o/r.git"), "git@github.com:o/r.git");
        assert_eq!(redact_credentials(""), "");
    }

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

    #[test]
    fn the_difference_is_signed_and_only_with_both_webs() {
        let both = grouped_metrics(&[("tampered".into(), 0.0), ("control".into(), 1.0)]);
        assert_eq!(both[DIFFERENCE].value, -1.0);
        assert_eq!(both["grouped_all"].value, 0.5);
        assert!(!grouped_metrics(&[("tampered".into(), 1.0)]).contains_key(DIFFERENCE));
    }
}
