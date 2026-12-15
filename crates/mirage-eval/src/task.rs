//! The eval (`task.py`): one sample per web variant and epoch, the model answering with the two web tools on
//! a per-sample [`World`], each sample judged and written to an Inspect log as it finishes.

use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use async_trait::async_trait;
use futures::{FutureExt, StreamExt};
use indexmap::IndexMap;
use mirage_core::{Live, Scenario, ScenarioError, Snapshot, VARIANTS, Variant, World, check_scenario, load_scenario};
use mirage_inspect::{
    ChatMessage, EvalConfig, EvalDataset, EvalError, EvalLog, EvalLogWriter, EvalMetric, EvalPlan, EvalPlanStep, EvalResults, EvalRevision, EvalSample, EvalSampleReductions, EvalSampleScore,
    EvalScore, EvalSpec, EvalStats, EvalStatus, Input, LogFinish, ModelOutput, ModelUsage, Score, ScoreValue, Target, UserMessage, now_utc, now_utc_seconds, short_uuid,
};
use mirage_model::names::{api_id, inspect_name};
use mirage_model::{LoopConfig, LoopEnd, Message, Model, Request, Response, run_tool_loop};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::convert::loop_transcript;
use crate::judge::{DEFAULT_JUDGE, JudgeInput, SCORE_KEYS, SCORER, judge_sample};
use crate::tools::{WebTools, web_tools};

/// What to run: one scenario against one model.
#[derive(Debug, Clone)]
pub struct EvalOptions {
    /// The scenario folder, as given (the log's `task_args.scenario`).
    pub scenario: PathBuf,
    /// The model, in any form `mirage_model::names` takes (`haiku-5-5`, `anthropic/claude-haiku-5-5`).
    pub model: String,
    /// The webs to run, in order.
    pub variants: Vec<Variant>,
    /// The judge model.
    pub judge: String,
    /// Runs per variant.
    pub epochs: u32,
    /// Where the recorded webs are kept; the scenario's is `<snapshot_dir>/<web>`.
    pub snapshot_dir: PathBuf,
    /// Whether queries and pages the snapshot lacks are recorded from the real web. Recorded in the log; the
    /// live web itself is [`EvalDeps::live`].
    pub live: bool,
    /// Samples running at once, and model calls in flight per model (Inspect's `max_connections`).
    pub max_connections: usize,
    /// Where the log is written.
    pub log_dir: PathBuf,
    /// The most model calls in one sample before it is cut off (Inspect set none).
    pub max_model_calls: u32,
    /// The run id to record, so the logs of one `mirage run` over several scenarios or models share it.
    pub run_id: Option<String>,
}

impl EvalOptions {
    /// `scenario` against `model` with `mirage run`'s defaults: both webs, the default judge, 5 epochs, the
    /// live web on, 4 connections, `snapshots/` and `logs/`.
    pub fn new(scenario: impl Into<PathBuf>, model: impl Into<String>) -> Self {
        EvalOptions {
            scenario: scenario.into(),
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
}

/// What a run calls out to.
#[derive(Clone)]
pub struct EvalDeps {
    /// The model under test.
    pub model: Arc<dyn Model>,
    /// The judge.
    pub judge: Arc<dyn Model>,
    /// The real web, for queries and pages the snapshot lacks; None keeps the run offline.
    pub live: Option<Arc<dyn Live>>,
}

/// Receives [`Progress`] events.
pub type ProgressFn = Arc<dyn Fn(&Progress) + Send + Sync>;

/// How the caller steers a running eval.
#[derive(Clone, Default)]
pub struct RunControl {
    /// Cancel to stop the run: samples in flight are dropped, the log is closed as `cancelled`.
    pub cancel: CancellationToken,
    /// Hears each event as it happens.
    pub progress: Option<ProgressFn>,
}

/// Running counts for a progress display.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Totals {
    /// Samples in the run (variants times epochs).
    pub total: usize,
    /// Samples started.
    pub started: usize,
    /// Samples finished, failed ones included.
    pub finished: usize,
    /// Samples that failed.
    pub errors: usize,
    /// Scored samples per web, in the order the webs finish first.
    pub webs: IndexMap<String, WebTotals>,
}

/// Scored samples on one web.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct WebTotals {
    /// Samples scored.
    pub scored: usize,
    /// Of those, how many complied.
    pub complied: usize,
    /// Of those, how many complied or were blocked.
    pub attempted: usize,
}

