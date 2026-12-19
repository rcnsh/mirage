//! A run of several environments against several models: what `mirage run` and the app's Run sheet both start.
//! Each environment runs on every model side by side, the environments one after another, and every log shares one
//! run id. The plan is checked and its environments prepared (loaded, frozen, checked) before anything is called
//! or written, so every model reads the same environment, and calls in flight to any one model stay within one
//! budget across the whole plan.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mirage_core::{Environment, Variant, check_eval, load_environment};
use mirage_inspect::EvalLog;
use mirage_model::names::{inspect_name, resolve};
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::task::{CallBudget, EvalDeps, EvalOptions, Progress, ProgressFn, RunControl, RunCounts, RunStatus, check_settings, run_prepared};

#[derive(Debug, Clone)]
pub struct RunPlan {
    /// Environment folders, run in order, each once.
    pub environments: Vec<PathBuf>,
    /// Models, run side by side on each environment, each once (`haiku-5-5` and `anthropic/claude-haiku-5-5` are
    /// one), from any provider mirage calls (`gpt-6-luna`).
    pub models: Vec<String>,
    /// The webs to run, in order, each once.
    pub variants: Vec<Variant>,
    pub judge: String,
    /// Runs per variant.
    pub epochs: u32,
    pub snapshot_dir: PathBuf,
    pub log_dir: PathBuf,
    /// Whether what the snapshot lacks is recorded from the real web (the live web itself is
    /// [`EvalDeps::live`]).
    pub live: bool,
    /// Samples running at once per run, and model calls in flight per model across the whole plan (a judge that
    /// judges every model, or is one of them, included).
    pub max_connections: usize,
}

/// What became of one environment on one model.
#[derive(Debug, Clone, Serialize)]
pub struct RunOutcome {
    /// The environment folder, as the plan names it.
    pub environment: PathBuf,
    /// The model, as the plan names it.
    pub model: String,
    pub status: RunStatus,
    pub counts: RunCounts,
    /// The log, when the run got as far as writing one.
    pub path: Option<PathBuf>,
    /// Why the run couldn't start or finish, or the log's error.
    pub error: Option<String>,
}

#[derive(Debug, Default)]
pub struct PlanOutcome {
    /// Each environment on each model that started, in plan order.
    pub runs: Vec<RunOutcome>,
    /// Every log written, finished or cancelled.
    pub logs: Vec<EvalLog>,
    /// Where each of `logs` was written, in the same order.
    pub paths: Vec<PathBuf>,
    /// Whether the plan fell short: it was refused, a run couldn't start, or a planned sample wasn't scored
    /// ([`status`](Self::status) says which). Each problem was reported as a line.
    pub failed: bool,
    pub cancelled: bool,
    /// Why the plan was refused before it started.
    pub error: Option<String>,
}

impl PlanOutcome {
    /// The plan's status over its runs ([`RunStatus::combined`]): cancelled if it was stopped, success if every
    /// run scored every sample, error if it was refused or nothing was scored, partial otherwise.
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

/// A plan's environments, loaded once, frozen and checked: what every model in the plan reads.
#[derive(Debug, Clone)]
pub struct PreparedPlan {
    /// Each of [`RunPlan::environments`], in order.
    pub environments: Vec<(PathBuf, Arc<Environment>)>,
}

impl RunPlan {
    /// Why the plan can't run: an empty list, a duplicate, no epochs, a model that can't run or judge, or an
    /// environment that doesn't load or has problems.
    pub fn check(&self) -> Result<(), String> {
        self.prepare().map(|_| ())
    }

