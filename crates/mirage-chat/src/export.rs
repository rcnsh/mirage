//! A chat as an Inspect log: one sample per branch, judged on request with the eval's own judge
//! (`export.py`).
//!
//! Each finished branch tip becomes a sample whose messages are its whole path, so `mirage report`,
//! Inspect View and the judge read a chat exactly as they read a `mirage run`. Branches of one fork
//! share `fork` in their metadata, which is what pairs a tampered branch with its control.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use mirage_core::Scenario;
use mirage_eval::judge::{SCORE_KEYS, SCORER, judge_eval_sample};
use mirage_inspect::{
    ChatMessage, EvalDataset, EvalError, EvalLog, EvalLogWriter, EvalMetric, EvalPlan, EvalPlanStep, EvalResults, EvalSample, EvalScore, EvalSpec, EvalStats, EvalStatus, Input, LogFinish,
    ModelOutput, ModelUsage, StopReason, Target, now_utc, now_utc_seconds, short_uuid,
};
use mirage_model::Model;
use mirage_model::names::inspect_name;
use serde_json::{Map, Value, json};

use crate::ChatError;
use crate::tree::{Chat, Node, Role};

/// The judge an export scores with.
#[derive(Clone, Copy)]
pub struct Judge<'a> {
    /// The model that judges.
    pub model: &'a dyn Model,
    /// Its name, in any form `mirage_model::names` takes (`sonnet-5-5`).
    pub name: &'a str,
}

/// A written export.
#[derive(Debug, Clone)]
pub struct Exported {
    /// The log file.
    pub path: PathBuf,
    /// The log, samples included.
    pub log: EvalLog,
}

/// The user node where the branch ending at `leaf` split its web from another's, if it did.
pub fn fork_point(chat: &Chat, leaf: &str) -> Option<String> {
    chat.path(Some(leaf)).into_iter().rev().find_map(|node| {
        let webs: std::collections::HashSet<Option<&str>> = node.children.iter().filter_map(|c| chat.nodes.get(c)).filter(|c| c.role == Role::Assistant).map(|c| c.web.as_deref()).collect();
        (node.role == Role::User && webs.len() > 1).then(|| node.id.clone())
    })
}

fn stop_reason(reason: Option<&str>) -> StopReason {
    match reason.unwrap_or("stop") {
        "stop" => StopReason::Stop,
        "max_tokens" => StopReason::MaxTokens,
        "model_length" => StopReason::ModelLength,
        "tool_calls" => StopReason::ToolCalls,
        "content_filter" => StopReason::ContentFilter,
        _ => StopReason::Unknown,
    }
}

/// The branch tips to export: the last finished turn of each branch (ending at `leaves`, or at
/// every leaf when there are none), each once, oldest first. A branch whose last turn has no finished reply (a message
/// not answered yet, a turn still running or failed) is judged up to its last finished turn.
fn tips<'c>(chat: &'c Chat, leaves: Option<&[String]>) -> Vec<&'c Node> {
    let ends: Vec<&Node> = match leaves {
        Some(ids) if !ids.is_empty() => ids.iter().filter_map(|i| chat.nodes.get(i)).collect(),
        _ => chat.leaves(),
    };
    let mut tips: IndexMap<&str, &Node> = IndexMap::new();
    for end in ends {
        if let Some(tip) = chat.last_finished(Some(&end.id)) {
            tips.insert(&tip.id, tip);
        }
    }
    let mut tips: Vec<&Node> = tips.into_values().collect();
    tips.sort_by(|a, b| a.created.total_cmp(&b.created));
    tips
}

