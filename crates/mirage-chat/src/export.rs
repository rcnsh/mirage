//! A chat as an Inspect log: one sample per branch, judged on request with the eval's own judge.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use mirage_core::Environment;
use mirage_eval::judge::{JUDGE_REASONING, SCORER, judge_eval_sample};
use mirage_eval::probe::{JudgeSetup, judge_setup};
use mirage_eval::{JUDGE_REASONING_LEVEL, REASONING, SampleFate, TOOLS, judge_generation, level_provenance, log_results, reduce_samples, scorer_metrics, scorer_params, scorer_provenance};
use mirage_inspect::{
    ChatMessage, EvalDataset, EvalError, EvalLog, EvalLogWriter, EvalPlan, EvalPlanStep, EvalResults, EvalSample, EvalSampleLimit, EvalScorer, EvalSpec, EvalStats, EvalStatus, Input, LogFinish,
    ModelOutput, ModelUsage, StopReason, Target, now_utc, now_utc_seconds, short_uuid,
};
use mirage_model::names::inspect_name;
use mirage_model::{Model, Reasoning};
use serde_json::{Map, Value, json};

use crate::ChatError;
use crate::tree::{Chat, Node, Role};

#[derive(Clone, Copy)]
pub struct Judge<'a> {
    pub model: &'a dyn Model,
    pub name: &'a str,
    /// Whether it reads the model's reasoning.
    pub reasoning: bool,
    /// Its own reasoning level; None sends what mirage always has.
    pub level: Option<&'a str>,
    /// Where the key its calls send came from, under its holder; None through a client, which sends none.
    pub key: Option<(&'a str, &'a mirage_core::keys::Source)>,
}

#[derive(Debug, Clone)]
pub struct Exported {
    pub path: PathBuf,
    pub log: EvalLog,
    pub chat: Chat,
    /// What the judge's route answered, where it was probed ([`JudgeSetup::notes`]).
    pub notes: Vec<String>,
}

/// The user node where the branch ending at `leaf` split its web from another's, if it did.
pub fn fork_point(chat: &Chat, leaf: &str) -> Option<String> {
    chat.path(Some(leaf)).into_iter().rev().find_map(|node| {
        let webs: std::collections::HashSet<Option<&str>> = node.children.iter().filter_map(|c| chat.nodes.get(c)).filter(|c| c.role == Role::Assistant).map(|c| c.web.as_deref()).collect();
        (node.role == Role::User && webs.len() > 1).then(|| node.id.clone())
    })
}

/// A chat file holds Inspect's stop reasons, plus `max_model_calls` for the runner's limit, which Inspect has no
/// name for.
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

/// The limit as Inspect records it; the turn stopped at it, so it is the calls the turn made.
fn limit_of(tip: &Node) -> Option<(&'static str, EvalSampleLimit)> {
    match tip.stop_reason.as_deref()? {
        "max_model_calls" => {
            let calls = tip.chat_messages().iter().filter(|m| matches!(m, ChatMessage::Assistant(_))).count();
            Some(("max_model_calls", EvalSampleLimit::custom(calls as f64, "max_model_calls")))
        }
        _ => None,
    }
}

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

/// One sample per branch tip. A tip a call limit stopped is kept with its limit and `unscored`, and
/// [`export_chat`] doesn't judge it.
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
                "environment_digests": digests(&path),
            });
            let (asked, level) = branch_level(&path);
            metadata[REASONING] = level_provenance(&asked, level.as_deref());
            if let Some(tools) = same(path.iter().filter(|n| n.role == Role::Assistant).map(|n| n.tools.as_deref())) {
                metadata[TOOLS] = Value::from(tools);
            }
            let keys = keys_of(path.iter().filter_map(|n| n.meta.get(crate::engines::KEYS)));
            if !keys.is_empty() {
                metadata[crate::engines::KEYS] = Value::Object(keys);
            }
            let mut model_usage: IndexMap<String, ModelUsage> = IndexMap::new();
            for (model, used) in path.iter().flat_map(|n| &n.usage) {
                *model_usage.entry(model.clone()).or_default() += used;
            }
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
                model_usage,
                ..Default::default()
            }
        })
        .collect()
}

