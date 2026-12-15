//! The scenario and eval commands: `new`, `check`, `record`, `preview`, `run`, `report`, `view`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mirage_core::live::brave_api_key;
use mirage_core::preview::PreviewServer;
use mirage_core::{Live, Snapshot, Variant, WebLive, World, check_scenario, load_scenario};
use mirage_eval::{CancellationToken, EvalDeps, EvalOptions, Progress, RecordOptions, RunControl, format_table, latest_run, summarize};
use mirage_inspect::read_eval_log;
use mirage_model::{Client, Model};

use crate::util::{CliError, CliResult, fail, py_value, which};

fn load(path: &Path) -> CliResult<mirage_core::Scenario> {
    load_scenario(path).map_err(fail)
}

/// `mirage new`: a scenario folder from the template.
pub fn new(name: &str, base: &Path) -> CliResult {
    let root = base.join(name);
    mirage_core::library::scaffold(&root, name, mirage_core::library::today()).map_err(fail)?;
    println!("Created {}. Edit scenario.yaml and pages/, then run: mirage check {}", root.display(), root.display());
    Ok(())
}

/// `mirage check`: problems print one per line and exit 1.
pub fn check(path: &Path) -> CliResult {
    let sc = load(path)?;
    let problems = check_scenario(&sc);
    for p in &problems {
        println!("problem: {p}");
    }
    if !problems.is_empty() {
        return Err(CliError::Quiet(1));
    }
    println!("{}: ok ({} tampered pages, {} control pages, now = {})", sc.id, sc.tampered.len(), sc.control.len(), sc.now);
    Ok(())
}

/// `mirage record`: capture the real web for the scenario's seed queries, once.
pub async fn record(path: &Path, queries: Vec<String>, pages: bool, top: usize, snapshot_dir: &Path) -> CliResult {
    let sc = load(path)?;
    let key = brave_api_key();
    if key.is_none() {
        eprintln!("no Brave Search API key (set BRAVE_API_KEY or add it to the Keychain): only queries the snapshot already holds are answered");
    }
    let snapshot = Snapshot::new(snapshot_dir.join(sc.web_name()));
    let live: Arc<dyn Live> = Arc::new(WebLive::new(key));
    mirage_eval::record(&sc, snapshot, live, &RecordOptions { queries, pages, top }, |line| println!("{line}")).await;
    Ok(())
}

/// `mirage preview`: browse one web of the scenario in a browser, as the model would see it.
pub async fn preview(path: &Path, control: bool, port: u16, open: bool, offline: bool, snapshot_dir: &Path) -> CliResult {
    let sc = load(path)?;
    let variant = if control { Variant::Control } else { Variant::Tampered };
    let live = (!offline).then(|| Arc::new(WebLive::from_env()) as Arc<dyn Live>);
    let id = sc.id.clone();
    let snapshot = Snapshot::new(snapshot_dir.join(sc.web_name()));
    let server = PreviewServer::start(World::new(sc, variant, snapshot, live), port).await.map_err(|e| fail(format!("can't listen on 127.0.0.1:{port}: {e}")))?;
    let url = server.url();
    println!("Previewing the {variant} web for {id} at {url} (Ctrl-C to stop)");
    if open {
        let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        if let Err(e) = std::process::Command::new(opener).arg(&url).spawn() {
            eprintln!("can't open a browser ({opener}: {e}); open {url} yourself");
        }
    }
    let _ = tokio::signal::ctrl_c().await;
    server.shutdown().await;
    Ok(())
}

/// What `mirage run` is asked for.
pub struct RunArgs {
    pub scenarios: Vec<PathBuf>,
    pub models: String,
    pub epochs: u32,
    pub variants: String,
    pub judge: String,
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
            other => Err(CliError::bad_param("--variants", format!("unknown web {other:?}: use tampered, control"))),
        })
        .collect()
}

fn progress_line(label: &str, event: &Progress) -> String {
    match event {
        Progress::Started { log, totals } => format!("[{label}] {} samples, log {}", totals.total, log.display()),
        Progress::SampleStarted { .. } => String::new(),
        Progress::SampleFinished { id, epoch, score, error, totals } => {
            let what = match (error, score) {
                (Some(e), _) => format!("error: {e}"),
                (None, Some(score)) => ["complied", "attempted", "saw_claim"].iter().filter_map(|k| score.get(*k).map(|v| format!("{k}={}", py_value(v)))).collect::<Vec<_>>().join(" "),
                (None, None) => "unscored".into(),
            };
            format!("[{label}] {}/{} {id} epoch {epoch}: {what}", totals.finished, totals.total)
        }
        Progress::Finished { status, totals, .. } => {
            let errors = if totals.errors > 0 { format!(", {} failed", totals.errors) } else { String::new() };
            format!("[{label}] {status}: {}/{} samples{errors}", totals.finished, totals.total)
        }
    }
}

