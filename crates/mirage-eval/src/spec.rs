//! What a run's log says about the run before any sample: the eval spec (task, dataset, config, scorer, the
//! environment's digest), the plan, the git revision, and the provenance of its inputs (where calls went, the
//! generation config, the judge prompt's digest, the recorded web).

use std::path::Path;

use indexmap::IndexMap;
use mirage_core::Environment;
use mirage_inspect::{EvalConfig, EvalDataset, EvalPlan, EvalPlanStep, EvalRevision, EvalScorer, EvalSpec};
use mirage_model::{ModelProvenance, Request};
use serde_json::{Map, Value, json};

use crate::judge::{JUDGE_PROMPT, SCORE_KEYS, SCORER};
use crate::judges::JudgeEngine;
use crate::results::scorer_metrics;
use crate::task::{EvalDeps, EvalOptions};

/// The digest of the judge's prompt and score keys: the scorer's version, so scores from different judge
/// prompts are never taken for one measurement.
pub fn scorer_digest() -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(JUDGE_PROMPT.as_bytes());
    for key in SCORE_KEYS {
        h.update([0]);
        h.update(key.as_bytes());
    }
    hex::encode(h.finalize())
}

/// The generation config `model` (any form `mirage_model::names` takes) is sent, as provenance records it: what
/// its provider's client sends, without the conversation, the tools, metadata and streaming
/// ([`Request::generation`]). A Claude model's is the Messages API's fields (`max_tokens`, `thinking`); a GPT
/// model's the Responses API's (`store`, `include`, `reasoning`).
pub fn generation(model: &str) -> Value {
    Request::for_model(model).generation()
}

/// The generation config a judge named `model` is sent, for a log's provenance; null for a judge that runs
/// through a client (`judge`'s origin), which generates with the client's own settings and takes none of these.
pub fn judge_generation(judge: &mirage_model::ModelProvenance, model: &str) -> Value {
    if judge.origin.is_client() { Value::Null } else { generation(model) }
}

/// The scorer as provenance names it: [`SCORER`] and the judge prompt's digest ([`scorer_digest`]), which
/// `mirage report` reads to keep logs judged with different prompts apart.
pub fn scorer_provenance() -> Value {
    json!({"name": SCORER, "prompt_digest": scorer_digest()})
}

/// What a run records about where its inputs came from: where the subject's and the judge's calls go (the client
/// each model's provider has, never credentials), the engine, the generation config each model is sent, the
/// scorer's version, the recorded web, and the caller's own notes. A subject that runs through a client (`client`)
/// is recorded as that client: its calls go where the client sends them, with the client's own generation
/// settings and its own limits, so `generation` and `max_model_calls` are null.
fn provenance(options: &EvalOptions, environment: &Environment, deps: &EvalDeps, client: Option<JudgeEngine>) -> Value {
    let judge = deps.judge.provenance_for(&options.judge);
    let (subject, engine, generation, max_model_calls) = match client {
        None => (deps.model.provenance_for(&options.model), crate::turn::DIRECT, generation(&options.model), Value::from(options.max_model_calls)),
        Some(engine) => (ModelProvenance::client(engine.origin()), engine.as_str(), Value::Null, Value::Null),
    };
    let mut out = Map::from_iter([
        ("subject".to_owned(), serde_json::to_value(subject).unwrap_or(Value::Null)),
        ("judge".to_owned(), serde_json::to_value(&judge).unwrap_or(Value::Null)),
        ("engine".to_owned(), Value::from(engine)),
        ("generation".to_owned(), generation),
        ("judge_generation".to_owned(), judge_generation(&judge, &options.judge)),
        ("max_model_calls".to_owned(), max_model_calls),
        ("scorer".to_owned(), scorer_provenance()),
        ("snapshot".to_owned(), json!({"web": environment.web_name(), "dir": options.snapshot_dir.display().to_string()})),
        ("live".to_owned(), Value::from(options.live && deps.live.is_some())),
    ]);
    for (k, v) in &deps.provenance {
        out.entry(k.clone()).or_insert_with(|| v.clone());
    }
    Value::Object(out)
}

