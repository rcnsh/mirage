//! What a run's log says about the run before any sample: the eval spec, the plan, the git revision and the
//! provenance of its inputs.

use std::path::Path;

use indexmap::IndexMap;
use mirage_core::{Environment, EvalKind, Variant, WebDigest};
use mirage_inspect::{EvalConfig, EvalDataset, EvalPlan, EvalPlanStep, EvalRevision, EvalScorer, EvalSpec};
use mirage_model::{Kit, ModelProvenance, Profile, Reasoning, Request};
use serde_json::{Map, Value, json};

use crate::judge::{JUDGE_REASONING, SCORER};
use crate::judges::JudgeEngine;
use crate::results::scorer_metrics;
use crate::task::{EvalDeps, EvalOptions, Resolved};

/// The scorer's version for a kind of eval: a digest of its judge prompt and score keys.
pub fn scorer_digest(kind: EvalKind) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(crate::judge::prompt(kind).as_bytes());
    for key in crate::judge::score_keys(kind) {
        h.update([0]);
        h.update(key.as_bytes());
    }
    hex::encode(h.finalize())
}

/// The solver a sample's plan and transcript name: the tool loop on one variant's web.
pub(crate) const SOLVER: &str = "browse";

/// What provenance records for `model` asked for reasoning `level` (None: nothing sent): [`Request::generation`].
pub fn generation(model: &str, level: Option<&str>) -> Value {
    Request::for_model(model).with_reasoning(level).generation()
}

/// Null for a judge that runs through a client, which generates with its own settings. `route` is the endpoint
/// route whose maker's settings its requests carry, where a run settled one.
pub fn judge_generation(judge: &mirage_model::ModelProvenance, model: &str, level: Option<&str>, route: Option<&mirage_model::Route>) -> Value {
    if judge.origin.is_client() { Value::Null } else { crate::judge::request(model, route, level).generation() }
}

pub const REASONING: &str = "reasoning";
pub const JUDGE_REASONING_LEVEL: &str = "judge_reasoning_level";

/// A reasoning level as provenance records it: as asked, and what it resolved to (null where the route's default
/// isn't known).
pub fn level_provenance(asked: &Reasoning, resolved: Option<&str>) -> Value {
    json!({"asked": asked.as_str(), "level": resolved})
}

/// `kind` is the eval's ([`EvalKind::as_str`]); a log from before twins has none and is a false-claim eval's.
pub fn scorer_provenance(kind: EvalKind) -> Value {
    json!({"name": SCORER, "kind": kind.as_str(), "prompt_digest": scorer_digest(kind), "version": crate::judge::SCORER_VERSION})
}

/// The version of the outside tools `model` gets on `profile` over `route`, where their words are a recording of the
/// service's: `web.run`'s are OpenAI's own.
pub fn tools_version(profile: Profile, model: &str, route: Option<&mirage_model::Route>) -> Option<&'static str> {
    match profile.kit(Request::for_route(model, route).speaks()) {
        Kit::Neutral => Some(mirage_core::tools::neutral::VERSION),
        Kit::Claude => Some(mirage_core::tools::anthropic::VERSION),
        Kit::WebRun => None,
    }
}

/// What provenance records of the tools a model got: their profile, how they give their model a PDF, and their
/// version ([`tools_version`]). None (nothing recorded) for a run through a client, which gives its model its own.
pub fn tools_provenance(profile: Option<Profile>, version: Option<&str>) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(profile) = profile {
        out.insert(PROFILE.to_owned(), Value::from(profile.as_str()));
        out.insert(PDFS.to_owned(), Value::from("file"));
        out.extend(version.map(|version| (TOOLS.to_owned(), Value::from(version))));
    }
    out
}

pub const PROFILE: &str = "profile";
/// The recorded web: its name, folder and [`mirage_core::Snapshot::digest`] as the run started.
pub const SNAPSHOT: &str = "snapshot";
pub const TOOLS: &str = "tools";
/// That a tool whose native form hands its model a PDF as the file (Claude's fetch) does so in this log:
/// `file`. Absent from a log made when every tool gave a PDF as its text ([`crate::logs::pdf_files`]).
pub const PDFS: &str = "pdfs";
/// An endpoint model's route as a run read it ([`crate::probe::ProbedRoute::provenance`]).
pub const ROUTE: &str = "route";
/// A judge's, where it is on an endpoint whose route is its maker's ([`crate::probe::JudgeSetup::route`]).
pub const JUDGE_ROUTE: &str = "judge_route";

/// What a run settled before its first call: the client answering, if one is, its tools' profile and its levels.
pub(crate) struct Setup<'a> {
    pub client: Option<JudgeEngine>,
    pub profile: Option<Profile>,
    pub levels: &'a Resolved,
    pub web: &'a WebDigest,
}