fn digests(path: &[&Node]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for digest in path.iter().filter_map(|n| n.environment_digest.as_ref()) {
        if out.last() != Some(digest) {
            out.push(digest.clone());
        }
    }
    out
}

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

/// The level a branch's turns asked for and resolved to: one, where its turns all agree, else `mixed`, so a branch
/// pools only with branches run as it was.
fn branch_level(path: &[&Node]) -> (Reasoning, Option<String>) {
    let turns: Vec<&&Node> = path.iter().filter(|n| n.role == Role::Assistant).collect();
    let first = turns.first().map(|n| (n.reasoning.clone(), n.level.clone())).unwrap_or_default();
    if turns.iter().all(|n| (&n.reasoning, &n.level) == (&first.0, &first.1)) { first } else { (Reasoning::Level(MIXED.into()), Some(MIXED.into())) }
}

const MIXED: &str = "mixed";

/// The one tools version `turns` had, `mixed` where they differ, and None where none had one.
fn same<'a>(turns: impl IntoIterator<Item = Option<&'a str>>) -> Option<&'a str> {
    let mut turns = turns.into_iter();
    let first = turns.next()?;
    if turns.all(|version| version == first) { first } else { Some(MIXED) }
}

/// Where each holder's key came from over `turns` (each a turn's or a sample's record of it), in the order first
/// met: `mixed` for a holder whose key changed between them.
pub(crate) fn keys_of(turns: impl IntoIterator<Item = impl std::borrow::Borrow<Value>>) -> Map<String, Value> {
    let mut keys = Map::new();
    for turn in turns {
        for (holder, source) in turn.borrow().as_object().into_iter().flatten() {
            match keys.get(holder) {
                Some(first) if first != source => drop(keys.insert(holder.clone(), json!({"source": MIXED}))),
                Some(_) => {}
                None => drop(keys.insert(holder.clone(), source.clone())),
            }
        }
    }
    keys
}

/// The level every exported branch shares, or `mixed`.
fn export_level(samples: &[EvalSample]) -> Value {
    let levels: Vec<&Value> = samples.iter().filter_map(|s| s.metadata.get(REASONING)).collect();
    match levels.first() {
        Some(first) if levels.iter().all(|l| l == first) => (*first).clone(),
        Some(_) => json!({"asked": MIXED, "level": MIXED}),
        None => level_provenance(&Reasoning::Default, None),
    }
}

fn provenance(chat: &Chat, kind: mirage_core::EvalKind, judge: Option<Judge<'_>>, samples: &[EvalSample], setup: &JudgeSetup) -> Value {
    let mut out = Map::new();
    let judged = judge.map(|judge| (judge.model.provenance_for(judge.name), judge.name, judge.reasoning));
    if let Some((by, ..)) = &judged {
        out.insert("judge".into(), serde_json::to_value(by).unwrap_or(Value::Null));
    }
    out.insert("engine".into(), Value::from(chat.engine.as_str()));
    if !chat.client_prompt.is_kept() {
        out.insert("client_prompt".into(), Value::from(chat.client_prompt.as_str()));
    }
    out.extend(mirage_eval::tools_provenance(chat.profile, same(samples.iter().map(|s| s.metadata.get(TOOLS).and_then(Value::as_str)))));
    if let Some(route) = &chat.route {
        out.insert(mirage_eval::ROUTE.into(), route.provenance());
    }
    out.insert(REASONING.into(), export_level(samples));
    let judges = judge.and_then(|judge| judge.key).map(|(holder, source)| json!({holder: source.to_json()}));
    let keys = keys_of(samples.iter().filter_map(|s| s.metadata.get(crate::engines::KEYS)).chain(&judges));
    if !keys.is_empty() {
        out.insert(crate::engines::KEYS.into(), Value::Object(keys));
    }
    if let Some((by, name, reasoning)) = &judged {
        let asked = judge.and_then(|j| j.level);
        out.insert("judge_generation".into(), judge_generation(by, name, asked, setup.speaking()));
        let asked = asked.map_or(Reasoning::Default, |level| Reasoning::Level(level.to_owned()));
        out.insert(JUDGE_REASONING_LEVEL.into(), level_provenance(&asked, setup.level.as_deref()));
        if let Some(settled) = &setup.route {
            out.insert(mirage_eval::JUDGE_ROUTE.into(), settled.provenance());
        }
        out.insert(JUDGE_REASONING.into(), Value::from(*reasoning));
        out.insert("scorer".into(), scorer_provenance(kind));
    }
    Value::Object(out)
}