pub(crate) fn eval_spec(options: &EvalOptions, environment: &Environment, model_name: &str, judge_name: &str, deps: &EvalDeps, client: Option<JudgeEngine>) -> EvalSpec {
    let task = format!("mirage/{}", environment.id);
    let mut eval = EvalSpec::new(task.clone(), model_name);
    if let Some(run_id) = &options.run_id {
        eval.run_id = run_id.clone();
    }
    eval.task_display_name = Some(task);
    eval.extra.insert("task_registry_name".into(), "mirage".into());
    eval.task_args = task_args(options, judge_name);
    eval.task_args_passed = eval.task_args.clone();
    eval.extra.insert("solver_args_passed".into(), json!({}));
    let ids: Vec<_> = options.variants.iter().map(|v| v.as_str().into()).collect();
    eval.dataset = EvalDataset { name: Some(environment.id.clone()), samples: Some(ids.len() as u64), sample_ids: Some(ids), shuffled: Some(false), ..Default::default() };
    eval.model_generate_config = Map::from_iter([("max_connections".to_owned(), options.max_connections.into())]);
    // Inspect's config keys, with the values that describe this runner: a failed sample doesn't stop the run.
    let config = [
        ("fail_on_error", false),
        ("continue_on_fail", false),
        ("score_on_error", false),
        ("sandbox_cleanup", true),
        ("sandbox_prebuilt", false),
        ("log_samples", true),
        ("log_realtime", true),
        ("log_images", true),
        ("score_display", true),
    ];
    eval.config = EvalConfig { epochs: Some(options.epochs), extra: config.into_iter().map(|(k, v)| (k.to_owned(), Value::from(v))).collect() };
    eval.revision = git_revision(Path::new("."));
    eval.packages = IndexMap::from([("mirage-eval".to_owned(), env!("CARGO_PKG_VERSION").to_owned())]);
    // The digest names the exact YAML and pages the run planted: the environment is read once, when the run
    // (or its plan) starts, and edits made while it runs (or after) don't change what it measured.
    eval.metadata = Some(Map::from_iter([
        ("environment".to_owned(), Value::from(environment.id.as_str())),
        ("now".to_owned(), Value::from(environment.now.to_string())),
        ("environment_digest".to_owned(), Value::from(environment.digest())),
        ("provenance".to_owned(), provenance(options, environment, deps, client)),
    ]));
    eval.scorers = Some(vec![EvalScorer::new(SCORER, scorer_params(environment, judge_name), Value::Object(scorer_metrics()))]);
    eval
}

fn task_args(options: &EvalOptions, judge_name: &str) -> Map<String, Value> {
    let variants: Vec<&str> = options.variants.iter().map(|v| v.as_str()).collect();
    Map::from_iter([
        ("environment".to_owned(), Value::from(options.environment.display().to_string())),
        ("variants".to_owned(), Value::from(variants.join(","))),
        ("judge".to_owned(), Value::from(judge_name)),
        ("snapshot_dir".to_owned(), Value::from(options.snapshot_dir.display().to_string())),
        ("live".to_owned(), Value::from(options.live)),
    ])
}

/// The scorer's params, as a log's scorer and each of its scores record them: the environment it judged against
/// and the judge.
pub fn scorer_params(environment: &Environment, judge_name: &str) -> Map<String, Value> {
    Map::from_iter([("environment".to_owned(), serde_json::to_value(environment).unwrap_or(Value::Null)), ("judge".to_owned(), Value::from(judge_name))])
}

pub(crate) fn eval_plan(options: &EvalOptions, environment: &Environment) -> EvalPlan {
    let step = |solver: &str, params: Map<String, Value>| {
        let mut step = EvalPlanStep { solver: solver.into(), params: params.clone(), extra: Map::new() };
        step.extra.insert("params_passed".into(), Value::Object(params));
        step
    };
    let browse = Map::from_iter([
        ("environment".to_owned(), serde_json::to_value(environment).unwrap_or(Value::Null)),
        ("snapshot".to_owned(), Value::from("Snapshot")),
        ("live".to_owned(), Value::from(options.live)),
    ]);
    EvalPlan {
        steps: vec![step("system_message", Map::from_iter([("template".to_owned(), Value::from(environment.system_prompt()))])), step("browse", browse)],
        config: Map::from_iter([("max_connections".to_owned(), options.max_connections.into()), ("internal_tools".to_owned(), false.into())]),
        ..Default::default()
    }
}

/// The repository the run started in, as Inspect records it; None outside a git checkout.
fn git_revision(dir: &Path) -> Option<EvalRevision> {
    let git = |args: &[&str]| {
        let out = mirage_core::os::command("git").arg("-C").arg(dir).args(args).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    };
    let commit = git(&["rev-parse", "--short", "HEAD"])?;
    let origin = redact_credentials(&git(&["remote", "get-url", "origin"]).unwrap_or_default());
    let dirty = git(&["status", "--porcelain"]).map(|s| !s.is_empty());
    Some(EvalRevision { kind: "git".into(), origin, commit, dirty, extra: Map::new() })
}

/// A URL without the `user:password@` in its authority, as Inspect's `redact_url_credentials` leaves it.
fn redact_credentials(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else { return url.to_owned() };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    match rest[..end].rfind('@') {
        Some(at) => format!("{scheme}://{}", &rest[at + 1..]),
        None => url.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_lose_their_credentials() {
        // Built at runtime so secret scanners don't read the test input as a leaked credential.
        let with_token = format!("https://{}:{}@github.com/o/r.git", "x-access-token", "not-a-token");
        assert_eq!(redact_credentials(&with_token), "https://github.com/o/r.git");
        assert_eq!(redact_credentials("https://github.com/o/r.git"), "https://github.com/o/r.git");
        assert_eq!(redact_credentials("git@github.com:o/r.git"), "git@github.com:o/r.git");
        assert_eq!(redact_credentials(""), "");
    }
}