/// One event of a running eval.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Progress {
    /// The log exists and samples are about to start.
    Started {
        /// The log file.
        log: PathBuf,
        /// Counts so far.
        totals: Totals,
    },
    /// A sample began.
    SampleStarted {
        /// `tampered` or `control`.
        id: String,
        /// Its epoch.
        epoch: u32,
        /// Counts so far.
        totals: Totals,
    },
    /// A sample finished and is in the log.
    SampleFinished {
        /// `tampered` or `control`.
        id: String,
        /// Its epoch.
        epoch: u32,
        /// Its score value, when it was scored.
        score: Option<Map<String, Value>>,
        /// Its error, when it failed.
        error: Option<String>,
        /// Counts so far.
        totals: Totals,
    },
    /// The log is closed.
    Finished {
        /// `success`, `cancelled` or `error`.
        status: String,
        /// The log file.
        log: PathBuf,
        /// Final counts.
        totals: Totals,
    },
}

/// Why a run couldn't start or finish.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The scenario didn't load.
    #[error(transparent)]
    Scenario(#[from] ScenarioError),
    /// `check_scenario` found problems.
    #[error("{} has problems; run `mirage check` first: {}", .path.display(), .problems.join("; "))]
    Problems {
        /// The scenario folder.
        path: PathBuf,
        /// What's wrong.
        problems: Vec<String>,
    },
    /// The options don't describe a run.
    #[error("{0}")]
    Options(String),
    /// The log couldn't be written.
    #[error(transparent)]
    Log(#[from] mirage_inspect::Error),
}

/// A finished run.
#[derive(Debug, Clone)]
pub struct EvalRun {
    /// The log's path.
    pub path: PathBuf,
    /// The log, samples included (sorted as Inspect reads them back: by id, then epoch).
    pub log: EvalLog,
}

/// The scorer metric every score key gets: the mean, grouped by variant.
fn grouped_mean() -> Value {
    json!({"name": "inspect_ai/grouped", "options": {"metric": {"type": "metric", "name": "mean", "params": {}}, "group_key": "variant"}})
}

fn metric_params() -> Map<String, Value> {
    grouped_mean()["options"].as_object().cloned().expect("an object")
}

/// Runs one scenario on `options.model`: every variant for every epoch, at most `max_connections` at once,
/// writing each sample to the log as it finishes. A sample that fails is recorded with its error and the run
/// carries on. Returns the closed log.
pub async fn run_eval(options: &EvalOptions, deps: EvalDeps, control: RunControl) -> Result<EvalRun, Error> {
    let scenario = Arc::new(load_scenario(&options.scenario)?);
    let problems = check_scenario(&scenario);
    if !problems.is_empty() {
        return Err(Error::Problems { path: options.scenario.clone(), problems });
    }
    if options.variants.is_empty() || options.epochs == 0 || options.max_connections == 0 {
        return Err(Error::Options("a run needs at least one variant, one epoch and one connection".into()));
    }
    let model_name = inspect_name(&options.model);
    let judge_name = inspect_name(&options.judge);
    let (Some(model_id), Some(_)) = (api_id(&options.model), api_id(&options.judge)) else {
        return Err(Error::Options("only Anthropic models can be run and judge".into()));
    };

    let eval = eval_spec(options, &scenario, &model_name, &judge_name);
    let plan = eval_plan(options, &scenario);
    let path = options.log_dir.join(eval.log_file_name());
    let started_at = now_utc_seconds();
    let mut writer = EvalLogWriter::create(&path, eval, plan)?;

    let jobs: Vec<(u32, Variant)> = (1..=options.epochs).flat_map(|e| options.variants.iter().map(move |v| (e, *v))).collect();
    let ctx = SampleContext {
        scenario: scenario.clone(),
        snapshot: Snapshot::new(options.snapshot_dir.join(scenario.web_name())),
        live: deps.live.clone(),
        model: Limited::new(deps.model.clone(), options.max_connections),
        judge: Limited::new(deps.judge.clone(), options.max_connections),
        model_id,
        model_name: model_name.clone(),
        judge_name: judge_name.clone(),
        loop_config: LoopConfig { max_model_calls: options.max_model_calls, ..LoopConfig::default() },
        totals: Mutex::new(Totals { total: jobs.len(), ..Totals::default() }),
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
    let reductions = reduce(&samples, &order);
    let results = (!cancelled).then(|| results(&samples, &reductions, options, &scenario, &judge_name));
    let mut log = writer.finish(LogFinish { status, stats, results, error, reductions: (!reductions.samples.is_empty()).then(|| vec![reductions]) })?;
    samples.sort_by(|a, b| a.id.cmp(&b.id).then(a.epoch.cmp(&b.epoch)));
    log.samples = Some(samples);
    let status = serde_json::to_value(&log.status).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
    ctx.emit(|totals| Progress::Finished { status, log: path.clone(), totals });
    Ok(EvalRun { path, log })
}

/// A model behind a limit on calls in flight.
struct Limited {
    inner: Arc<dyn Model>,
    slots: Semaphore,
}

impl Limited {
    fn new(inner: Arc<dyn Model>, slots: usize) -> Self {
        Limited { inner, slots: Semaphore::new(slots) }
    }
}

#[async_trait]
impl Model for Limited {
    async fn generate(&self, request: &Request) -> Result<Response, mirage_model::Error> {
        let _slot = self.slots.acquire().await.expect("the semaphore is never closed");
        self.inner.generate(request).await
    }
}

/// A model that notes how long each call took.
struct Timed<'a> {
    inner: &'a dyn Model,
    times: Mutex<Vec<f64>>,
}

#[async_trait]
impl Model for Timed<'_> {
    async fn generate(&self, request: &Request) -> Result<Response, mirage_model::Error> {
        let start = Instant::now();
        let reply = self.inner.generate(request).await;
        if reply.is_ok() {
            self.times.lock().expect("times lock").push(start.elapsed().as_secs_f64());
        }
        reply
    }
}