/// Writes the branches ending at `leaves` (or all of them) as an Inspect `.eval` log in `log_dir`. A sample the
/// judge fails on keeps the error and the log ends as `error`.
pub async fn export_chat(chat: &Chat, environment: &Environment, log_dir: &Path, judge: Option<Judge<'_>>, leaves: Option<&[String]>) -> Result<Exported, ChatError> {
    let mut samples = branch_samples(chat, leaves);
    if samples.is_empty() {
        return Err(ChatError::Refused("no finished turn to export".into()));
    }
    let setup = match judge {
        Some(judge) => {
            let asked = judge.level.map_or(Reasoning::Default, |level| Reasoning::Level(level.to_owned()));
            judge_setup(judge.model, judge.name, &asked).await.map_err(|e| ChatError::Refused(format!("the judge: {e}")))?
        }
        None => JudgeSetup::default(),
    };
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
        ("provenance".to_owned(), provenance(chat, environment.kind(), judge, &samples, &setup)),
    ]));
    eval.packages = IndexMap::from([("mirage-chat".to_owned(), env!("CARGO_PKG_VERSION").to_owned())]);
    let judge_name = judge.map(|j| inspect_name(j.name));
    if let Some(name) = &judge_name {
        eval.scorers = Some(vec![EvalScorer::new(SCORER, scorer_params(environment, name), Value::Object(scorer_metrics(environment.kind())))]);
    }
    let mut replay = EvalPlanStep { solver: "replay".into(), params: Map::new(), extra: Map::new() };
    replay.extra.insert("params_passed".into(), json!({}));
    let plan = EvalPlan { steps: vec![replay], ..Default::default() };

    let path = log_dir.join(eval.log_file_name());
    let mut writer = EvalLogWriter::create(&path, eval, plan)?;
    // A turn two branches share is in both samples' usage, and once in the log's.
    let mut model_usage: IndexMap<String, ModelUsage> = IndexMap::new();
    let mut counted = HashSet::new();
    let shared = samples.iter().flat_map(|sample| chat.path(Some(&sample.id.to_string()))).filter(|turn| counted.insert(turn.id.as_str()));
    for (name, usage) in shared.flat_map(|turn| &turn.usage) {
        *model_usage.entry(name.clone()).or_default() += usage;
    }
    for sample in &mut samples {
        let turns = std::mem::take(&mut sample.model_usage);
        let limited = matches!(SampleFate::of(sample), SampleFate::Unscored(Some(_)));
        if let (Some(judge), Some(name)) = (judge, &judge_name)
            && !limited
            && let Err(e) = judge_eval_sample(judge.model, name, judge.reasoning, judge.level, setup.speaking(), environment, sample).await
        {
            sample.error = Some(EvalError::new(e.to_string(), ""));
        }
        for (name, usage) in std::mem::replace(&mut sample.model_usage, turns) {
            *model_usage.entry(name.clone()).or_default() += &usage;
            *sample.model_usage.entry(name).or_default() += &usage;
        }
        writer.write_sample(sample)?;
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
    Ok(Exported { path, log, chat: chat.clone(), notes: setup.notes })
}