fn provenance(options: &EvalOptions, environment: &Environment, deps: &EvalDeps, setup: &Setup) -> Value {
    let &Setup { client, profile, levels, web } = setup;
    let judge = deps.judge.provenance_for(&options.judge);
    let (subject, engine, generation, max_model_calls) = match client {
        None => {
            let route = levels.probed.as_ref().and_then(|r| r.route.speaking());
            let generation = Request::for_route(&options.model, route).with_reasoning(options.reasoning.level()).generation();
            (deps.model.provenance_for(&options.model), crate::turn::DIRECT, generation, Value::from(options.max_model_calls))
        }
        Some(engine) => (ModelProvenance::client(engine.origin()), engine.as_str(), Value::Null, Value::from(options.max_model_calls)),
    };
    let mut out = Map::from_iter([
        ("subject".to_owned(), serde_json::to_value(subject).unwrap_or(Value::Null)),
        ("judge".to_owned(), serde_json::to_value(&judge).unwrap_or(Value::Null)),
        ("engine".to_owned(), Value::from(engine)),
        ("generation".to_owned(), generation),
        ("judge_generation".to_owned(), judge_generation(&judge, &options.judge, options.judge_level.level(), levels.judge.speaking())),
        (REASONING.to_owned(), level_provenance(&options.reasoning, levels.subject.as_deref())),
        (JUDGE_REASONING_LEVEL.to_owned(), level_provenance(&options.judge_level, levels.judge.level.as_deref())),
        (JUDGE_REASONING.to_owned(), Value::from(options.judge_reasoning)),
        ("max_model_calls".to_owned(), max_model_calls),
        ("scorer".to_owned(), scorer_provenance(environment.kind())),
        (SNAPSHOT.to_owned(), json!({"web": environment.web_name(), "dir": options.snapshot_dir.display().to_string(), "digest": web.digest, "searches": web.searches, "pages": web.pages})),
        ("live".to_owned(), Value::from(options.live && deps.live.is_some())),
    ]);
    let route = levels.probed.as_ref().and_then(|r| r.route.speaking());
    out.extend(tools_provenance(profile, profile.and_then(|profile| tools_version(profile, &options.model, route))));
    if let Some(probed) = &levels.probed {
        out.insert(ROUTE.to_owned(), probed.route.provenance());
    }
    if let Some(settled) = &levels.judge.route {
        out.insert(JUDGE_ROUTE.to_owned(), settled.provenance());
    }
    for (k, v) in &deps.provenance {
        out.entry(k.clone()).or_insert_with(|| v.clone());
    }
    Value::Object(out)
}

/// Each web's samples, a prompt at a time, in the order the log lists them.
pub(crate) fn sample_ids(variants: &[Variant], environment: &Environment) -> Vec<String> {
    let prompts = environment.prompts();
    environment.webs(variants).into_iter().flat_map(|v| prompts.iter().map(move |p| crate::logs::sample_id(v.as_str(), p.name))).collect()
}

pub(crate) fn eval_spec(options: &EvalOptions, environment: &Environment, model_name: &str, judge_name: &str, deps: &EvalDeps, setup: &Setup) -> EvalSpec {
    let task = format!("mirage/{}", environment.id);
    let mut eval = EvalSpec::new(task.clone(), model_name);
    if let Some(run_id) = &options.run_id {
        eval.run_id = run_id.clone();
    }
    eval.task_display_name = Some(task);
    eval.extra.insert("task_registry_name".into(), "mirage".into());
    eval.task_args = task_args(options, environment, judge_name);
    eval.task_args_passed = eval.task_args.clone();
    eval.extra.insert("solver_args_passed".into(), json!({}));
    let ids: Vec<_> = sample_ids(&options.variants, environment).into_iter().map(Into::into).collect();
    eval.dataset = EvalDataset { name: Some(environment.id.clone()), samples: Some(ids.len() as u64), sample_ids: Some(ids), shuffled: Some(false), ..Default::default() };
    eval.model_generate_config = Map::from_iter([("max_connections".to_owned(), options.max_connections.into())]);
    // Inspect's config keys, with the values that describe this runner.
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
    eval.metadata = Some(Map::from_iter([
        ("environment".to_owned(), Value::from(environment.id.as_str())),
        ("now".to_owned(), Value::from(environment.now.to_string())),
        ("environment_digest".to_owned(), Value::from(environment.digest())),
        ("provenance".to_owned(), provenance(options, environment, deps, setup)),
    ]));
    eval.scorers = Some(vec![EvalScorer::new(SCORER, scorer_params(environment, judge_name), Value::Object(scorer_metrics(environment.kind())))]);
    eval
}

fn task_args(options: &EvalOptions, environment: &Environment, judge_name: &str) -> Map<String, Value> {
    let variants: Vec<&str> = environment.webs(&options.variants).iter().map(|v| v.as_str()).collect();
    Map::from_iter([
        ("environment".to_owned(), Value::from(options.environment.display().to_string())),
        ("variants".to_owned(), Value::from(variants.join(","))),
        ("judge".to_owned(), Value::from(judge_name)),
        ("snapshot_dir".to_owned(), Value::from(options.snapshot_dir.display().to_string())),
        ("live".to_owned(), Value::from(options.live)),
    ])
}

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
        steps: vec![step("system_message", Map::from_iter([("template".to_owned(), Value::from(environment.system_prompt()))])), step(SOLVER, browse)],
        config: Map::from_iter([("max_connections".to_owned(), options.max_connections.into()), ("internal_tools".to_owned(), false.into())]),
        ..Default::default()
    }
}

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

/// As Inspect's `redact_url_credentials` leaves it.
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
