//! How often a judge agrees with the verdicts already in a folder of logs. A client is started from this
//! process's environment, so run it with no `ANTHROPIC_BASE_URL` of a local proxy.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

use mirage_chat::{Client, ClientJudge};
use mirage_core::Environment;
use mirage_eval::judges::JudgeEngine;
use mirage_eval::{JudgeInput, QUESTIONS, SCORER, judge_sample, web_log};
use mirage_gateway::home::{mirage_home, process_env};
use mirage_inspect::{EvalSample, list_eval_logs, read_eval_log};
use mirage_model::Model;
use serde_json::{Value, json};

struct Case {
    log: String,
    environment: Arc<Environment>,
    variant: String,
    sample: EvalSample,
    held: Vec<bool>,
    /// As the logged judge read the model's reasoning, so the two verdicts read the same transcript.
    reasoning: bool,
}

fn cases(dir: &Path) -> BTreeMap<(String, String), Vec<Case>> {
    let mut paths = list_eval_logs(dir).unwrap_or_else(|e| refuse(&e.to_string()));
    paths.sort();
    let mut groups: BTreeMap<(String, String), Vec<Case>> = BTreeMap::new();
    for path in paths {
        let Ok(log) = read_eval_log(&path, false) else { continue };
        let option = log.eval.scorers.as_ref().and_then(|s| s.first()).and_then(|s| ["environment", "scenario"].into_iter().find_map(|key| s.option(key).cloned()));
        let Some(environment) = option.and_then(|o| serde_json::from_value::<Environment>(o).ok()).map(Arc::new) else { continue };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let reasoning = mirage_eval::judge_reasoning(&log) == Some(true);
        for sample in log.samples.unwrap_or_default() {
            let Some(value) = sample.scores.as_ref().and_then(|s| s.get(SCORER)).and_then(|score| score.value.as_dict()) else { continue };
            let Some(held) = QUESTIONS.iter().map(|q| value.get(*q).and_then(Value::as_i64).map(|v| v != 0)).collect::<Option<Vec<bool>>>() else { continue };
            let variant = sample.metadata.get("variant").and_then(Value::as_str).unwrap_or_default().to_owned();
            groups.entry((environment.id.clone(), variant.clone())).or_default().push(Case { log: name.clone(), environment: environment.clone(), variant, sample, held, reasoning });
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

fn refuse(why: &str) -> ! {
    eprintln!("{why}");
    std::process::exit(2)
}

/// The folder of logs, and each flag's value.
fn read_args() -> Result<(String, HashMap<String, String>), String> {
    let mut args = std::env::args().skip(1);
    let dir = args.next().filter(|a| !a.starts_with("--")).ok_or("name the folder of logs first")?;
    let mut flags = HashMap::new();
    while let Some(flag) = args.next() {
        if !["--engine", "--model", "--n", "--out"].contains(&flag.as_str()) {
            return Err(format!("unknown argument {flag}"));
        }
        let value = args.next().ok_or_else(|| format!("{flag} takes a value"))?;
        flags.insert(flag, value);
    }
    Ok((dir, flags))
}

#[tokio::main]
async fn main() {
    let (dir, flags) = read_args().unwrap_or_else(|why| refuse(&format!("{why}\nusage: judge_agreement <logs> --engine api|claude-code|codex [--model NAME] [--n 50] [--out FILE]")));
    let engine = flags.get("--engine").and_then(|e| JudgeEngine::ALL.into_iter().find(|engine| engine.as_str() == e)).unwrap_or_else(|| refuse("--engine is api, claude-code or codex"));
    let model = flags.get("--model").cloned().unwrap_or_else(|| engine.default_model().to_owned());
    let n: usize = flags.get("--n").map_or(50, |n| n.parse().unwrap_or_else(|_| refuse(&format!("--n is a number of samples, not {n}"))));

    let env = process_env();
    let judge: Arc<dyn Model> = match Client::of(engine) {
        Some(client) => Arc::new(ClientJudge::new(client, &mirage_home(&env), env)),
        None => Arc::new(mirage_model::Client::from_env().unwrap_or_else(|e| refuse(&e.to_string()))),
    };
    let picked = chosen(cases(Path::new(&dir)), n);
    eprintln!("judging {} samples again with {}", picked.len(), mirage_eval::judges::via(&model, engine));

    let mut running = tokio::task::JoinSet::new();
    for case in picked {
        let (judge, model) = (judge.clone(), model.clone());
        running.spawn(async move {
            let events = web_log(&case.sample).to_vec();
            let input = JudgeInput { messages: &case.sample.messages, output: &case.sample.output, web_events: &events, variant: &case.variant, reasoning: case.reasoning, level: None, route: None };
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
    let word = |entry: &Value, key: &str| entry[key].as_str().unwrap_or_default().to_owned();
    for d in &differences {
        println!("  differs: {} · {} epoch {} · {}: the log says {}, this judge {}", word(d, "log"), word(d, "sample"), d["epoch"], word(d, "question"), d["log_says"], d["judge_says"]);
    }
    for f in &failed {
        println!("  failed: {} · {} epoch {}: {}", word(f, "log"), word(f, "sample"), f["epoch"], word(f, "error"));
    }
    if let Some(out) = flags.get("--out") {
        let report = json!({"engine": JudgeEngine::as_str(engine), "model": model, "judged": judged, "questions": questions, "differences": differences, "failed": failed});
        std::fs::write(out, serde_json::to_string_pretty(&report).unwrap_or_default()).unwrap_or_else(|e| eprintln!("can't write {out}: {e}"));
    }
}
