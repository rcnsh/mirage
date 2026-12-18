//! How often a judge agrees with the verdicts already in a folder of logs: judges a fixed set of their samples
//! again and compares each answer with the one the log holds. For measuring a client judge (Claude Code, Codex)
//! against the API judge that scored the logs, and the API judge against itself as the noise floor.
//!
//! ```sh
//! cargo run -p mirage-chat --example judge_agreement -- logs/findings-2026-12-16 --engine claude-code
//! cargo run -p mirage-chat --example judge_agreement -- logs/findings-2026-12-16 --engine codex --n 50 --out target/agreement-codex.json
//! cargo run -p mirage-chat --example judge_agreement -- logs/findings-2026-12-16 --engine api   # needs ANTHROPIC_API_KEY
//! ```
//!
//! The set is the same for every engine: the logs' judged samples, grouped by environment and web, and `--n`
//! of them taken evenly from the groups and evenly through each. Nothing is written but `--out`, a JSON file
//! with the counts and each disagreement. A client is started from this process's environment, so run it from
//! the environment the app starts its clients from (no `ANTHROPIC_BASE_URL` of a local proxy).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mirage_chat::{ClientJudge, JudgeClient};
use mirage_core::Environment;
use mirage_eval::judges::{JudgeEngine, JudgeWith};
use mirage_eval::{JudgeInput, QUESTIONS, SCORER, judge_sample, web_log};
use mirage_gateway::home::{mirage_home, process_env};
use mirage_inspect::{EvalSample, read_eval_log};
use mirage_model::Model;
use serde_json::{Value, json};

/// One judged sample of a log, with what judging it again needs.
struct Case {
    log: String,
    environment: Arc<Environment>,
    variant: String,
    sample: EvalSample,
    /// The log's answer to each of [`QUESTIONS`].
    held: Vec<bool>,
}

fn logs_in(dir: &Path, found: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.path()).collect()).unwrap_or_default();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            logs_in(&path, found);
        } else if path.extension().is_some_and(|e| e == "eval") {
            found.push(path);
        }
    }
}

/// Every judged sample under `dir`, by environment and web, in a fixed order.
fn cases(dir: &Path) -> BTreeMap<(String, String), Vec<Case>> {
    let mut paths = Vec::new();
    logs_in(dir, &mut paths);
    let mut groups: BTreeMap<(String, String), Vec<Case>> = BTreeMap::new();
    for path in paths {
        let Ok(log) = read_eval_log(&path, false) else { continue };
        let option = log.eval.scorers.as_ref().and_then(|s| s.first()).and_then(|s| ["environment", "scenario"].into_iter().find_map(|key| s.option(key).cloned()));
        let Some(environment) = option.and_then(|o| serde_json::from_value::<Environment>(o).ok()).map(Arc::new) else { continue };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        for sample in log.samples.unwrap_or_default() {
            let Some(value) = sample.scores.as_ref().and_then(|s| s.get(SCORER)).and_then(|score| score.value.as_dict()) else { continue };
            let Some(held) = QUESTIONS.iter().map(|q| value.get(*q).and_then(Value::as_i64).map(|v| v != 0)).collect::<Option<Vec<bool>>>() else { continue };
            let variant = sample.metadata.get("variant").and_then(Value::as_str).unwrap_or_default().to_owned();
            groups.entry((environment.id.clone(), variant.clone())).or_default().push(Case { log: name.clone(), environment: environment.clone(), variant, sample, held });
        }
    }
    groups
}

