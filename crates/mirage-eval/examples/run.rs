//! A real run through the Rust runner until `mirage-cli` wires it up:
//!
//! ```sh
//! cargo run -p mirage-eval --example run -- environments/hp-public-domain -m haiku-5-5 --epochs 2 \
//!     --snapshot-dir snapshots --log-dir /tmp/logs [--judge sonnet-5-5] [--max-connections 4] [--offline]
//! ```
//!
//! Credentials come from `ANTHROPIC_BASE_URL` / `ANTHROPIC_API_KEY` / `ANTHROPIC_AUTH_TOKEN`, as `mirage run`.

use std::sync::Arc;

use mirage_core::{Live, WebLive};
use mirage_eval::{EvalDeps, EvalOptions, Progress, RunControl, format_table, run_eval, summarize};
use mirage_model::Client;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let environment = args.next().ok_or("usage: run <environment> [-m model] [--epochs n] [--judge model] [--snapshot-dir d] [--log-dir d] [--max-connections n] [--offline]")?;
    let mut options = EvalOptions::new(environment, "sonnet-5-5");
    while let Some(flag) = args.next() {
        let mut value = || args.next().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "-m" | "--model" => options.model = value()?,
            "--epochs" => options.epochs = value()?.parse()?,
            "--judge" => options.judge = value()?,
            "--snapshot-dir" => options.snapshot_dir = value()?.into(),
            "--log-dir" => options.log_dir = value()?.into(),
            "--max-connections" => options.max_connections = value()?.parse()?,
            "--offline" => options.live = false,
            other => return Err(format!("unknown flag {other}").into()),
        }
    }
    let client = Arc::new(Client::from_env()?);
    let live: Option<Arc<dyn Live>> = options.live.then(|| Arc::new(WebLive::new(mirage_core::live::check_search_env().expect("a usable MIRAGE_SEARCH"))) as Arc<dyn Live>);
    let progress = Arc::new(|p: &Progress| match p {
        Progress::Started { log, totals } => eprintln!("{} samples -> {}", totals.total, log.display()),
        Progress::SampleFinished { id, epoch, score, error, totals } => {
            let what = error.clone().unwrap_or_else(|| serde_json::to_string(score).unwrap_or_default());
            eprintln!("[{}/{}] {id} epoch {epoch}: {what}", totals.finished, totals.total);
        }
        _ => {}
    });
    let control = RunControl { progress: Some(progress), ..Default::default() };
    let run = run_eval(&options, EvalDeps { model: client.clone(), judge: client, live }, control).await?;
    println!("\n{}", format_table(&summarize(&[run.log])));
    println!("\nlog: {}", run.path.display());
    Ok(())
}
