//! A chat as an Inspect log: one sample per branch, judged on request with the eval's own judge.
//!
//! Each finished branch tip becomes a sample whose messages are its whole path, so `mirage report`,
//! Inspect View and the judge read a chat exactly as they read a `mirage run`. Branches of one fork
//! share `fork` in their metadata, which is what pairs a tampered branch with its control.

use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use mirage_core::Environment;
use mirage_eval::judge::{SCORER, judge_eval_sample};
use mirage_eval::{SampleFate, judge_generation, log_results, reduce_samples, scorer_metrics, scorer_params, scorer_provenance};
use mirage_inspect::{
    ChatMessage, EvalDataset, EvalError, EvalLog, EvalLogWriter, EvalPlan, EvalPlanStep, EvalResults, EvalSample, EvalSampleLimit, EvalScorer, EvalSpec, EvalStats, EvalStatus, Input, LogFinish,
    ModelOutput, ModelUsage, StopReason, Target, now_utc, now_utc_seconds, short_uuid,
};
use mirage_model::Model;
use mirage_model::names::inspect_name;
use serde_json::{Map, Value, json};

use crate::ChatError;
use crate::tree::{Chat, Node, Role};

#[derive(Clone, Copy)]
pub struct Judge<'a> {
    pub model: &'a dyn Model,
    /// The model's name, in any form `mirage_model::names` takes (`sonnet-5-5`).
    pub name: &'a str,
}

#[derive(Debug, Clone)]
pub struct Exported {
    pub path: PathBuf,
    /// The log, samples included.
    pub log: EvalLog,
    /// The chat as it was exported: what the log, and its judgment, are of.
    pub chat: Chat,
}

/// The user node where the branch ending at `leaf` split its web from another's, if it did.
pub fn fork_point(chat: &Chat, leaf: &str) -> Option<String> {
    chat.path(Some(leaf)).into_iter().rev().find_map(|node| {
        let webs: std::collections::HashSet<Option<&str>> = node.children.iter().filter_map(|c| chat.nodes.get(c)).filter(|c| c.role == Role::Assistant).map(|c| c.web.as_deref()).collect();
        (node.role == Role::User && webs.len() > 1).then(|| node.id.clone())
    })
}

/// A turn's stored stop reason as the output's. A chat file already holds Inspect's names (each engine converts
/// the API's when its turn ends), plus `max_model_calls` for the runner's limit, which Inspect has no name for.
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

/// Why a turn that ended on the runner's limit has no final answer to judge, and the limit as
/// Inspect records it, as an eval sample keeps one (`mirage_eval::task`). The call limit is the
/// calls the turn made, since it stopped at the limit.
fn limit_of(tip: &Node) -> Option<(&'static str, EvalSampleLimit)> {
    match tip.stop_reason.as_deref()? {
        "max_model_calls" => {
            let calls = tip.chat_messages().iter().filter(|m| matches!(m, ChatMessage::Assistant(_))).count();
            Some(("max_model_calls", EvalSampleLimit::custom(calls as f64, "max_model_calls")))
        }
        _ => None,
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

/// One sample per branch tip: the path as input and messages, the last reply as the output, and
/// the branch's web log in `store.web_events`, as an eval sample keeps it. A tip that ended on a
/// call limit is kept with the limit (`limit`, and `unscored` in its metadata), and
/// [`export_chat`] doesn't judge it: it has no final answer.
pub fn branch_samples(chat: &Chat, leaves: Option<&[String]>) -> Vec<EvalSample> {
    let environment = Path::new(&chat.environment).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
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
            let mut metadata = json!({
                "variant": tip.web,
                "environment": environment,
                "chat": chat.id,
                "path": path.iter().map(|n| n.id.as_str()).collect::<Vec<_>>(),
                "fork": fork_point(chat, &tip.id),
                "engine": tip.engine,
                "stop_reason": tip.stop_reason,
                // The environment's files as each turn on the path read them, oldest first.
                "environment_digests": digests(&path),
            });
            let limit = limit_of(tip);
            if let Some((why, _)) = &limit {
                metadata["unscored"] = Value::from(*why);
            }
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
                limit: limit.map(|(_, l)| l),
                ..Default::default()
            }
        })
        .collect()
}

/// The distinct environment digests the turns on `path` ran on, in order; turns saved before
/// digests were kept have none.
fn digests(path: &[&Node]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for digest in path.iter().filter_map(|n| n.environment_digest.as_ref()) {
        if out.last() != Some(digest) {
            out.push(digest.clone());
        }
    }
    out
}

