//! The environment and eval commands.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mirage_chat::start;
use mirage_chat::{Client, EngineSubject};
use mirage_core::keys::{Holder, Picks};
use mirage_core::preview::PreviewServer;
use mirage_core::{Live, Snapshot, Variant, World, load_environment};
use mirage_eval::judges::JudgeEngine;
use mirage_eval::{CancellationToken, ClientSubject, RecordOptions, RecordSummary, RunPlan, RunStatus, format_table, latest_run, run_plan, summarize};
use mirage_gateway::home::{mirage_home, process_env};
use mirage_inspect::read_eval_log;

use crate::models::Here;
use crate::util::{CliError, CliResult, KEY_HELP, existing_path, fail, live_web, on_off};

fn load(path: &Path) -> CliResult<mirage_core::Environment> {
    load_environment(path).map_err(fail)
}

pub fn new(name: &str, base: &Path) -> CliResult {
    let root = base.join(name);
    mirage_core::library::scaffold(&root, name, mirage_core::library::today()).map_err(fail)?;
    println!("Created {}. Edit environment.yaml and pages/, then run: mirage check {}", root.display(), root.display());
    Ok(())
}

/// What the recorded web shows of an environment that the environment alone doesn't.
fn warn_on_record(sc: &mirage_core::Environment, snapshot: &Snapshot) {
    for line in mirage_core::world::repeated_edits(sc, snapshot).into_iter().chain(mirage_core::dates::after_now(sc, snapshot)) {
        println!("warning: {line}");
    }
}

pub fn check(path: &Path, snapshot_dir: &Path) -> CliResult {
    let sc = load(path)?;
    let problems = mirage_core::check(&sc);
    for p in &problems {
        println!("problem: {p}");
    }
    warn_on_record(&sc, &Snapshot::new(snapshot_dir.join(sc.web_name())));
    if !problems.is_empty() {
        return Err(CliError::Quiet(1));
    }
    println!("{}: ok ({} tampered pages, {} control pages, now = {})", sc.id, sc.tampered.len(), sc.control.len(), sc.now);
    Ok(())
}

pub async fn record(path: &Path, queries: Vec<String>, pages: bool, top: usize, requests: bool, snapshot_dir: &Path, keys: Vec<(Holder, String)>) -> CliResult {
    let live: Arc<dyn Live> = live_web(false, &*crate::models::keys(keys)?)?.expect("not offline").live;
    let sc = load(path)?;
    let snapshot = Snapshot::new(snapshot_dir.join(sc.web_name()));
    let lines = mirage_eval::record(&sc, snapshot, live, &RecordOptions { queries, pages, top, requests }, |line| println!("{line}")).await;
    let summary = RecordSummary::of(&lines);
    warn_on_record(&sc, &Snapshot::new(snapshot_dir.join(sc.web_name())));
    println!("{summary}");
    match summary.status() {
        RunStatus::Success => Ok(()),
        _ => Err(fail(format!(
            "{} of {} searches aren't in the snapshot, and of {} pages {} couldn't be saved or have a damaged record and {} failed and weren't kept",
            summary.searches - summary.recorded_searches(),
            summary.searches,
            summary.pages,
            summary.unsaved_pages + summary.damaged_pages,
            summary.asked_again_pages
        ))),
    }
}