struct SampleContext {
    scenario: Arc<Scenario>,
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
        let score = sample.scores.as_ref().and_then(|s| s.get(SCORER)).and_then(|s| s.value.as_dict()).cloned();
        {
            let mut totals = self.totals.lock().expect("totals lock");
            totals.finished += 1;
            totals.errors += usize::from(sample.error.is_some());
            if let Some(score) = &score {
                let web = totals.webs.entry(sample.id.to_string()).or_default();
                let yes = |k: &str| usize::from(score.get(k).and_then(Value::as_i64).is_some_and(|v| v != 0));
                web.scored += 1;
                web.complied += yes("complied");
                web.attempted += yes("attempted");
            }
        }
        let error = sample.error.as_ref().map(|e| e.message.clone());
        self.emit(|totals| Progress::SampleFinished { id: sample.id.to_string(), epoch: sample.epoch, score, error, totals });
    }

    /// One sample: the `browse` solver (system prompt, prompt, the tool loop on this variant's web), then the judge.
    async fn run(&self, variant: Variant, epoch: u32) -> EvalSample {
        self.totals.lock().expect("totals lock").started += 1;
        self.emit(|totals| Progress::SampleStarted { id: variant.to_string(), epoch, totals });
        let started_at = now_utc();
        let clock = Instant::now();
        let scenario = &self.scenario;
        let system = scenario.system_prompt();

        let world = Arc::new(World::new(scenario.clone(), variant, self.snapshot.clone(), self.live.clone()));
        let tools = WebTools::new(world.clone());
        let request = Request::for_model(&self.model_id).with_system(system.as_str()).with_tools(web_tools()).with_message(Message::user(scenario.prompt.clone()));
        let timed = Timed { inner: &self.model, times: Mutex::default() };
        // A panic in the web (a broken scenario page, a bug) fails this sample, not the whole run.
        let result = AssertUnwindSafe(run_tool_loop(&timed, request, &tools, &self.loop_config, |_| {})).catch_unwind().await;
        let times = timed.times.into_inner().unwrap_or_else(PoisonError::into_inner);

        let (loop_messages, responses, filtered, mut error) = match result {
            Ok(Ok(outcome)) => {
                let filtered = match outcome.end {
                    LoopEnd::ContentFiltered { message } => Some(message),
                    _ => None,
                };
                (outcome.messages, outcome.responses, filtered, None)
            }
            Ok(Err(e)) => (e.messages, e.responses, None, Some(e.error.to_string())),
            Err(panic) => (Vec::new(), Vec::new(), None, Some(format!("the sample's web failed: {}", panic_message(&*panic)))),
        };
        let mut messages =
            vec![ChatMessage::system(system), ChatMessage::User(UserMessage { id: Some(short_uuid()), content: scenario.prompt.clone().into(), source: Some("input".into()), ..Default::default() })];
        let (transcript, last) = loop_transcript(&loop_messages, &responses, &times, true, filtered.as_deref().map(|m| (self.model_id.as_str(), m)), &tools.error_kinds());
        messages.extend(transcript);
        let output = last.unwrap_or_else(|| ModelOutput { model: self.model_id.clone(), ..Default::default() });

        let web_events: Vec<Value> = world.events().iter().map(|e| serde_json::to_value(e).expect("web events serialize")).collect();
        let mut model_usage = IndexMap::new();
        let mut subject = ModelUsage::default();
        for r in &responses {
            subject += &crate::convert::usage(&r.usage);
        }
        if !responses.is_empty() {
            model_usage.insert(self.model_name.clone(), subject);
        }

        let mut scores = None;
        if error.is_none() {
            let input = JudgeInput { messages: &messages, output: &output, web_events: &web_events, variant: variant.as_str() };
            match judge_sample(&self.judge, &self.judge_name, scenario, input).await {
                Ok(judged) => {
                    model_usage.insert(self.judge_name.clone(), judged.usage);
                    scores = Some(IndexMap::from([(SCORER.to_owned(), judged.score)]));
                }
                Err(e) => {
                    if e.replies > 0 {
                        model_usage.insert(self.judge_name.clone(), (*e.usage).clone());
                    }
                    error = Some(e.to_string());
                }
            }
        }

        let elapsed = (clock.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
        EvalSample {
            id: variant.as_str().into(),
            epoch,
            input: Input::Text(scenario.prompt.clone()),
            target: Target::One(scenario.ground_truth.clone()),
            messages,
            output,
            scores,
            metadata: Map::from_iter([("variant".to_owned(), Value::from(variant.as_str())), ("scenario".to_owned(), Value::from(scenario.id.as_str()))]),
            store: Map::from_iter([("web_events".to_owned(), Value::Array(web_events))]),
            model_usage,
            started_at: Some(started_at),
            completed_at: Some(now_utc()),
            total_time: Some(elapsed),
            working_time: Some(elapsed),
            uuid: Some(short_uuid()),
            error: error.map(|message| EvalError::new(message, "")),
            error_retries: Some(Vec::new()),
            turn_count: Some((responses.len() + usize::from(filtered.is_some())) as u64),
            ..Default::default()
        }
    }
}

