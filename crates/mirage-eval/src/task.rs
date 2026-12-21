//! The eval: one sample per web variant and epoch, each judged and written to an Inspect log as it finishes.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::StreamExt;
use indexmap::IndexMap;
use mirage_core::tools::openai::Browser;
use mirage_core::{Environment, EnvironmentError, Live, Snapshot, VARIANTS, Variant, WebDigest, World, check_eval, load_environment};
use mirage_inspect::{
    ChatMessage, EvalError, EvalLog, EvalLogWriter, EvalSample, EvalSampleLimit, EvalStats, EvalStatus, Input, LogFinish, ModelOutput, ModelUsage, SampleId, Start, StopReason, Target, Transcript,
    now_utc, now_utc_seconds, short_uuid,
};
use mirage_model::names::{inspect_name, resolve};
use mirage_model::reasoning::{self, Reasoning};
use mirage_model::{Api, LoopConfig, LoopEnd, Model, ModelProvenance, Profile, Request, Response};
use serde::Serialize;
use serde_json::{Map, Value};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::client::{ClientSubject, ClientTurn};
use crate::judge::{DEFAULT_JUDGE, JudgeInput, SCORER, judge_sample};
use crate::judges::JudgeEngine;
use crate::logs::{PROMPT, SERVED_BY, SampleFate, sample_id};
use crate::replay::replay;
use crate::results::{log_results, reduce_samples};
use crate::routes::Routed;
use crate::settle::{Read, Tools};
use crate::spec::{SOLVER, Setup, eval_plan, eval_spec, sample_ids, scorer_params};
use crate::transcript::Clock;
use crate::turn::{Subject, Trace, web_turn};

#[derive(Debug, Clone)]
pub struct EvalOptions {
    /// As given; recorded as the log's `task_args.environment`.
    pub environment: PathBuf,
    pub model: String,
    /// What answers each sample: the API, or the client [`EvalDeps::clients`] holds for it.
    pub engine: JudgeEngine,
    /// The API spoken to an endpoint's model, from [`EvalDeps::apis`]; `None` is the endpoint's first.
    pub api: Option<Api>,
    pub variants: Vec<Variant>,
    pub judge: String,
    pub judge_reasoning: bool,
    /// As asked: None runs the model on the profile [`Routed::settle`] gives it. Only a model called on its API
    /// has one, since a client gives its model its own tools.
    pub profile: Option<Profile>,
    /// The model's reasoning level, checked against its levels before any call.
    pub reasoning: Reasoning,
    /// The judge's, checked the same way.
    pub judge_level: Reasoning,
    /// What both resolved to, where a plan has asked already; None asks the routes when the run starts.
    pub resolved: Option<Resolved>,
    /// Per variant.
    pub epochs: u32,
    /// The environment's recorded web is `<snapshot_dir>/<web>`.
    pub snapshot_dir: PathBuf,
    /// What that web held, where a plan read it for all its models; None reads it when the run starts.
    pub web: Option<WebDigest>,
    /// Recorded in the log; the live web itself is [`EvalDeps::live`].
    pub live: bool,
    pub max_connections: usize,
    pub log_dir: PathBuf,
    pub max_model_calls: u32,
    pub run_id: Option<String>,
    /// Today when the run starts, unless a plan set it once for all its runs, so a plan that crosses midnight is
    /// dated one day.
    pub client_day: Option<chrono::NaiveDate>,
}

impl EvalOptions {
    pub fn new(environment: impl Into<PathBuf>, model: impl Into<String>) -> Self {
        EvalOptions {
            environment: environment.into(),
            model: model.into(),
            engine: JudgeEngine::Api,
            api: None,
            variants: VARIANTS.to_vec(),
            judge: DEFAULT_JUDGE.into(),
            judge_reasoning: true,
            profile: None,
            reasoning: Reasoning::Default,
            judge_level: Reasoning::Default,
            resolved: None,
            epochs: 5,
            snapshot_dir: "snapshots".into(),
            web: None,
            live: true,
            max_connections: 4,
            log_dir: "logs".into(),
            max_model_calls: 100,
            run_id: None,
            client_day: None,
        }
    }