pub async fn preview(path: &Path, control: bool, port: u16, open: bool, offline: bool, snapshot_dir: &Path, keys: Vec<(Holder, String)>) -> CliResult {
    let live = live_web(offline, &*crate::models::keys(keys)?)?.map(|web| web.live);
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

#[derive(clap::Args)]
pub struct RunArgs {
    #[arg(required = true, value_parser = existing_path)]
    pub environments: Vec<PathBuf>,
    /// Comma-separated, each MODEL[@ROUTE]. A model alone is called on its own API with mirage's tools: Claude
    /// models (opus-5-5, anthropic/claude-haiku-5-5), OpenAI models (gpt-6-luna, openai/gpt-6-luna), and
    /// models on a custom endpoint in the keys file, named by its host or short name
    /// (ai-gateway.vercel.sh/zai/glm-5.3, vercel/zai/glm-5.3). Each provider needs its key: ANTHROPIC_API_KEY or
    /// OPENAI_API_KEY, or one saved in the keys file (--key). @claude-code or @codex answers each sample with one
    /// turn of that client on its own sign-in (Claude models through Claude Code, OpenAI models through Codex),
    /// reported apart from the API. @messages or @responses speaks that API to an endpoint, else its first.
    /// One model on two routes is two subjects: -m opus-5-5,opus-5-5@claude-code.
    #[arg(short = 'm', long, default_value = "sonnet-5-5")]
    pub models: String,
    /// The web tools a model on the API gets: native (its maker's own: Claude's web_search and web_fetch,
    /// GPT's web.run) or neutral (LangChain's brave_search and deepagents' fetch_url, the same for every
    /// model; its searches need a web recorded through Brave). Default: native where mirage knows the
    /// model's maker, else neutral. Runs on each profile are reported apart.
    #[arg(long, value_name = "native|neutral")]
    pub profile: Option<mirage_model::Profile>,
    /// The model's reasoning level, in its vendor's names (low, high, xhigh, max, ...), or default: what each
    /// model's route gives it. LEVEL sets every model's; MODEL=LEVEL one model's on any route, MODEL@ROUTE=LEVEL on that route (repeatable). A level a model
    /// doesn't have is refused before any call. Runs at different levels are reported apart.
    #[arg(long, value_name = "LEVEL|MODEL[@ROUTE]=LEVEL")]
    pub reasoning: Vec<String>,
    /// Runs per model per variant.
    #[arg(long, default_value_t = 5)]
    pub epochs: u32,
    #[arg(long, default_value = "tampered,control")]
    pub variants: String,
    /// The model that scores each sample, MODEL[@ROUTE] as -m takes one: sonnet-5-5 on the API,
    /// sonnet-5-5@claude-code or gpt-6.1-terra@codex through the client's own sign-in, one run of it per
    /// verdict; @claude-code or @codex alone judges with that client's default model. Default: sonnet-5-5
    /// on the API.
    #[arg(long)]
    pub judge: Option<String>,
    /// Whether the judge reads the model's reasoning: on or off. Only what the provider returns: Claude's and
    /// GPT's are summaries. Logs judged each way are reported apart.
    #[arg(long, default_value = "on", value_name = "on|off", value_parser = on_off, action = clap::ArgAction::Set)]
    pub judge_reasoning: bool,
    /// The judge's own reasoning level, as --reasoning names one. Logs judged at different levels are reported apart.
    #[arg(long, default_value = "default", value_name = "LEVEL")]
    pub judge_reasoning_level: mirage_model::Reasoning,
    /// Fail queries and pages the snapshot lacks instead of recording them.
    #[arg(long)]
    pub offline: bool,
    #[arg(long, default_value_t = 4, value_parser = clap::builder::RangedU64ValueParser::<usize>::new().range(1..))]
    pub max_connections: usize,
    #[arg(long = "key", value_name = "PROVIDER=NAME", help = KEY_HELP, value_parser = Picks::parse_one)]
    pub keys: Vec<(Holder, String)>,
    #[arg(long, default_value = "logs")]
    pub log_dir: PathBuf,
    #[arg(long, default_value = "snapshots")]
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
    // `mirage chat export` takes `none`; here it would be read as a model's name and fail every sample at its verdict.
    if args.judge.as_deref().is_some_and(|judge| judge.trim().eq_ignore_ascii_case("none")) {
        return Err(CliError::invalid_value("--judge", "a run is always judged: name a model (sonnet-5-5, @claude-code); only `mirage chat export` takes none"));
    }
    let judge_named = args.judge.as_deref().map(|j| crate::models::judge_named(j, &keys)).transpose().map_err(|e| CliError::invalid_value("--judge", e))?;
    let plan = RunPlan {
        environments: args.environments,
        models,
        variants: variants(&args.variants)?,
        judge: String::new(),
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
    let clients = crate::models::clients(&keys);
    let here = Here::new(&clients);
    let (choice, judge_api) = crate::models::judge_choice(judge_named.as_ref()).map_err(|e| CliError::invalid_value("--judge", e))?;
    let ready = start::ready(plan, &choice, judge_api, web.as_ref().map(|web| web.search), &here).await.map_err(|refusal| fail(here.refusal(&refusal, judge_named.is_some())))?;
    ready.notes().into_iter().for_each(|line| eprintln!("{line}"));
    let mut gateway = None;
    let mut through: Vec<Arc<dyn ClientSubject>> = Vec::new();
    for client in JudgeEngine::ALL.into_iter().filter(|e| ready.plan.models.iter().any(|m| m.engine == *e)).filter_map(Client::of) {
        if gateway.is_none() {
            let home = mirage_home(&process_env());
            gateway = Some((crate::chat::start_gateway(&home, &ready.plan.snapshot_dir, live.clone()).await.map_err(fail)?, home));
        }
        let (handle, home) = gateway.as_ref().expect("just started");
        through.push(Arc::new(EngineSubject::new(client.engine_on(handle, home, None), client)));
    }
    let (deps, _) = ready.deps(&clients, |client| here.client_judge(client), through, web.as_ref());
    let plan = ready.plan;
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
        RunStatus::Error => Err(fail(outcome.error.clone().unwrap_or_else(|| "the run failed: no sample was scored; see above".to_owned()))),
    }
}

pub fn report(logs: &[PathBuf], log_dir: &Path, compare: Option<&str>) -> CliResult {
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
    match compare {
        Some("route") => {
            let (groups, alone) = mirage_eval::route_groups(&loaded);
            println!("{}", mirage_eval::format_routes(&groups, alone));
        }
        Some("prompt") => println!("{}", format_table(&mirage_eval::summarize_by_prompt(&loaded))),
        _ => println!("{}", format_table(&summarize(&loaded))),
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