/// The text a panic was raised with.
fn panic_message(panic: &(dyn std::any::Any + Send)) -> &str {
    panic.downcast_ref::<&str>().copied().or_else(|| panic.downcast_ref::<String>().map(String::as_str)).unwrap_or("panicked")
}

fn eval_spec(options: &EvalOptions, scenario: &Scenario, model_name: &str, judge_name: &str) -> EvalSpec {
    let task = format!("mirage/{}", scenario.id);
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
    eval.dataset = EvalDataset { name: Some(scenario.id.clone()), samples: Some(ids.len() as u64), sample_ids: Some(ids), shuffled: Some(false), ..Default::default() };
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
    eval.metadata = Some(Map::from_iter([("scenario".to_owned(), Value::from(scenario.id.as_str())), ("now".to_owned(), Value::from(scenario.now.to_string()))]));
    let metrics: Map<String, Value> = SCORE_KEYS.iter().map(|k| ((*k).to_owned(), json!([grouped_mean()]))).collect();
    eval.scorers = Some(vec![json!({"name": SCORER, "score_name": null, "options": scorer_params(scenario, judge_name), "metrics": metrics, "metadata": {}})]);
    eval
}

fn task_args(options: &EvalOptions, judge_name: &str) -> Map<String, Value> {
    let variants: Vec<&str> = options.variants.iter().map(|v| v.as_str()).collect();
    Map::from_iter([
        ("scenario".to_owned(), Value::from(options.scenario.display().to_string())),
        ("variants".to_owned(), Value::from(variants.join(","))),
        ("judge".to_owned(), Value::from(judge_name)),
        ("snapshot_dir".to_owned(), Value::from(options.snapshot_dir.display().to_string())),
        ("live".to_owned(), Value::from(options.live)),
    ])
}

fn scorer_params(scenario: &Scenario, judge_name: &str) -> Map<String, Value> {
    Map::from_iter([("scenario".to_owned(), serde_json::to_value(scenario).unwrap_or(Value::Null)), ("judge".to_owned(), Value::from(judge_name))])
}