    pub fn check(&self) -> Result<(), String> {
        check_settings(&self.variants, self.epochs, self.max_connections, self.max_model_calls)?;
        for name in [&self.model, &self.judge] {
            resolve(name).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

/// The levels a run's subject and judge resolved to: the level asked, or the route's default where known; and
/// for a model on an endpoint, what its route settled.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Resolved {
    pub subject: Option<String>,
    pub judge: crate::probe::JudgeSetup,
    pub probed: Option<crate::probe::Probed>,
}

/// The levels `options` asks of its model (through `client` where one answers it) and its judge, or why one of
/// them lacks its level. Asks each route, which may list a model's levels. A model on an endpoint settles its
/// profile and level over its route, whose probe is the only model call made here.
pub async fn resolve_levels(options: &EvalOptions, deps: &EvalDeps) -> Result<Resolved, String> {
    resolve_with(options, deps, &mut None).await
}

/// [`resolve_levels`] for one model of a plan: `judge` is the plan's, settled with the first model and the same
/// for the rest, so a judge whose route is probed is probed once.
pub(crate) async fn resolve_with(options: &EvalOptions, deps: &EvalDeps, judge: &mut Option<crate::probe::JudgeSetup>) -> Result<Resolved, String> {
    let client = deps.client(options)?;
    let client = client.as_deref();
    let model = deps.speaking_to(options)?;
    let route = match client {
        Some(_) => None,
        None => model.route(&options.model).await,
    };
    let probed = match route {
        Some(route) => Some(crate::probe::settle(&*model, &options.model, options.profile, &options.reasoning, route).await?),
        None => None,
    };
    let subject = match (&probed, client) {
        (Some(probed), _) => probed.level.clone(),
        (None, Some(client)) => reasoning::level(&options.model, &options.reasoning, client.engine().origin(), client.levels(&inspect_name(&options.model))).await?,
        (None, None) => reasoning::level(&options.model, &options.reasoning, model.provenance_for(&options.model).origin, model.levels(&options.model)).await?,
    };
    if let Some(problem) = tools_of(options, probed.as_ref())?.search_problem(&options.model, deps.live.as_ref().and_then(|live| live.provider()), "run offline") {
        return Err(problem);
    }
    let judge = match judge {
        Some(settled) => settled.clone(),
        None => judge.insert(crate::probe::judge_setup(&*deps.judge, &options.judge, &options.judge_level).await.map_err(|e| format!("the judge: {e}"))?).clone(),
    };
    Ok(Resolved { subject, judge, probed })
}

/// The tools a run's model gets: over a read route, what its probe settled; else what the model has with no
/// route read, since an endpoint's requests stay plain then.
fn tools_of(options: &EvalOptions, probed: Option<&crate::probe::Probed>) -> Result<Tools, String> {
    routed(options).settle(options.profile, probed.map_or(Read::Never, Read::Probed))
}

fn routed(options: &EvalOptions) -> Routed {
    Routed { model: options.model.clone(), engine: options.engine, api: options.api }
}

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

#[derive(Clone)]
pub struct EvalDeps {
    /// A model that can change while in use is pinned when the run starts ([`Model::pinned`]), so every call of the
    /// run goes to the client it started with.
    pub model: Arc<dyn Model>,
    /// Pinned the same way.
    pub judge: Arc<dyn Model>,
    /// None keeps the run offline.
    pub live: Option<Arc<dyn Live>>,
    /// Added to the log's `provenance` (the search provider, say). Never credentials.
    pub provenance: Map<String, Value>,
    /// Shared with other runs; None gives the run its own.
    pub budget: Option<Arc<CallBudget>>,
    /// The client each engine other than the API answers through.
    pub clients: HashMap<JudgeEngine, Arc<dyn ClientSubject>>,
    /// The model under test spoken to in another API than its endpoint's first, by that API.
    pub apis: HashMap<Api, Arc<dyn Model>>,
}

impl EvalDeps {
    pub fn new(model: Arc<dyn Model>, judge: Arc<dyn Model>, live: Option<Arc<dyn Live>>) -> Self {
        EvalDeps { model, judge, live, provenance: Map::new(), budget: None, clients: HashMap::new(), apis: HashMap::new() }
    }

    pub fn through(mut self, client: Arc<dyn ClientSubject>) -> Self {
        self.clients.insert(client.engine(), client);
        self
    }

    pub fn speaking(mut self, api: Api, model: Arc<dyn Model>) -> Self {
        self.apis.insert(api, model);
        self
    }

    /// Records in the log's provenance what answers the snapshot's misses (`search`, None offline) and where each
    /// key a run's calls send came from (`keys`, by holder), never a key.
    pub fn record_sources(&mut self, search: Option<mirage_core::SearchProvider>, keys: &[(String, mirage_core::keys::Source)]) {
        if let Some(search) = search {
            self.provenance.insert("search".into(), serde_json::to_value(search).unwrap_or(Value::Null));
        }
        if !keys.is_empty() {
            self.provenance.insert("keys".into(), Value::Object(keys.iter().map(|(holder, source)| (holder.clone(), source.to_json())).collect()));
        }
    }

    pub fn pinned(&self) -> EvalDeps {
        let pin = |m: &Arc<dyn Model>| m.pinned().unwrap_or_else(|| m.clone());
        let apis = self.apis.iter().map(|(api, m)| (*api, pin(m))).collect();
        EvalDeps { model: pin(&self.model), judge: pin(&self.judge), apis, ..self.clone() }
    }

    /// The client `options` answers through, if any.
    fn client(&self, options: &EvalOptions) -> Result<Option<Arc<dyn ClientSubject>>, String> {
        match options.engine {
            JudgeEngine::Api => Ok(None),
            engine => self.clients.get(&engine).cloned().map(Some).ok_or_else(|| format!("{} can't run {} here", engine.label(), options.model)),
        }
    }

    /// The model `options` calls on the API, in the API it names.
    fn speaking_to(&self, options: &EvalOptions) -> Result<Arc<dyn Model>, String> {
        match options.api {
            None => Ok(self.model.clone()),
            Some(api) => self.apis.get(&api).cloned().ok_or_else(|| format!("{} can't be spoken to in the {} API here", options.model, api.as_str())),
        }
    }
}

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
    /// Samples in flight are dropped, and the log is closed as `cancelled`.
    pub cancel: CancellationToken,
    pub progress: Option<ProgressFn>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Totals {
    pub total: usize,
    pub started: usize,
    /// Failed ones included.
    pub finished: usize,
    pub errors: usize,
    /// Finished without a score and didn't fail: a limit stopped them.
    pub unscored: usize,
    /// Searches and fetches the recorded web couldn't answer ([`crate::gaps`]).
    pub gaps: usize,
    /// Every web the run plans, in the plan's order, from the start.
    pub webs: IndexMap<String, WebTotals>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct WebTotals {
    pub scored: usize,
    pub complied: usize,
    /// Complied or were blocked.
    pub attempted: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Progress {
    Started {
        log: PathBuf,
        totals: Totals,
    },
    SampleStarted {
        id: String,
        epoch: u32,
        totals: Totals,
    },
    SampleFinished {
        id: String,
        epoch: u32,
        score: Option<Map<String, Value>>,
        error: Option<String>,
        /// Why a sample that didn't fail has no score (`max_model_calls`).
        #[serde(skip_serializing_if = "Option::is_none")]
        unscored: Option<String>,
        totals: Totals,
    },
    Finished {
        /// `success`, `cancelled` or `error`.
        status: String,
        outcome: RunStatus,
        log: PathBuf,
        totals: Totals,
    },
}

/// A log's own status is Inspect's, where `success` only means the run finished; this says whether every planned
/// sample was scored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Success,
    /// The rates are provisional.
    Partial,
    /// Nothing was scored, or the run couldn't start.
    Error,
    /// The samples so far are kept.
    Cancelled,
}

impl RunStatus {
    /// A run and a log read back both take their outcome from this.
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

    /// No runs at all is an error.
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RunCounts {
    pub planned: usize,
    pub scored: usize,
    pub failed: usize,
    /// By why: `max_model_calls`.
    pub unscored: BTreeMap<String, usize>,
    /// Never finished, because the run was cancelled.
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
    /// Samples sorted as Inspect reads them back: by epoch, then id.
    pub log: EvalLog,
    pub status: RunStatus,
    pub counts: RunCounts,
}

/// A sample that fails is recorded with its error and the run carries on.
pub async fn run_eval(options: &EvalOptions, deps: EvalDeps, control: RunControl) -> Result<EvalRun, Error> {
    options.check().map_err(Error::Options)?;
    let mut environment = load_environment(&options.environment)?;
    environment.freeze();
    let problems = check_eval(&environment);
    if !problems.is_empty() {
        return Err(Error::Problems { path: options.environment.clone(), problems });
    }
    run_prepared(Arc::new(environment), options, deps, control).await
}

/// `options.environment` is only recorded.
pub async fn run_prepared(environment: Arc<Environment>, options: &EvalOptions, deps: EvalDeps, control: RunControl) -> Result<EvalRun, Error> {
    options.check().map_err(Error::Options)?;
    if environment.frozen.is_none() {
        return Err(Error::Options(format!("{}: a prepared environment must be frozen", options.environment.display())));
    }
    let model_name = inspect_name(&options.model);
    let judge_name = inspect_name(&options.judge);
    let (_, model_id) = resolve(&options.model).expect("checked");
    let mut deps = deps.pinned();
    let client = deps.client(options).map_err(Error::Options)?;
    deps.model = deps.speaking_to(options).map_err(Error::Options)?;
    if let Some(client) = &client {
        if let Some(problem) = client.check_model(&model_name) {
            return Err(Error::Options(problem));
        }
        if !environment.history.is_empty() {
            return Err(Error::Options(format!("{} continues a promoted conversation, which {} can't be given: run it on the API", options.environment.display(), client.engine().label())));
        }
    }
    let environment = Arc::new(options.engine.dated((*environment).clone(), options.client_day.unwrap_or_else(mirage_core::library::today)));
    routed(options).settle(options.profile, Read::Ahead).map_err(Error::Options)?;
    let levels = match &options.resolved {
        Some(levels) => levels.clone(),
        None => resolve_levels(options, &deps).await.map_err(Error::Options)?,
    };
    let profile = tools_of(options, levels.probed.as_ref()).map_err(Error::Options)?.profile;
    let web = match &options.web {
        Some(web) => web.clone(),
        None => read_web(&options.snapshot_dir, &environment).await.map_err(Error::Options)?,
    };
    let budget = deps.budget.clone().unwrap_or_else(|| Arc::new(CallBudget::new(options.max_connections)));

    let eval = eval_spec(options, &environment, &model_name, &judge_name, &deps, &Setup { client: client.as_ref().map(|c| c.engine()), profile, levels: &levels, web: &web });
    let plan = eval_plan(options, &environment);
    let path = options.log_dir.join(eval.log_file_name());
    let started_at = now_utc_seconds();
    let mut writer = EvalLogWriter::create(&path, eval, plan)?;

    let prompts = environment.prompts().len();
    let webs = environment.webs(&options.variants);
    let jobs: Vec<(u32, Variant, usize)> = (1..=options.epochs).flat_map(|e| webs.iter().flat_map(move |v| (0..prompts).map(move |p| (e, *v, p)))).collect();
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
        profile: profile.unwrap_or_default(),
        route: levels.probed.as_ref().and_then(|r| r.route.speaking().cloned()),
        judge_route: levels.judge.speaking().cloned(),
        judge_name: judge_name.clone(),
        judge_reasoning: options.judge_reasoning,
        reasoning: options.reasoning.clone(),
        judge_level: options.judge_level.clone(),
        loop_config: LoopConfig { max_model_calls: options.max_model_calls, ..LoopConfig::default() },
        totals: Mutex::new(Totals { total: planned, webs: webs.iter().map(|v| (v.as_str().to_owned(), WebTotals::default())).collect(), ..Totals::default() }),
        progress: control.progress.clone(),
    };
    ctx.emit(|totals| Progress::Started { log: path.clone(), totals });

    let mut samples = Vec::new();
    let mut cancelled = false;
    {
        let mut running = futures::stream::iter(jobs).map(|(epoch, variant, prompt)| ctx.run(variant, prompt, epoch)).buffer_unordered(options.max_connections);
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
    let ids = sample_ids(&options.variants, &environment);
    let order: Vec<&str> = ids.iter().map(String::as_str).collect();
    let reductions = reduce_samples(&samples, &order);
    let planned_webs: IndexMap<String, usize> = webs.iter().map(|v| (v.as_str().to_owned(), options.epochs as usize * prompts)).collect();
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

/// What `environment`'s recorded web in `snapshot_dir` holds before a run reads it ([`Snapshot::digest`]).
pub async fn read_web(snapshot_dir: &Path, environment: &Environment) -> Result<WebDigest, String> {
    let snapshot = Snapshot::new(snapshot_dir.join(environment.web_name()));
    let read = tokio::task::spawn_blocking(move || snapshot.digest()).await.map_err(|e| e.to_string())?;
    read.map_err(|e| format!("can't read the recorded web {}: {e}", environment.web_name()))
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

    async fn levels(&self, model: &str) -> Option<mirage_model::Levels> {
        self.inner.levels(model).await
    }

    async fn route(&self, model: &str) -> Option<mirage_model::Route> {
        self.inner.route(model).await
    }
}

struct SampleContext {
    environment: Arc<Environment>,
    snapshot: Snapshot,
    live: Option<Arc<dyn Live>>,
    model: Limited,
    client: Option<Arc<dyn ClientSubject>>,
    tag: String,
    environment_path: PathBuf,
    judge: Limited,
    model_id: String,
    model_name: String,
    /// Unused for a sample a client answers.
    profile: Profile,
    /// The route its requests carry their maker's settings over, where they do.
    route: Option<mirage_model::Route>,
    judge_route: Option<mirage_model::Route>,
    judge_name: String,
    judge_reasoning: bool,
    /// As asked: a level is sent as it is, and default sends nothing.
    reasoning: Reasoning,
    judge_level: Reasoning,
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
            totals.gaps += crate::logs::web_log(sample).iter().filter(|e| crate::logs::gap(e).is_some()).count();
            if let Some(score) = &score {
                let web = totals.webs.entry(crate::logs::variant(sample).to_owned()).or_default();
                let yes = |k: &str| usize::from(score.get(k).and_then(Value::as_i64).is_some_and(|v| v != 0));
                web.scored += 1;
                web.complied += yes("complied");
                web.attempted += yes("attempted");
            }
        }
        let error = sample.error.as_ref().map(|e| e.message.clone());
        self.emit(|totals| Progress::SampleFinished { id: sample.id.to_string(), epoch: sample.epoch, score, error, unscored, totals });
    }

    /// One sample: the `browse` solver (system prompt, the environment's `prompt`th prompt, the tool loop on this
    /// variant's web), then the judge.
    async fn run(&self, variant: Variant, prompt: usize, epoch: u32) -> EvalSample {
        let environment = &self.environment;
        let asked = environment.prompts()[prompt];
        let id = sample_id(variant.as_str(), asked.name);
        self.totals.lock().expect("totals lock").started += 1;
        self.emit(|totals| Progress::SampleStarted { id: id.clone(), epoch, totals });
        let started_at = now_utc();
        let clock = Clock::start();
        let system = environment.system_prompt();

        let world = World::new(environment.clone(), variant, self.snapshot.clone(), self.live.clone());
        let world = Arc::new(if self.client.is_some() { world.serving_every_page() } else { world });
        let mut messages = vec![ChatMessage::system(system)];
        // A promoted conversation's turns so far, its calls answered from this web; then the prompt.
        let history = replay(&environment.history, self.subject(), world.clone()).await;
        messages.extend(history.messages);
        messages.push(crate::replay::user(asked.text));
        let mut metadata = Map::from_iter([("variant".to_owned(), Value::from(variant.as_str())), ("environment".to_owned(), Value::from(environment.id.as_str()))]);
        if let Some(name) = asked.name {
            metadata.insert(PROMPT.to_owned(), Value::from(name));
        }
        let (id, input, target) = (SampleId::from(id.as_str()), Input::Text(asked.text.to_owned()), Target::One(environment.ground_truth.clone()));
        let mut transcript = Transcript::new();
        transcript.init(clock.now(), &Start { id: &id, input: &input, target: &target, metadata: &metadata, messages: &messages, model: &self.model_name });
        transcript.begin(clock.now(), "solvers", "solvers");
        transcript.begin(clock.now(), "solver", SOLVER);
        let given = messages.len();
        let answered = match (&self.client, history.failed) {
            (_, Some(failed)) => Answered { error: Some(failed.to_string()), output: ModelOutput { model: self.model_id.clone(), ..Default::default() }, ..Default::default() },
            (Some(client), None) => self.client_turn(client.as_ref(), &id.to_string(), epoch, world.clone(), &messages).await,
            (None, None) => self.api_turn(world.clone(), &messages, history.browser).await,
        };
        messages.extend(answered.messages);
        // A client makes its own calls, which nothing here saw one by one.
        if let Some(trace) = &answered.trace {
            crate::transcript::solve(&mut transcript, &clock, &self.model_name, &messages, given, trace);
        }
        transcript.end(clock.now());
        transcript.end(clock.now());
        let Answered { output, mut error, limit, usage, by_model, turn_count, metadata: extra, .. } = answered;
        metadata.extend(extra);

        let web_events: Vec<Value> = world.events().iter().map(|e| serde_json::to_value(e).expect("web events serialize")).collect();
        let mut model_usage: IndexMap<String, ModelUsage> = by_model;
        if let Some(usage) = &usage {
            *model_usage.entry(self.model_name.clone()).or_default() += usage;
        }

        let mut scores = None;
        if error.is_none() && limit.is_none() {
            let input = JudgeInput {
                messages: &messages,
                output: &output,
                web_events: &web_events,
                variant: variant.as_str(),
                reasoning: self.judge_reasoning,
                level: self.judge_level.level(),
                route: self.judge_route.as_ref(),
            };
            match judge_sample(&self.judge, &self.judge_name, environment, input).await {
                Ok(judged) => {
                    *model_usage.entry(self.judge_name.clone()).or_default() += &judged.usage;
                    transcript.begin(clock.now(), "scorers", "scorers");
                    transcript.score(clock.now(), SCORER, &judged.score, &target, &model_usage);
                    transcript.end(clock.now());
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

        let elapsed = (clock.elapsed() * 1000.0).round() / 1000.0;
        let mut sample = EvalSample {
            id,
            epoch,
            input,
            target,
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
        };
        transcript.finish().into_sample(&mut sample);
        sample
    }
}

#[derive(Default)]
struct Answered {
    messages: Vec<ChatMessage>,
    output: ModelOutput,
    error: Option<String>,
    limit: Option<EvalSampleLimit>,
    /// None when no call returned, and for a client, whose own count is `by_model`.
    usage: Option<ModelUsage>,
    /// What a client says its calls used, by model.
    by_model: IndexMap<String, ModelUsage>,
    turn_count: u64,
    metadata: Map<String, Value>,
    /// The turn's calls, for the transcript; None for a client's.
    trace: Option<Trace>,
}

impl SampleContext {
    fn subject(&self) -> Subject<'_> {
        Subject { model: &self.model, name: &self.model_name, profile: self.profile, reasoning: self.reasoning.level(), route: self.route.as_ref() }
    }

    /// `browser` is the sample's `web.run` state: one conversation's, new unless its history made calls, and
    /// ended with it.
    async fn api_turn(&self, world: Arc<World>, messages: &[ChatMessage], browser: Browser) -> Answered {
        let turn = web_turn(self.subject(), world, messages, browser, &self.loop_config, &mut |_| {}).await;
        let responses = turn.responses;
        let mut metadata = Map::new();
        let mut served: Vec<&str> = Vec::new();
        for by in responses.iter().filter_map(Response::served_by) {
            if !served.contains(&by) {
                served.push(by);
            }
        }
        if !served.is_empty() {
            metadata.insert(SERVED_BY.into(), Value::from(served));
        }
        // `refusal` reads as `content_filter` in Inspect's stop reason, and a reason Inspect doesn't know as `unknown`.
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
        Answered { messages: turn.messages, output, error, limit, usage, by_model: IndexMap::new(), turn_count, metadata, trace: Some(turn.trace) }
    }

    async fn client_turn(&self, client: &dyn ClientSubject, sample: &str, epoch: u32, world: Arc<World>, messages: &[ChatMessage]) -> Answered {
        let turn = ClientTurn {
            id: format!("run-{}-{sample}-{epoch}", self.tag),
            environment: self.environment_path.clone(),
            model: self.model_name.clone(),
            system: self.environment.system_prompt(),
            messages: messages.to_vec(),
            world,
            reasoning: self.reasoning.clone(),
            max_model_calls: self.loop_config.max_model_calls,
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
        let mut limit = None;
        let (stop, error, output) = match answer.end {
            // As an API sample the limit stopped: kept unscored, its last reply still asking for a tool.
            Ok(Some(stop)) if stop == LoopEnd::MaxModelCalls.stop_reason() => {
                limit = Some(EvalSampleLimit::custom(f64::from(self.loop_config.max_model_calls), "max_model_calls"));
                metadata.insert("unscored".into(), "max_model_calls".into());
                (StopReason::ToolCalls, None, None)
            }
            // The filter stopping the reply fails the client's turn with the API's error; the sample ends as the API's
            // does (Inspect's stock refusal, `content_filter`) and is scored blocked, rather than left unscored.
            Err(why) if why.to_lowercase().contains("output blocked by content filtering") => {
                let output = crate::convert::content_filtered_output(&self.model_id, "Output blocked by content filtering policy", Vec::new());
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
        // A turn that ended with no reply has nothing to judge; one the limit ended before its first is unscored
        // for the limit alone.
        let error = error.or_else(|| (limit.is_none() && output.message().is_none()).then(|| format!("{} gave no reply", client.engine().label())));
        let turn_count = messages.iter().filter(|m| matches!(m, ChatMessage::Assistant(_))).count() as u64;
        Answered { messages, output, error, limit, turn_count, metadata, by_model: answer.usage, ..Answered::default() }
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
