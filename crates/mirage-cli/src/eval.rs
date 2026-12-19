//! The environment and eval commands.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mirage_chat::{Client, EngineSubject};
use mirage_core::keys::Holder;
use mirage_core::preview::PreviewServer;
use mirage_core::{Live, Snapshot, Variant, World, load_environment};
use mirage_eval::judges::JudgeEngine;
use mirage_eval::{CancellationToken, EvalDeps, RecordOptions, RecordSummary, RunPlan, RunStatus, format_table, latest_run, run_plan, summarize};
use mirage_gateway::home::{mirage_home, process_env};
use mirage_inspect::read_eval_log;
use mirage_model::{Api, Model, Router};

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

fn warn_after_now(sc: &mirage_core::Environment, snapshot: &Snapshot) {
    for line in mirage_core::dates::after_now(sc, snapshot) {
        println!("warning: {line}");
    }
}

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

pub async fn record(path: &Path, queries: Vec<String>, pages: bool, top: usize, snapshot_dir: &Path, keys: Vec<(Holder, String)>) -> CliResult {
    let live: Arc<dyn Live> = live_web(false, &*crate::models::keys(keys)?)?.expect("not offline").live;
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

pub async fn preview(path: &Path, control: bool, port: u16, open: bool, offline: bool, snapshot_dir: &Path) -> CliResult {
    let live = live_web(offline, &crate::models::default_keys())?.map(|web| web.live);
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
    pub profile: Option<mirage_model::Profile>,
    pub reasoning: Vec<String>,
    pub epochs: u32,
    pub variants: String,
    pub judge: Option<String>,
    pub judge_reasoning: bool,
    pub judge_reasoning_level: mirage_model::Reasoning,
    pub offline: bool,
    pub max_connections: usize,
    pub log_dir: PathBuf,
    pub snapshot_dir: PathBuf,
    pub keys: Vec<(Holder, String)>,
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

pub async fn run(args: RunArgs) -> CliResult {
    let keys = crate::models::keys(args.keys)?;
    let web = live_web(args.offline, &keys)?;
    let live = web.as_ref().map(|web| web.live.clone());
    let models = args
        .models
        .split(',')
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(|m| crate::models::routed(m, &keys))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| CliError::invalid_value("-m / --models", e))?;
    let judge_named = args.judge.as_deref().map(|j| crate::models::judge_named(j, &keys)).transpose().map_err(|e| CliError::invalid_value("--judge", e))?;
    let mut plan = RunPlan {
        environments: args.environments,
        models,
        variants: variants(&args.variants)?,
        // A placeholder until the judge is settled below: the plan's own checks need only a name.
        judge: judge_named.as_ref().filter(|j| !j.model.is_empty()).map_or_else(|| mirage_eval::DEFAULT_JUDGE.to_owned(), |j| j.model.clone()),
        judge_reasoning: args.judge_reasoning,
        profile: args.profile,
        reasoning: mirage_eval::LevelsAsked::parse(&args.reasoning).map_err(|e| CliError::invalid_value("--reasoning", e))?,
        judge_level: args.judge_reasoning_level.clone(),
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
    // One router per API named, so one endpoint can be spoken to in both in one run.
    let routers: HashMap<Option<Api>, Arc<Router>> = plan.models.iter().map(|m| m.api).chain([None]).map(|api| (api, Arc::new(crate::models::router(&keys, api)))).collect();
    let router_for = |api: Option<Api>| routers[&api].clone();
    crate::models::check_subjects(&plan.models, &router_for, &keys).await.map_err(fail)?;
    for subject in plan.models.iter().filter(|m| m.engine == JudgeEngine::Api) {
        router_for(subject.api).check(&subject.model).map_err(|e| fail(format!("{subject}: {e}")))?;
    }
    let on_api = plan.models.iter().filter(|m| m.engine == JudgeEngine::Api).map(|m| m.model.as_str());
    if let Some(problem) = plan.search_problem(on_api, web.as_ref().map(|web| web.search)) {
        return Err(fail(format!("{problem} (MIRAGE_SEARCH=brave, or --offline)")));
    }
    let (judging, judge) = crate::models::judge(judge_named.as_ref(), &keys, |line| eprintln!("{line}")).await.map_err(fail)?;
    eprintln!("judge: {}{}", judging.label(), if args.judge_reasoning { "" } else { ", without the model's reasoning" });
    for subject in plan.models.iter().filter(|m| m.engine != JudgeEngine::Api) {
        eprintln!("{subject}: through {}, one turn of it per sample, on its own sign-in", subject.engine.label());
    }
    plan.judge = judging.model.clone();
    let client: Arc<dyn Model> = router_for(None);
    let mut deps = EvalDeps::new(client, judge, live.clone());
    for (api, router) in routers.iter().filter_map(|(api, router)| Some(((*api)?, router))) {
        deps = deps.speaking(api, router.clone());
    }
    if let Some(search) = web.as_ref().and_then(|web| serde_json::to_value(web.search).ok()) {
        deps.provenance.insert("search".into(), search);
    }
    // Where each key came from, never the key.
    let mut used = serde_json::Map::new();
    let on_api = plan.models.iter().filter(|m| m.engine == JudgeEngine::Api).map(|m| m.model.as_str());
    let judged_on_api = (judging.engine == JudgeEngine::Api).then_some(judging.model.as_str());
    for (holder, source) in on_api.chain(judged_on_api).filter_map(|name| crate::models::key_source(name, &keys)) {
        used.insert(holder, source.to_json());
    }
    if let Some((kind, source)) = web.as_ref().and_then(|web| Some((web.search.key()?, web.key.as_ref()?))) {
        used.insert(kind.as_str().to_owned(), source.to_json());
    }
    if !used.is_empty() {
        deps.provenance.insert("keys".into(), used.into());
    }
    let mut gateway = None;
    let clients: Vec<Client> = JudgeEngine::ALL.into_iter().filter(|e| plan.models.iter().any(|m| m.engine == *e)).filter_map(Client::of).collect();
    for client in clients {
        if gateway.is_none() {
            let home = mirage_home(&process_env());
            gateway = Some((crate::chat::start_gateway(&home, &plan.snapshot_dir, live.clone()).await.map_err(fail)?, home));
        }
        let (handle, home) = gateway.as_ref().expect("just started");
        deps = deps.through(Arc::new(EngineSubject::new(client.engine_on(handle, home, None), client)));
    }
    let cancel = CancellationToken::new();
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

pub fn report(logs: &[PathBuf], log_dir: &Path, routes: bool) -> CliResult {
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
    if routes {
        let (groups, alone) = mirage_eval::route_groups(&loaded);
        println!("{}", mirage_eval::format_routes(&groups, alone));
    } else {
        println!("{}", format_table(&summarize(&loaded)));
    }
    Ok(())
}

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