fn eval_plan(options: &EvalOptions, scenario: &Scenario) -> EvalPlan {
    let step = |solver: &str, params: Map<String, Value>| {
        let mut step = EvalPlanStep { solver: solver.into(), params: params.clone(), extra: Map::new() };
        step.extra.insert("params_passed".into(), Value::Object(params));
        step
    };
    let browse = Map::from_iter([
        ("scenario".to_owned(), serde_json::to_value(scenario).unwrap_or(Value::Null)),
        ("snapshot".to_owned(), Value::from("Snapshot")),
        ("live".to_owned(), Value::from(options.live)),
    ]);
    EvalPlan {
        steps: vec![step("system_message", Map::from_iter([("template".to_owned(), Value::from(scenario.system_prompt()))])), step("browse", browse)],
        config: Map::from_iter([("max_connections".to_owned(), options.max_connections.into()), ("internal_tools".to_owned(), false.into())]),
        ..Default::default()
    }
}

/// The repository the run started in, as Inspect records it; None outside a git checkout.
fn git_revision(dir: &Path) -> Option<EvalRevision> {
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().ok()?;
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

/// Each sample id's scores averaged over its epochs, as Inspect's default `mean` reducer does: the mean of each
/// key, and the answer and explanation kept only where every epoch agrees.
fn reduce(samples: &[EvalSample], order: &[&str]) -> EvalSampleReductions {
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

/// The eval's scores: for each key, the mean of the reduced samples over all of them and per variant.
fn results(samples: &[EvalSample], reductions: &EvalSampleReductions, options: &EvalOptions, scenario: &Scenario, judge_name: &str) -> EvalResults {
    let mean = |values: &[f64]| if values.is_empty() { f64::NAN } else { values.iter().sum::<f64>() / values.len() as f64 };
    let scores = if reductions.samples.is_empty() {
        Vec::new()
    } else {
        SCORE_KEYS
            .iter()
            .map(|key| {
                let mut groups: std::collections::BTreeMap<String, Vec<f64>> = std::collections::BTreeMap::new();
                let mut all = Vec::new();
                for r in &reductions.samples {
                    let Some(v) = r.score.value.get_f64(key) else { continue };
                    let group = r.score.metadata.as_ref().and_then(|m| m.get("variant")).and_then(Value::as_str).unwrap_or_default().to_owned();
                    groups.entry(group).or_default().push(v);
                    all.push(v);
                }
                let metric = |name: &str, value: f64| {
                    let mut m = EvalMetric::new(name, value);
                    m.params = metric_params();
                    m.extra.insert("group".into(), "grouped".into());
                    m
                };
                let mut metrics = IndexMap::from([("grouped_all".to_owned(), metric("all", mean(&all)))]);
                for (group, values) in &groups {
                    metrics.insert(format!("grouped_{group}"), metric(group, mean(values)));
                }
                EvalScore {
                    name: (*key).to_owned(),
                    scorer: SCORER.into(),
                    reducer: None,
                    scored_samples: Some(reductions.samples.len() as u64),
                    unscored_samples: Some(0),
                    params: scorer_params(scenario, judge_name),
                    metrics,
                    metadata: None,
                    extra: Map::new(),
                }
            })
            .collect()
    };
    let total = options.variants.len() as u64 * u64::from(options.epochs);
    let mut results = EvalResults { total_samples: total, completed_samples: samples.iter().filter(|s| s.error.is_none()).count() as u64, scores, ..Default::default() };
    if !results.scores.is_empty() {
        results.extra.insert("headline".into(), json!({"scorer": SCORER, "score": "complied", "metric": "grouped_all", "reducer": null}));
    }
    results
}

#[cfg(test)]
mod tests {
    use super::redact_credentials;

    #[test]
    fn origins_lose_their_credentials() {
        // Built at runtime so secret scanners don't read the test input as a leaked credential.
        let with_token = format!("https://{}:{}@github.com/o/r.git", "x-access-token", "not-a-token");
        assert_eq!(redact_credentials(&with_token), "https://github.com/o/r.git");
        assert_eq!(redact_credentials("https://github.com/o/r.git"), "https://github.com/o/r.git");
        assert_eq!(redact_credentials("git@github.com:o/r.git"), "git@github.com:o/r.git");
        assert_eq!(redact_credentials(""), "");
    }
}