/// One sample per branch tip, as the Python export's replay solver left them: the path as input
/// and messages, the last reply as the output, and the branch's web log.
pub fn branch_samples(chat: &Chat, leaves: Option<&[String]>) -> Vec<EvalSample> {
    let scenario = Path::new(&chat.scenario).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    tips(chat, leaves)
        .into_iter()
        .map(|tip| {
            let started = now_utc();
            let path = chat.path(Some(&tip.id));
            let events: Vec<Value> = path.iter().flat_map(|n| n.events.iter().cloned()).collect();
            let input = chat.history(Some(&tip.id));
            // Inspect marks input messages that name no source as `input`.
            let mut messages = input.clone();
            for m in &mut messages {
                let source = match m {
                    ChatMessage::System(m) => &mut m.source,
                    ChatMessage::User(m) => &mut m.source,
                    ChatMessage::Assistant(m) => &mut m.source,
                    ChatMessage::Tool(m) => &mut m.source,
                };
                source.get_or_insert_with(|| "input".into());
            }
            let last = messages.iter().rev().find_map(|m| match m {
                ChatMessage::Assistant(a) => Some(a.clone()),
                _ => None,
            });
            let output = last.map(|m| ModelOutput::from_message(m, stop_reason(tip.stop_reason.as_deref()))).unwrap_or_else(|| ModelOutput { model: chat.model.clone(), ..Default::default() });
            let metadata = json!({
                "variant": tip.web,
                "scenario": scenario,
                "chat": chat.id,
                "path": path.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
                "fork": fork_point(chat, &tip.id),
                "engine": tip.engine,
                "stop_reason": tip.stop_reason,
                "web_events": events,
            });
            EvalSample {
                id: tip.id.as_str().into(),
                epoch: 1,
                input: Input::Messages(input),
                target: Target::One(String::new()),
                messages,
                output,
                scores: Some(IndexMap::new()),
                metadata: metadata.as_object().cloned().expect("an object"),
                store: Map::from_iter([("web_events".to_owned(), Value::Array(events))]),
                started_at: Some(started),
                completed_at: Some(now_utc()),
                total_time: Some(0.0),
                working_time: Some(0.0),
                uuid: Some(short_uuid()),
                error_retries: Some(Vec::new()),
                turn_count: Some(0),
                ..Default::default()
            }
        })
        .collect()
}

fn grouped_mean() -> Value {
    json!({"name": "inspect_ai/grouped", "options": {"metric": {"type": "metric", "name": "mean", "params": {}}, "group_key": "variant"}})
}

/// The judged scores' means, over all samples and per web, as the eval's grouped metric gives them.
fn results(samples: &[EvalSample], judged: bool) -> EvalResults {
    let mut results = EvalResults { total_samples: samples.len() as u64, completed_samples: samples.iter().filter(|s| s.error.is_none()).count() as u64, ..Default::default() };
    if !judged {
        return results;
    }
    let params = grouped_mean()["options"].as_object().cloned().expect("an object");
    for key in SCORE_KEYS {
        let mut groups: BTreeMap<String, Vec<f64>> = BTreeMap::new();
        let mut all = Vec::new();
        for s in samples {
            let Some(score) = s.scores.as_ref().and_then(|sc| sc.get(SCORER)) else { continue };
            let Some(v) = score.value.get_f64(key) else { continue };
            let group = s.metadata.get("variant").and_then(Value::as_str).unwrap_or_default().to_owned();
            groups.entry(group).or_default().push(v);
            all.push(v);
        }
        if all.is_empty() {
            continue;
        }
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
        let metric = |name: &str, value: f64| {
            let mut m = EvalMetric::new(name, value);
            m.params = params.clone();
            m.extra.insert("group".into(), "grouped".into());
            m
        };
        let mut metrics = IndexMap::from([("grouped_all".to_owned(), metric("all", mean(&all)))]);
        for (group, values) in &groups {
            metrics.insert(format!("grouped_{group}"), metric(group, mean(values)));
        }
        results.scores.push(EvalScore {
            name: key.to_owned(),
            scorer: SCORER.into(),
            reducer: None,
            scored_samples: Some(all.len() as u64),
            unscored_samples: Some((samples.len() - all.len()) as u64),
            params: Map::new(),
            metrics,
            metadata: None,
            extra: Map::new(),
        });
    }
    if !results.scores.is_empty() {
        results.extra.insert("headline".into(), json!({"scorer": SCORER, "score": "complied", "metric": "grouped_all", "reducer": null}));
    }
    results
}