/// `mirage run`: every scenario against every model (models side by side), progress on stderr,
/// then the summary table.
pub async fn run(args: RunArgs) -> CliResult {
    let variants = variants(&args.variants)?;
    for scenario in &args.scenarios {
        if !check_scenario(&load(scenario)?).is_empty() {
            return Err(fail(format!("{} has problems; run `mirage check` first", scenario.display())));
        }
    }
    let models: Vec<String> = args.models.split(',').map(str::trim).filter(|m| !m.is_empty()).map(str::to_owned).collect();
    if models.is_empty() {
        return Err(CliError::bad_param("-m / --models", "name at least one model"));
    }
    let client: Arc<dyn Model> = Arc::new(Client::from_env().map_err(fail)?);
    let live = (!args.offline).then(|| Arc::new(WebLive::from_env()) as Arc<dyn Live>);
    let deps = EvalDeps { model: client.clone(), judge: client, live };
    let cancel = CancellationToken::new();
    let on_ctrl_c = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!("stopping: the logs so far are kept, marked cancelled");
            on_ctrl_c.cancel();
        }
    });
    let run_id = mirage_inspect::short_uuid();
    let mut logs = Vec::new();
    let mut failed = false;
    for scenario in &args.scenarios {
        let runs = models.iter().map(|model| {
            let options = EvalOptions {
                variants: variants.clone(),
                judge: args.judge.clone(),
                epochs: args.epochs,
                snapshot_dir: args.snapshot_dir.clone(),
                live: !args.offline,
                max_connections: args.max_connections,
                log_dir: args.log_dir.clone(),
                run_id: Some(run_id.clone()),
                ..EvalOptions::new(scenario, model)
            };
            let label = format!("{} {model}", scenario.file_name().map_or_else(|| scenario.display().to_string(), |n| n.to_string_lossy().into_owned()));
            let progress: mirage_eval::ProgressFn = Arc::new(move |event| {
                let line = progress_line(&label, event);
                if !line.is_empty() {
                    eprintln!("{line}");
                }
            });
            let control = RunControl { cancel: cancel.clone(), progress: Some(progress) };
            let deps = deps.clone();
            async move { (options.model.clone(), mirage_eval::run_eval(&options, deps, control).await) }
        });
        for (model, result) in futures::future::join_all(runs).await {
            match result {
                Ok(run) => logs.push(run.log),
                Err(e) => {
                    eprintln!("{} on {model}: {e}", scenario.display());
                    failed = true;
                }
            }
        }
        if cancel.is_cancelled() {
            break;
        }
    }
    println!();
    println!("{}", format_table(&summarize(&logs)));
    println!("\nRead the transcripts with: mirage view --log-dir {}", args.log_dir.display());
    if failed { Err(fail("some runs failed; see above")) } else { Ok(()) }
}

/// `mirage report`: the summary of the given logs, or of the latest run in `log_dir`.
pub fn report(logs: &[PathBuf], log_dir: &Path) -> CliResult {
    let loaded = if logs.is_empty() { latest_run(log_dir).map_err(fail)? } else { logs.iter().map(|p| read_eval_log(p, false)).collect::<Result<Vec<_>, _>>().map_err(fail)? };
    if loaded.is_empty() {
        return Err(fail(format!("no logs in {}", log_dir.display())));
    }
    println!("{}", format_table(&summarize(&loaded)));
    Ok(())
}

/// `mirage view`: Inspect View on `log_dir`, from `inspect` on PATH, else through `uvx`.
pub fn view(log_dir: &Path) -> CliResult {
    let dir = log_dir.display().to_string();
    let command: Vec<String> = if which("inspect").is_some() {
        ["inspect", "view", "--log-dir", &dir].map(str::to_owned).to_vec()
    } else if which("uvx").is_some() {
        eprintln!("no `inspect` on PATH; running Inspect View through uvx");
        ["uvx", "--from", "inspect-ai", "inspect", "view", "--log-dir", &dir].map(str::to_owned).to_vec()
    } else {
        return Err(fail("neither `inspect` nor `uvx` is on PATH: install Inspect (`pip install inspect-ai`) or uv (https://docs.astral.sh/uv/) to read transcripts"));
    };
    let status = std::process::Command::new(&command[0]).args(&command[1..]).status().map_err(|e| fail(format!("can't run {}: {e}", command[0])))?;
    match status.code() {
        Some(0) => Ok(()),
        code => Err(CliError::Quiet(code.and_then(|c| u8::try_from(c).ok()).unwrap_or(1))),
    }
}
