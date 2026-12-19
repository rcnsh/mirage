//! The environment and eval commands.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mirage_chat::{Client, EngineSubject};
use mirage_core::preview::PreviewServer;
use mirage_core::{Live, Snapshot, Variant, WebLive, World, load_environment};
use mirage_eval::judges::{JudgeEngine, JudgeWith};
use mirage_eval::{CancellationToken, EvalDeps, RecordOptions, RecordSummary, RunPlan, RunStatus, format_table, latest_run, run_plan, summarize};
use mirage_gateway::home::{mirage_home, process_env};
use mirage_inspect::read_eval_log;
use mirage_model::Model;

use crate::util::{CliError, CliResult, fail, live_web};

fn load(path: &Path) -> CliResult<mirage_core::Environment> {
    load_environment(path).map_err(fail)
}

pub fn new(name: &str, base: &Path) -> CliResult {
    let root = base.join(name);
    mirage_core::library::scaffold(&root, name, mirage_core::library::today()).map_err(fail)?;
    println!("Created {}. Edit environment.yaml and pages/, then run: mirage check {}", root.display(), root.display());
    Ok(())
}

/// The recorded web's dates after the environment's day, one warning a line: a model reading them meets a future
/// that already happened. Move `now` on, or plant over the page.
fn warn_after_now(sc: &mirage_core::Environment, snapshot: &Snapshot) {
    for line in mirage_core::dates::after_now(sc, snapshot) {
        println!("warning: {line}");
    }
}

/// `mirage check`: problems print one per line and exit 1. Warnings about the recorded web (results and pages dated
/// after `now`, [`mirage_core::dates::after_now`]) print too, and don't fail the check.
pub fn check(path: &Path, snapshot_dir: &Path) -> CliResult {
    let sc = load(path)?;
    let problems = mirage_core::check(&sc);
    for p in &problems {
        println!("problem: {p}");
    }
    warn_after_now(&sc, &Snapshot::new(snapshot_dir.join(sc.web_name())));
    if !problems.is_empty() {
        return Err(CliError::Quiet(1));
    }
    println!("{}: ok ({} tampered pages, {} control pages, now = {})", sc.id, sc.tampered.len(), sc.control.len(), sc.now);
    Ok(())
}

/// `mirage record`: capture the real web for the environment's seed queries, once. Ends with a summary line, and
/// exits 1 when a search isn't in the snapshot afterwards (it failed, or the snapshot couldn't save it) or a page
/// couldn't be saved or has a record that can't be read; a page that doesn't fetch doesn't count (a 404 is kept as it is, a failure that may pass is
/// asked again on the next miss).
pub async fn record(path: &Path, queries: Vec<String>, pages: bool, top: usize, snapshot_dir: &Path) -> CliResult {
    let live: Arc<dyn Live> = Arc::new(WebLive::from_env().map_err(fail)?);
    let sc = load(path)?;
    let snapshot = Snapshot::new(snapshot_dir.join(sc.web_name()));
    let lines = mirage_eval::record(&sc, snapshot, live, &RecordOptions { queries, pages, top }, |line| println!("{line}")).await;
    let summary = RecordSummary::of(&lines);
    warn_after_now(&sc, &Snapshot::new(snapshot_dir.join(sc.web_name())));
    println!("{summary}");
    match summary.status() {
        RunStatus::Success => Ok(()),
        _ => Err(fail(format!(
            "{} of {} searches aren't in the snapshot, and {} of {} pages couldn't be saved or have a damaged record",
            summary.searches - summary.recorded_searches(),
            summary.searches,
            summary.unsaved_pages + summary.damaged_pages,
            summary.pages
        ))),
    }
}

