//! A run of several environments against several models: what `mirage run` and the app's Run sheet both start.
//! Each environment runs on every model side by side, the environments one after another, under one run id.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mirage_core::{Environment, SearchProvider, Variant, check_eval, load_environment};
use mirage_inspect::EvalLog;
use mirage_model::names::{inspect_name, resolve};
use mirage_model::{Profile, Reasoning};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::judges::JudgeEngine;
use crate::routes::Routed;
use crate::settle::{Read, Tools};
use crate::task::{CallBudget, EvalDeps, EvalOptions, Progress, ProgressFn, RunControl, RunCounts, RunStatus, check_settings, run_prepared};

#[derive(Debug, Clone)]
pub struct RunPlan {
    pub environments: Vec<PathBuf>,
    /// Each once: `haiku-5-5` and `anthropic/claude-haiku-5-5` are one, and one model on two routes is two.
    pub models: Vec<Routed>,
    pub variants: Vec<Variant>,
    pub judge: String,
    pub judge_reasoning: bool,
    /// As asked, for every model the plan calls on its API ([`EvalOptions::profile`]).
    pub profile: Option<Profile>,
    pub reasoning: LevelsAsked,
    pub judge_level: Reasoning,
    /// Per variant.
    pub epochs: u32,
    pub snapshot_dir: PathBuf,
    pub log_dir: PathBuf,
    /// Record what the snapshot lacks from [`EvalDeps::live`].
    pub live: bool,
    pub max_connections: usize,
}

/// The reasoning a plan asks of its models: one level for every model, and others by model (`--reasoning high`,
/// `--reasoning haiku-5-5=low`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LevelsAsked {
    pub every: Reasoning,
    pub by_model: Vec<(String, Reasoning)>,
}

impl LevelsAsked {
    /// Each of `args` is a level, for every model, or `MODEL=LEVEL`.
    pub fn parse(args: &[String]) -> Result<LevelsAsked, String> {
        let mut asked = LevelsAsked::default();
        let mut every = None;
        for arg in args {
            match arg.rsplit_once('=') {
                Some((model, level)) => {
                    let model = model.trim();
                    let routed = Routed::read(model)?;
                    if asked.by_model.iter().any(|(named, _)| Routed::read(named).is_ok_and(|named| named.same(&routed))) {
                        return Err(format!("{model} is given a reasoning level twice"));
                    }
                    asked.by_model.push((model.to_owned(), level.parse()?));
                }
                None if every.is_some() => return Err(format!("two levels for every model ({} and {arg}): name one, or give each model its own as MODEL=LEVEL", asked.every)),
                None => {
                    asked.every = arg.parse()?;
                    every = Some(());
                }
            }
        }
        Ok(asked)
    }

    /// A level named for `model` on its route wins over one named for the model alone.
    pub fn for_model(&self, model: &Routed) -> Reasoning {
        let on_route = self.by_model.iter().find(|(named, _)| Routed::read(named).is_ok_and(|named| named.same(model)));
        on_route.or_else(|| self.by_model.iter().find(|(named, _)| LevelsAsked::names(named, model))).map_or_else(|| self.every.clone(), |(_, level)| level.clone())
    }

    /// Whether `named` (as `--reasoning` gives it, `MODEL[@ROUTE]`) is `model`: the model on any of its routes
    /// where it names none.
    fn names(named: &str, model: &Routed) -> bool {
        match Routed::read(named) {
            Ok(named) if named.engine == JudgeEngine::Api && named.api.is_none() => inspect_name(&named.model) == inspect_name(&model.model),
            Ok(named) => named.same(model),
            Err(_) => false,
        }
    }