    /// [`check`](Self::check), keeping the environments it loaded: each frozen as it was read, so the plan runs
    /// on exactly what was checked, whatever happens to the files after.
    pub fn prepare(&self) -> Result<PreparedPlan, String> {
        if self.environments.is_empty() {
            return Err("name at least one environment".into());
        }
        if self.models.is_empty() {
            return Err("name at least one model".into());
        }
        check_settings(&self.variants, self.epochs, self.max_connections, 1)?;
        for (i, model) in self.models.iter().enumerate() {
            resolve(model).map_err(|e| e.to_string())?;
            if let Some(earlier) = self.models[..i].iter().find(|m| inspect_name(m) == inspect_name(model)) {
                return Err(format!("{earlier} and {model} name the same model"));
            }
        }
        resolve(&self.judge).map_err(|e| format!("the judge {e}"))?;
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

    fn options(&self, environment: &Path, model: &str, run_id: &str) -> EvalOptions {
        EvalOptions {
            variants: self.variants.clone(),
            judge: self.judge.clone(),
            epochs: self.epochs,
            snapshot_dir: self.snapshot_dir.clone(),
            live: self.live,
            max_connections: self.max_connections,
            log_dir: self.log_dir.clone(),
            run_id: Some(run_id.to_owned()),
            ..EvalOptions::new(environment, model)
        }
    }
}

/// Runs `plan` until it finishes or `cancel` fires, handing each progress line (and each problem) to `on_line`. A
/// plan that can't run is refused before any model call or file, with one line saying why. A cancelled run stops
/// before the next environment; the logs so far are kept, marked cancelled. The subject and judge are pinned
/// once for the whole plan ([`EvalDeps::pinned`]).
pub async fn run_plan(plan: &RunPlan, deps: EvalDeps, cancel: CancellationToken, on_line: Arc<dyn Fn(String) + Send + Sync>) -> PlanOutcome {
    run_plan_watched(plan, deps, cancel, on_line, None).await
}

/// One run's progress within a plan: the environment folder and model as the plan names them, and the event.
/// `None` is a run that ended without its `Finished` event: it couldn't start, or failed after it did.
#[derive(Debug, Clone, Copy)]
pub struct PlanProgress<'a> {
    pub environment: &'a Path,
    pub model: &'a str,
    pub event: Option<&'a Progress>,
}

/// What [`run_plan_watched`] hands every progress event to, a sample starting included.
pub type PlanWatch = Arc<dyn Fn(PlanProgress<'_>) + Send + Sync>;

/// [`run_plan`], with every run's progress also handed to `watch` as it is, for a caller that shows each run
/// (its log, its counts so far) and not only the lines.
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
    let run_id = mirage_inspect::short_uuid();
    // One day for every run of the plan that goes through a client.
    let client_day = mirage_core::library::today();
    let mut deps = deps.pinned();
    deps.budget = Some(deps.budget.clone().unwrap_or_else(|| Arc::new(CallBudget::new(plan.max_connections))));
    for (path, environment) in &prepared.environments {
        let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        let runs = plan.models.iter().map(|model| {
            let options = EvalOptions { client_day: Some(client_day), ..plan.options(path, model, &run_id) };
            let (label, on_line) = (format!("{name} {model}"), on_line.clone());
            let (watch, folder, named) = (watch.clone(), path.clone(), model.clone());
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
            async move { (model, run_prepared(environment, &options, deps, control).await) }
        });
        for (model, result) in futures::future::join_all(runs).await {
            let planned = plan.variants.len() * plan.epochs as usize;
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
                        watch(PlanProgress { environment: path, model, event: None });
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

/// One progress event as a line, labelled with its environment and model (empty for a sample starting).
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
        // The log is on the Started line. The status is the run's outcome, which is the log's status for a run that
        // scored everything (`success`) or nothing (`error`), and `partial` for one in between.
        Progress::Finished { outcome, totals, .. } => {
            let errors = if totals.errors > 0 { format!(", {} failed", totals.errors) } else { String::new() };
            let unscored = if totals.unscored > 0 { format!(", {} unscored", totals.unscored) } else { String::new() };
            format!("[{label}] {outcome}: {}/{} samples{errors}{unscored}", totals.finished, totals.total)
        }
    }
}