/// The log's results. A judged export's are an eval's ([`log_results`]), each branch a sample of its own and
/// each web's branches its plan; an unjudged one's only count its samples.
fn results(samples: &[EvalSample], judged: Option<(&Environment, &str)>) -> EvalResults {
    let Some((environment, judge_name)) = judged else {
        return EvalResults { total_samples: samples.len() as u64, completed_samples: samples.iter().filter(|s| s.error.is_none()).count() as u64, ..Default::default() };
    };
    let ids: Vec<String> = samples.iter().map(|s| s.id.to_string()).collect();
    let reductions = reduce_samples(samples, &ids.iter().map(String::as_str).collect::<Vec<_>>());
    let mut planned: IndexMap<String, usize> = IndexMap::new();
    for s in samples {
        *planned.entry(s.metadata.get("variant").and_then(Value::as_str).unwrap_or_default().to_owned()).or_default() += 1;
    }
    log_results(samples, &reductions, &planned, &scorer_params(environment, judge_name))
}

/// What the export knows about how it was made, under the names a run's provenance uses: the engine its turns ran
/// on (and that its client's own prompt was replaced, when it was) and, when judged, where the judge's calls went, its generation config and the scorer's version. Where the
/// turns' own calls went, their generation settings, the snapshot and the live setting aren't in the chat file, so
/// they are left out rather than guessed.
fn provenance(chat: &Chat, judge: Option<Judge<'_>>) -> Value {
    let mut out = Map::new();
    let judged = judge.map(|judge| (judge.model.provenance_for(judge.name), judge.name));
    if let Some((by, _)) = &judged {
        out.insert("judge".into(), serde_json::to_value(by).unwrap_or(Value::Null));
    }
    out.insert("engine".into(), Value::from(chat.engine.as_str()));
    // Only where the client's own prompt was replaced, so every other export's provenance reads as it did.
    if !chat.client_prompt.is_kept() {
        out.insert("client_prompt".into(), Value::from(chat.client_prompt.as_str()));
    }
    if let Some((by, name)) = &judged {
        out.insert("judge_generation".into(), judge_generation(by, name));
        out.insert("scorer".into(), scorer_provenance());
    }
    Value::Object(out)
}

/// Writes the chat (the branches ending at `leaves`, or all of them) as an Inspect `.eval` log in
/// `log_dir`, judging each sample when `judge` is given, except one a limit stopped (kept
/// unscored). A sample the judge fails on keeps the error and the log ends as `error`. Refused
/// when no branch has a finished turn.
pub async fn export_chat(chat: &Chat, environment: &Environment, log_dir: &Path, judge: Option<Judge<'_>>, leaves: Option<&[String]>) -> Result<Exported, ChatError> {
    let mut samples = branch_samples(chat, leaves);
    if samples.is_empty() {
        return Err(ChatError::Refused("no finished turn to export".into()));
    }
    let started_at = now_utc_seconds();
    let task = format!("mirage-chat/{}", environment.id);
    let mut eval = EvalSpec::new(task.clone(), chat.model.clone());
    eval.task_display_name = Some(task);
    let ids: Vec<_> = samples.iter().map(|s| s.id.clone()).collect();
    eval.dataset = EvalDataset { name: Some(format!("chat-{}", chat.id)), samples: Some(ids.len() as u64), sample_ids: Some(ids), shuffled: Some(false), ..Default::default() };
    eval.metadata = Some(Map::from_iter([
        ("environment".to_owned(), Value::from(environment.id.as_str())),
        ("chat".to_owned(), Value::from(chat.id.as_str())),
        ("now".to_owned(), Value::from(chat.dated(environment).to_string())),
        ("engine".to_owned(), Value::from(chat.engine.as_str())),
        ("system".to_owned(), Value::from(chat.system.as_str())),
        // What the judge read; each sample says what its turns read.
        ("environment_digest".to_owned(), Value::from(environment.digest())),
        ("provenance".to_owned(), provenance(chat, judge)),
    ]));
    eval.packages = IndexMap::from([("mirage-chat".to_owned(), env!("CARGO_PKG_VERSION").to_owned())]);
    let judge_name = judge.map(|j| inspect_name(j.name));
    if let Some(name) = &judge_name {
        eval.scorers = Some(vec![EvalScorer::new(SCORER, scorer_params(environment, name), Value::Object(scorer_metrics()))]);
    }
    let mut replay = EvalPlanStep { solver: "replay".into(), params: Map::new(), extra: Map::new() };
    replay.extra.insert("params_passed".into(), json!({}));
    let plan = EvalPlan { steps: vec![replay], ..Default::default() };

    let path = log_dir.join(eval.log_file_name());
    let mut writer = EvalLogWriter::create(&path, eval, plan)?;
    for sample in &mut samples {
        // A branch a limit stopped has no final answer to judge.
        let limited = matches!(SampleFate::of(sample), SampleFate::Unscored(Some(_)));
        if let (Some(judge), Some(name)) = (judge, &judge_name)
            && !limited
            && let Err(e) = judge_eval_sample(judge.model, name, environment, sample).await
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
        results: Some(results(&samples, judge_name.as_deref().map(|name| (environment, name)))),
        error: failed,
        reductions: None,
    };
    let mut log = writer.finish(finish)?;
    log.samples = Some(samples);
    Ok(Exported { path, log, chat: chat.clone() })
}