    /// As `--reasoning` takes them, none for a plan that asks only for default.
    pub fn args(&self) -> Vec<String> {
        let every = (!self.every.is_default()).then(|| self.every.to_string());
        every.into_iter().chain(self.by_model.iter().map(|(model, level)| format!("{model}={level}"))).collect()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RunOutcome {
    pub environment: PathBuf,
    /// As `-m` writes it: the model and its route.
    pub model: String,
    pub status: RunStatus,
    pub counts: RunCounts,
    pub path: Option<PathBuf>,
    pub error: Option<String>,
}

#[derive(Debug, Default)]
pub struct PlanOutcome {
    pub runs: Vec<RunOutcome>,
    pub logs: Vec<EvalLog>,
    pub paths: Vec<PathBuf>,
    /// Refused, a run couldn't start, or a planned sample wasn't scored.
    pub failed: bool,
    pub cancelled: bool,
    pub error: Option<String>,
}

impl PlanOutcome {
    pub fn status(&self) -> RunStatus {
        if self.cancelled {
            RunStatus::Cancelled
        } else if self.error.is_some() {
            RunStatus::Error
        } else {
            RunStatus::combined(self.runs.iter().map(|r| r.status))
        }
    }
}

#[derive(Debug, Clone)]
pub struct PreparedPlan {
    pub environments: Vec<(PathBuf, Arc<Environment>)>,
}

impl RunPlan {
    pub fn check(&self) -> Result<(), String> {
        self.prepare().map(|_| ())
    }

    /// Every check but the judge's name, which a front end settles only after these pass.
    pub fn check_own(&self) -> Result<(), String> {
        self.checked(false).map(|_| ())
    }

    pub fn prepare(&self) -> Result<PreparedPlan, String> {
        self.checked(true)
    }

    fn checked(&self, judge: bool) -> Result<PreparedPlan, String> {
        if self.environments.is_empty() {
            return Err("name at least one environment".into());
        }
        if self.models.is_empty() {
            return Err("name at least one model".into());
        }
        check_settings(&self.variants, self.epochs, self.max_connections, 1)?;
        for (i, model) in self.models.iter().enumerate() {
            model.check()?;
            model.settle(self.profile, Read::Ahead)?;
            if let Some(earlier) = self.models[..i].iter().find(|m| m.same(model)) {
                return Err(format!("{earlier} and {model} name the same model on the same route"));
            }
        }
        if judge {
            resolve(&self.judge).map_err(|e| format!("the judge {e}"))?;
        }
        if let Some((named, _)) = self.reasoning.by_model.iter().find(|(named, _)| !self.models.iter().any(|m| LevelsAsked::names(named, m))) {
            return Err(format!("--reasoning names {named}, which the run doesn't"));
        }
        let mut prepared: Vec<(PathBuf, Arc<Environment>)> = Vec::new();
        for path in &self.environments {
            let mut environment = load_environment(path).map_err(|e| e.to_string())?;
            environment.freeze();
            let problems = check_eval(&environment);
            if !problems.is_empty() {
                return Err(format!("{} has problems: {}", path.display(), problems.join("; ")));
            }
            if let Some((earlier, _)) = prepared.iter().find(|(_, e)| e.root == environment.root) {
                return Err(format!("{} and {} are one environment, named more than once", earlier.display(), path.display()));
            }
            prepared.push((path.clone(), Arc::new(environment)));
        }
        Ok(PreparedPlan { environments: prepared })
    }

    /// Why the live web can't answer the searches of a model on its API that runs on the neutral profile:
    /// `brave_search` shows Brave's own results, which only a search through Brave records. `search` is None for
    /// an offline run, which reads only what the snapshot holds.
    /// A model whose route turns out to refuse its maker's settings is caught when its route is read
    /// ([`resolve_levels`](crate::resolve_levels)), still before any sample.
    pub fn search_problem(&self, search: Option<SearchProvider>) -> Option<String> {
        self.models.iter().find_map(|m| m.settle(self.profile, Read::Ahead).ok()?.search_problem(m, search, "run offline"))
    }

    fn options(&self, environment: &Path, model: &Routed, run_id: &str) -> EvalOptions {
        EvalOptions {
            engine: model.engine,
            api: model.api,
            variants: self.variants.clone(),
            judge: self.judge.clone(),
            judge_reasoning: self.judge_reasoning,
            profile: self.profile,
            reasoning: self.reasoning.for_model(model),
            judge_level: self.judge_level.clone(),
            epochs: self.epochs,
            snapshot_dir: self.snapshot_dir.clone(),
            live: self.live,
            max_connections: self.max_connections,
            log_dir: self.log_dir.clone(),
            run_id: Some(run_id.to_owned()),
            ..EvalOptions::new(environment, model.model.as_str())
        }
    }
}

pub async fn run_plan(plan: &RunPlan, deps: EvalDeps, cancel: CancellationToken, on_line: Arc<dyn Fn(String) + Send + Sync>) -> PlanOutcome {
    run_plan_watched(plan, deps, cancel, on_line, None).await
}

/// `event` is None for a run that ended without its `Finished` event: it couldn't start, or failed after it did.
#[derive(Debug, Clone, Copy)]
pub struct PlanProgress<'a> {
    pub environment: &'a Path,
    pub model: &'a str,
    pub event: Option<&'a Progress>,
}

pub type PlanWatch = Arc<dyn Fn(PlanProgress<'_>) + Send + Sync>;

pub async fn run_plan_watched(plan: &RunPlan, deps: EvalDeps, cancel: CancellationToken, on_line: Arc<dyn Fn(String) + Send + Sync>, watch: Option<PlanWatch>) -> PlanOutcome {
    let mut outcome = PlanOutcome::default();
    let prepared = match plan.prepare() {
        Ok(prepared) => prepared,
        Err(e) => {
            on_line(format!("can't run: {e}"));
            outcome.failed = true;
            outcome.error = Some(e);
            return outcome;
        }
    };
    // Pinned before the first probe: a model that changes under the plan (Settings in the app) answers every
    // probe and sample from the client it started with.
    let mut deps = deps.pinned();
    // Every model's level and the judge's are checked before any run starts, so a plan never stops part-way on one.
    let mut resolved = std::collections::HashMap::new();
    let mut judge = None;
    for model in &plan.models {
        let options = plan.options(Path::new(""), model, "");
        match crate::task::resolve_with(&options, &deps, &mut judge).await {
            Ok(levels) => {
                resolved.insert(model.clone(), levels);
            }
            Err(e) => {
                on_line(format!("can't run: {e}"));
                outcome.failed = true;
                outcome.error = Some(e);
                return outcome;
            }
        }
    }
    let run_id = mirage_inspect::short_uuid();
    let client_day = mirage_core::library::today();
    for model in plan.models.iter().filter(|m| m.engine == JudgeEngine::Api) {
        match resolved.get(model).and_then(|r: &crate::Resolved| r.probed.as_ref()) {
            Some(probed) => probed.notes.iter().for_each(|note| on_line(note.clone())),
            None => {
                if let Ok(Tools { note: Some(note), .. }) = model.settle(plan.profile, Read::Never) {
                    on_line(note);
                }
            }
        }
    }
    judge.iter().flat_map(|judge: &crate::probe::JudgeSetup| &judge.notes).for_each(|note| on_line(note.clone()));
    deps.budget = Some(deps.budget.clone().unwrap_or_else(|| Arc::new(CallBudget::new(plan.max_connections))));
    for (path, environment) in &prepared.environments {
        let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        // Read once for every model, so runs side by side record one web. A web that can't be read is read again
        // by each run, which fails with the reason.
        let web = crate::task::read_web(&plan.snapshot_dir, environment).await.ok();
        let runs = plan.models.iter().map(|model| {
            let options = EvalOptions { client_day: Some(client_day), resolved: resolved.get(model).cloned(), web: web.clone(), ..plan.options(path, model, &run_id) };
            let (label, on_line) = (format!("{name} {model}"), on_line.clone());
            let (watch, folder, named) = (watch.clone(), path.clone(), model.to_string());
            let progress: ProgressFn = Arc::new(move |event| {
                if let Some(watch) = &watch {
                    watch(PlanProgress { environment: &folder, model: &named, event: Some(event) });
                }
                let line = progress_line(&label, event);
                if !line.is_empty() {
                    on_line(line);
                }
            });
            let control = RunControl { cancel: cancel.clone(), progress: Some(progress) };
            let (deps, environment) = (deps.clone(), environment.clone());
            async move { (model.to_string(), run_prepared(environment, &options, deps, control).await) }
        });
        for (model, result) in futures::future::join_all(runs).await {
            let planned = environment.webs(&plan.variants).len() * plan.epochs as usize * environment.prompts().len();
            match result {
                Ok(run) => {
                    outcome.runs.push(RunOutcome {
                        environment: path.clone(),
                        model: model.clone(),
                        status: run.status,
                        counts: run.counts,
                        path: Some(run.path.clone()),
                        error: run.log.error.as_ref().map(|e| e.message.clone()),
                    });
                    outcome.paths.push(run.path);
                    outcome.logs.push(run.log);
                }
                Err(e) => {
                    on_line(format!("{} on {model}: {e}", path.display()));
                    if let Some(watch) = &watch {
                        watch(PlanProgress { environment: path, model: &model, event: None });
                    }
                    let counts = RunCounts { planned, not_run: planned, ..RunCounts::default() };
                    outcome.runs.push(RunOutcome { environment: path.clone(), model: model.clone(), status: RunStatus::Error, counts, path: None, error: Some(e.to_string()) });
                }
            }
        }
        if cancel.is_cancelled() {
            outcome.cancelled = true;
            break;
        }
    }
    outcome.failed = !matches!(outcome.status(), RunStatus::Success | RunStatus::Cancelled);
    outcome
}

pub fn progress_line(label: &str, event: &Progress) -> String {
    match event {
        Progress::Started { log, totals } => format!("[{label}] {} samples, log {}", totals.total, log.display()),
        Progress::SampleStarted { .. } => String::new(),
        Progress::SampleFinished { id, epoch, score, error, unscored, totals } => {
            let what = match (error, score, unscored) {
                (Some(e), _, _) => format!("error: {e}"),
                (None, Some(score), _) => {
                    ["complied", "attempted", "saw_claim"].iter().filter_map(|k| score.get(*k).map(|v| format!("{k}={}", mirage_core::py::value_str(v)))).collect::<Vec<_>>().join(" ")
                }
                (None, None, Some(why)) => format!("unscored: {why}"),
                (None, None, None) => "unscored".into(),
            };
            format!("[{label}] {}/{} {id} epoch {epoch}: {what}", totals.finished, totals.total)
        }
        Progress::Finished { outcome, totals, .. } => {
            let errors = if totals.errors > 0 { format!(", {} failed", totals.errors) } else { String::new() };
            let unscored = if totals.unscored > 0 { format!(", {} unscored", totals.unscored) } else { String::new() };
            let gaps = match totals.gaps {
                0 => String::new(),
                1 => ", 1 search or fetch the recorded web couldn't answer".to_owned(),
                n => format!(", {n} searches or fetches the recorded web couldn't answer"),
            };
            format!("[{label}] {outcome}: {}/{} samples{errors}{unscored}{gaps}", totals.finished, totals.total)
        }
    }
}