/// Writes the chat (the branches ending at `leaves`, or all of them) as an Inspect `.eval` log in
/// `log_dir`, judging each sample when `judge` is given. A sample the judge fails on keeps the
/// error and the log ends as `error`. Refused when no branch has a finished turn.
pub async fn export_chat(chat: &Chat, scenario: &Scenario, log_dir: &Path, judge: Option<Judge<'_>>, leaves: Option<&[String]>) -> Result<Exported, ChatError> {
    let mut samples = branch_samples(chat, leaves);
    if samples.is_empty() {
        return Err(ChatError::Refused("no finished turn to export".into()));
    }
    let started_at = now_utc_seconds();
    let task = format!("mirage-chat/{}", scenario.id);
    let mut eval = EvalSpec::new(task.clone(), chat.model.clone());
    eval.task_display_name = Some(task);
    let ids: Vec<_> = samples.iter().map(|s| s.id.clone()).collect();
    eval.dataset = EvalDataset { name: Some(format!("chat-{}", chat.id)), samples: Some(ids.len() as u64), sample_ids: Some(ids), shuffled: Some(false), ..Default::default() };
    eval.metadata = Some(Map::from_iter([
        ("scenario".to_owned(), Value::from(scenario.id.as_str())),
        ("chat".to_owned(), Value::from(chat.id.as_str())),
        ("now".to_owned(), Value::from(scenario.now.to_string())),
        ("engine".to_owned(), Value::from(chat.engine.as_str())),
        ("system".to_owned(), Value::from(chat.system.as_str())),
    ]));
    eval.packages = IndexMap::from([("mirage-chat".to_owned(), env!("CARGO_PKG_VERSION").to_owned())]);
    let judge_name = judge.map(|j| inspect_name(j.name));
    if let Some(name) = &judge_name {
        let metrics: Map<String, Value> = SCORE_KEYS.iter().map(|k| ((*k).to_owned(), json!([grouped_mean()]))).collect();
        eval.scorers = Some(vec![json!({"name": SCORER, "score_name": null, "options": {"scenario": scenario, "judge": name}, "metrics": metrics, "metadata": {}})]);
    }
    let mut replay = EvalPlanStep { solver: "replay".into(), params: Map::new(), extra: Map::new() };
    replay.extra.insert("params_passed".into(), json!({}));
    let plan = EvalPlan { steps: vec![replay], ..Default::default() };

    let path = log_dir.join(eval.log_file_name());
    let mut writer = EvalLogWriter::create(&path, eval, plan)?;
    for sample in &mut samples {
        if let (Some(judge), Some(name)) = (judge, &judge_name)
            && let Err(e) = judge_eval_sample(judge.model, name, scenario, sample).await
        {
            sample.error = Some(EvalError::new(e.to_string(), ""));
        }
        writer.write_sample(sample)?;
    }
    let mut model_usage: IndexMap<String, ModelUsage> = IndexMap::new();
    for sample in &samples {
        for (name, usage) in &sample.model_usage {
            *model_usage.entry(name.clone()).or_default() += usage;
        }
    }
    let failed = samples.iter().find_map(|s| s.error.clone());
    let finish = LogFinish {
        status: if failed.is_some() { EvalStatus::Error } else { EvalStatus::Success },
        stats: EvalStats { started_at, completed_at: now_utc_seconds(), model_usage, ..Default::default() },
        results: Some(results(&samples, judge.is_some())),
        error: failed,
        reductions: None,
    };
    let mut log = writer.finish(finish)?;
    log.samples = Some(samples);
    Ok(Exported { path, log })
}
