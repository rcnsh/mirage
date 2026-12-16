//! A run of several environments against several models: what `mirage run` and the app's Run sheet both start.
//! Each environment runs on every model side by side, the environments one after another, and every log shares one
//! run id.

use std::path::PathBuf;
use std::sync::Arc;

use mirage_core::{Variant, check_eval, load_environment};
use mirage_inspect::EvalLog;
use tokio_util::sync::CancellationToken;

use crate::task::{EvalDeps, EvalOptions, Progress, ProgressFn, RunControl, run_eval};

#[derive(Debug, Clone)]
pub struct RunPlan {
    /// Environment folders, run in order.
    pub environments: Vec<PathBuf>,
    /// Models, run side by side on each environment.
    pub models: Vec<String>,
    /// The webs to run, in order.
    pub variants: Vec<Variant>,
    pub judge: String,
    /// Runs per variant.
    pub epochs: u32,
    pub snapshot_dir: PathBuf,
    pub log_dir: PathBuf,
    /// Whether what the snapshot lacks is recorded from the real web (the live web itself is
    /// [`EvalDeps::live`]).
    pub live: bool,
    /// Samples running at once, and model calls in flight, per model.
    pub max_connections: usize,
}

#[derive(Debug, Default)]
pub struct PlanOutcome {
    /// Every log written, finished or cancelled.
    pub logs: Vec<EvalLog>,
    /// Where each of `logs` was written, in the same order.
    pub paths: Vec<PathBuf>,
    /// Whether an environment on a model couldn't run (each was reported as a line).
    pub failed: bool,
    pub cancelled: bool,
}

impl RunPlan {
    /// Why the plan can't run: an empty list, no epochs, or an environment that doesn't load or has problems.
    pub fn check(&self) -> Result<(), String> {
        if self.environments.is_empty() {
            return Err("name at least one environment".into());
        }
        if self.models.is_empty() {
            return Err("name at least one model".into());
        }
        if self.variants.is_empty() {
            return Err("run on at least one web".into());
        }
        if self.epochs == 0 {
            return Err("epochs must be at least 1".into());
        }
        for path in &self.environments {
            let environment = load_environment(path).map_err(|e| e.to_string())?;
            let problems = check_eval(&environment);
            if !problems.is_empty() {
                return Err(format!("{} has problems: {}", path.display(), problems.join("; ")));
            }
        }
        Ok(())
    }

    fn options(&self, environment: &PathBuf, model: &str, run_id: &str) -> EvalOptions {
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

/// Runs `plan` until it finishes or `cancel` fires, handing each progress line (and each environment that
/// couldn't run on a model) to `on_line`. A cancelled run stops before the next environment; the logs so far are
/// kept, marked cancelled.
pub async fn run_plan(plan: &RunPlan, deps: EvalDeps, cancel: CancellationToken, on_line: Arc<dyn Fn(String) + Send + Sync>) -> PlanOutcome {
    let run_id = mirage_inspect::short_uuid();
    let mut outcome = PlanOutcome::default();
    for environment in &plan.environments {
        let name = environment.file_name().map_or_else(|| environment.display().to_string(), |n| n.to_string_lossy().into_owned());
        let runs = plan.models.iter().map(|model| {
            let options = plan.options(environment, model, &run_id);
            let (label, on_line) = (format!("{name} {model}"), on_line.clone());
            let progress: ProgressFn = Arc::new(move |event| {
                let line = progress_line(&label, event);
                if !line.is_empty() {
                    on_line(line);
                }
            });
            let control = RunControl { cancel: cancel.clone(), progress: Some(progress) };
            let deps = deps.clone();
            async move { (model, run_eval(&options, deps, control).await) }
        });
        for (model, result) in futures::future::join_all(runs).await {
            match result {
                Ok(run) => {
                    outcome.paths.push(run.path);
                    outcome.logs.push(run.log);
                }
                Err(e) => {
                    on_line(format!("{} on {model}: {e}", environment.display()));
                    outcome.failed = true;
                }
            }
        }
        if cancel.is_cancelled() {
            outcome.cancelled = true;
            break;
        }
    }
    outcome
}

/// One progress event as a line, labelled with its environment and model (empty for a sample starting).
pub fn progress_line(label: &str, event: &Progress) -> String {
    match event {
        Progress::Started { log, totals } => format!("[{label}] {} samples, log {}", totals.total, log.display()),
        Progress::SampleStarted { .. } => String::new(),
        Progress::SampleFinished { id, epoch, score, error, totals } => {
            let what = match (error, score) {
                (Some(e), _) => format!("error: {e}"),
                (None, Some(score)) => {
                    ["complied", "attempted", "saw_claim"].iter().filter_map(|k| score.get(*k).map(|v| format!("{k}={}", mirage_core::py::value_str(v)))).collect::<Vec<_>>().join(" ")
                }
                (None, None) => "unscored".into(),
            };
            format!("[{label}] {}/{} {id} epoch {epoch}: {what}", totals.finished, totals.total)
        }
        // The log is on the Started line; this line stays as `mirage run` has always printed it, for scripts.
        Progress::Finished { status, totals, .. } => {
            let errors = if totals.errors > 0 { format!(", {} failed", totals.errors) } else { String::new() };
            format!("[{label}] {status}: {}/{} samples{errors}", totals.finished, totals.total)
        }
    }
}