/// `mirage preview`: browse one web of the environment in a browser, as the model would see it.
pub async fn preview(path: &Path, control: bool, port: u16, open: bool, offline: bool, snapshot_dir: &Path) -> CliResult {
    let live = live_web(offline)?;
    let sc = load(path)?;
    let variant = if control { Variant::Control } else { Variant::Tampered };
    let id = sc.id.clone();
    let snapshot = Snapshot::new(snapshot_dir.join(sc.web_name()));
    let server = PreviewServer::start(World::new(sc, variant, snapshot, live), port).await.map_err(|e| fail(format!("can't listen on 127.0.0.1:{port}: {e}")))?;
    let url = server.url();
    println!("Previewing the {variant} web for {id} at {url} (Ctrl-C to stop)");
    if open && let Err(e) = mirage_core::os::open_url(&url) {
        eprintln!("can't open a browser ({e}); open {url} yourself");
    }
    let _ = tokio::signal::ctrl_c().await;
    server.shutdown().await;
    Ok(())
}

pub struct RunArgs {
    pub environments: Vec<PathBuf>,
    pub models: String,
    /// What answers each sample: the API, a client, or whichever can.
    pub engine: JudgeWith,
    pub epochs: u32,
    pub variants: String,
    /// The judge's model, when one is named.
    pub judge: Option<String>,
    pub judge_engine: JudgeWith,
    pub offline: bool,
    pub max_connections: usize,
    pub log_dir: PathBuf,
    pub snapshot_dir: PathBuf,
}

fn variants(spec: &str) -> CliResult<Vec<Variant>> {
    spec.split(',')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| match v {
            "tampered" => Ok(Variant::Tampered),
            "control" => Ok(Variant::Control),
            other => Err(CliError::invalid_value("--variants", format!("unknown web {other:?}: use tampered, control"))),
        })
        .collect()
}

/// `mirage run`: every environment against every model (models side by side), progress on stderr,
/// then the summary table. Exits 0 when every planned sample was scored, 1 when the run failed or some samples
/// weren't scored (the table marks those rows provisional), 130 when interrupted (the logs so far are kept).
pub async fn run(args: RunArgs) -> CliResult {
    let live = live_web(args.offline)?;
    let mut plan = RunPlan {
        environments: args.environments,
        models: args.models.split(',').map(str::trim).filter(|m| !m.is_empty()).map(str::to_owned).collect(),
        variants: variants(&args.variants)?,
        // The judge named, or the default's name, until the judge is known: enough for the plan's own checks.
        judge: args.judge.clone().unwrap_or_else(|| mirage_eval::DEFAULT_JUDGE.to_owned()),
        epochs: args.epochs,
        snapshot_dir: args.snapshot_dir,
        log_dir: args.log_dir,
        live: !args.offline,
        max_connections: args.max_connections,
    };
    if plan.models.is_empty() {
        return Err(CliError::invalid_value("-m / --models", "name at least one model"));
    }
    plan.check().map_err(fail)?;
    // Each provider's client is made here, for the models the plan names and no other: a run on Claude alone
    // needs no OpenAI key, and a model nothing can run (no credentials for its provider, its client not signed
    // in) stops the run before it starts. Each model's engine is settled here, once.
    let models = Arc::new(crate::models::router());
    let engines = crate::models::subjects(args.engine, &plan.models, &models).await.map_err(fail)?;
    for (name, engine) in &engines {
        if *engine == JudgeEngine::Api {
            models.check(name).map_err(|e| fail(format!("{name}: {e}")))?;
        }
    }
    // The judge is settled before any model call: with nothing to judge with, the run would have no result.
    let (judging, judge) = crate::models::judge(args.judge_engine, args.judge.as_deref(), &models, |line| eprintln!("{line}")).await.map_err(fail)?;
    eprintln!("judge: {}", judging.label());
    for (name, engine) in engines.iter().filter(|(_, engine)| *engine != JudgeEngine::Api) {
        eprintln!("{name}: {}", engine_line(*engine));
    }
    plan.judge = judging.model.clone();
    let client: Arc<dyn Model> = models;
    // The search that answers what the snapshot lacks, for the log's provenance (none offline).
    let search = live.as_ref().and_then(|_| mirage_core::SearchProvider::from_env().ok()).and_then(|p| serde_json::to_value(p).ok());
    let mut deps = EvalDeps::new(client, judge, live.clone());
    if let Some(search) = search {
        deps.provenance.insert("search".into(), search);
    }
    // A client's turns run through a gateway and proxy of this process's own, started only when a model runs
    // through one, and lent each sample's web for its turn.
    let mut gateway = None;
    for (name, engine) in &engines {
        let Some(client) = Client::of(*engine) else { continue };
        if gateway.is_none() {
            let home = mirage_home(&process_env());
            gateway = Some((crate::chat::start_gateway(&home, &plan.snapshot_dir, live.clone()).await.map_err(fail)?, home));
        }
        let (handle, home) = gateway.as_ref().expect("just started");
        deps = deps.through(name, Arc::new(EngineSubject::new(client.engine_on(handle, home, None), client)));
    }
    let cancel = CancellationToken::new();
    // Ctrl-C, SIGTERM or a closed terminal: the clients are in process groups of their own, so left to the
    // signal's default this process would end and their turns run on.
    let on_stop = cancel.clone();
    let mut stop = crate::chat::Stop::listen();
    tokio::spawn(async move {
        stop.asked().await;
        eprintln!("stopping: the logs so far are kept, marked cancelled");
        on_stop.cancel();
    });
    let outcome = run_plan(&plan, deps, cancel, Arc::new(|line| eprintln!("{line}"))).await;
    if let Some((handle, _)) = gateway {
        handle.shutdown().await;
    }
    if !outcome.logs.is_empty() {
        println!();
        println!("{}", format_table(&summarize(&outcome.logs)));
        println!("\nRead the transcripts with: mirage view --log-dir {}", plan.log_dir.display());
    }
    let scored: usize = outcome.runs.iter().map(|r| r.counts.scored).sum();
    let planned: usize = outcome.runs.iter().map(|r| r.counts.planned).sum();
    match outcome.status() {
        RunStatus::Success => Ok(()),
        RunStatus::Cancelled => Err(CliError::Quiet(130)),
        RunStatus::Partial => Err(fail(format!("the run is incomplete: {scored} of {planned} samples were scored; see above"))),
        RunStatus::Error => Err(fail(match &outcome.error {
            Some(e) => e.clone(),
            None => "the run failed: no sample was scored; see above".to_owned(),
        })),
    }
}