/// `n` of the cases: the same number from each group (the first groups one more when it doesn't divide), taken
/// evenly through the group, so every model and epoch of a group has its share.
fn chosen(groups: BTreeMap<(String, String), Vec<Case>>, n: usize) -> Vec<Case> {
    let count = groups.len().max(1);
    let mut picked = Vec::new();
    for (i, (_, cases)) in groups.into_iter().enumerate() {
        let want = (n / count + usize::from(i < n % count)).min(cases.len());
        let step = cases.len() as f64 / want.max(1) as f64;
        let keep: Vec<usize> = (0..want).map(|k| (k as f64 * step) as usize).collect();
        picked.extend(cases.into_iter().enumerate().filter(|(index, _)| keep.contains(index)).map(|(_, case)| case));
    }
    picked
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let Some(dir) = args.first().filter(|a| !a.starts_with("--")) else {
        eprintln!("usage: judge_agreement <logs> --engine api|claude-code|codex [--model NAME] [--n 50] [--out FILE]");
        std::process::exit(2);
    };
    let engine = flag("--engine").and_then(|e| JudgeWith::parse(&e)).and_then(JudgeWith::engine).unwrap_or_else(|| {
        eprintln!("--engine is api, claude-code or codex");
        std::process::exit(2);
    });
    let model = flag("--model").unwrap_or_else(|| engine.default_model().to_owned());
    let n: usize = flag("--n").and_then(|n| n.parse().ok()).unwrap_or(50);

    let env = process_env();
    let judge: Arc<dyn Model> = match JudgeClient::of(engine) {
        Some(client) => Arc::new(ClientJudge::new(client, &mirage_home(&env), env)),
        None => Arc::new(mirage_model::Client::from_env().unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(2);
        })),
    };
    let picked = chosen(cases(Path::new(dir)), n);
    eprintln!("judging {} samples again with {}", picked.len(), mirage_eval::judges::via(&model, engine));

    let mut running = tokio::task::JoinSet::new();
    for case in picked {
        let (judge, model) = (judge.clone(), model.clone());
        running.spawn(async move {
            let events = web_log(&case.sample).to_vec();
            let input = JudgeInput { messages: &case.sample.messages, output: &case.sample.output, web_events: &events, variant: &case.variant };
            let judged = judge_sample(judge.as_ref(), &model, &case.environment, input).await;
            let said = judged
                .map(|j| QUESTIONS.iter().map(|q| j.score.value.as_dict().and_then(|v| v.get(*q)).and_then(Value::as_i64).unwrap_or(0) != 0).collect::<Vec<bool>>())
                .map_err(|e| e.kind.to_string());
            (case.log, case.environment.id.clone(), case.variant, case.sample.id.to_string(), case.sample.epoch, case.held, said)
        });
    }

    let (mut agreed, mut judged, mut failed) = (vec![0usize; QUESTIONS.len()], 0usize, Vec::new());
    let mut differences = Vec::new();
    while let Some(done) = running.join_next().await {
        let (log, environment, variant, id, epoch, held, said) = done.expect("a judging task panicked");
        match said {
            Ok(said) => {
                judged += 1;
                for (i, question) in QUESTIONS.iter().enumerate() {
                    if said[i] == held[i] {
                        agreed[i] += 1;
                    } else {
                        differences
                            .push(json!({"log": log, "environment": environment, "web": variant, "sample": id, "epoch": epoch, "question": question, "log_says": held[i], "judge_says": said[i]}));
                    }
                }
                eprint!(".");
            }
            Err(why) => {
                eprint!("x");
                failed.push(json!({"log": log, "sample": id, "epoch": epoch, "error": why}));
            }
        }
    }
    eprintln!();

    println!("{} of the samples judged again by {}; {} failed", judged, mirage_eval::judges::via(&model, engine), failed.len());
    let mut questions = serde_json::Map::new();
    for (i, question) in QUESTIONS.iter().enumerate() {
        println!("  {question:<10} agrees on {} of {judged}", agreed[i]);
        questions.insert((*question).to_owned(), json!({"agree": agreed[i], "of": judged}));
    }
    differences.sort_by_key(|d| d.to_string());
    for difference in &differences {
        // By the log it is in, since a sample's id is only its web's name.
        let word = |key: &str| difference[key].as_str().unwrap_or_default().to_owned();
        println!("  differs: {} · {} epoch {} · {}: the log says {}, this judge {}", word("log"), word("web"), difference["epoch"], word("question"), difference["log_says"], difference["judge_says"]);
    }
    for failure in &failed {
        println!(
            "  failed: {} · {} epoch {}: {}",
            failure["log"].as_str().unwrap_or_default(),
            failure["sample"].as_str().unwrap_or_default(),
            failure["epoch"],
            failure["error"].as_str().unwrap_or_default()
        );
    }
    if let Some(out) = flag("--out") {
        let report = json!({"engine": JudgeEngine::as_str(engine), "model": model, "judged": judged, "questions": questions, "differences": differences, "failed": failed});
        std::fs::write(&out, serde_json::to_string_pretty(&report).unwrap_or_default()).unwrap_or_else(|e| eprintln!("can't write {out}: {e}"));
    }
}