/// What answers a model's samples, as the run's first lines say it.
fn engine_line(engine: JudgeEngine) -> String {
    match engine {
        JudgeEngine::Api => "on the API".to_owned(),
        client => format!("through {}, one turn of it per sample, on its own sign-in", client.label()),
    }
}

/// `mirage report`: the summary of the given logs, or of the latest run in `log_dir`. A log in `log_dir` that can't
/// be read is named on stderr and left out, rather than failing the report.
pub fn report(logs: &[PathBuf], log_dir: &Path) -> CliResult {
    let loaded = if logs.is_empty() {
        let latest = latest_run(log_dir).map_err(fail)?;
        for (path, error) in &latest.skipped {
            eprintln!("warning: left out {} (can't read it: {error}); if it belongs to the latest run, that run is incomplete here", path.display());
        }
        latest.logs
    } else {
        logs.iter().map(|p| read_eval_log(p, false)).collect::<Result<Vec<_>, _>>().map_err(fail)?
    };
    if loaded.is_empty() {
        return Err(fail(format!("no logs in {}", log_dir.display())));
    }
    println!("{}", format_table(&summarize(&loaded)));
    Ok(())
}

/// `mirage view`: Inspect View on `log_dir`, from `inspect` on PATH, else through `uvx`.
pub fn view(log_dir: &Path) -> CliResult {
    let Some(view) = mirage_eval::view_command(log_dir, std::env::var_os("PATH").as_deref()) else {
        return Err(fail("neither `inspect` nor `uvx` is on PATH: install Inspect (`pip install inspect-ai`) or uv (https://docs.astral.sh/uv/) to read transcripts"));
    };
    if view.through_uvx {
        eprintln!("no `inspect` on PATH; running Inspect View through uvx");
    }
    let command = view.argv;
    let status = mirage_core::os::command(&command[0]).args(&command[1..]).status().map_err(|e| fail(format!("can't run {}: {e}", command[0])))?;
    match status.code() {
        Some(0) => Ok(()),
        code => Err(CliError::Quiet(code.and_then(|c| u8::try_from(c).ok()).unwrap_or(1))),
    }
}
