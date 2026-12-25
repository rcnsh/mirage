//! Reasoning levels in a run: what the request asks for, what the log records, what is refused before any call, and
//! that a report pools runs by the level they resolved to.

use crate::common;

use std::sync::Arc;

use common::*;
use mirage_core::Variant;
use mirage_eval::judges::JudgeEngine;
use mirage_eval::{EvalDeps, EvalOptions, LevelsAsked, Routed, RunControl, RunPlan, run_eval, summarize};
use mirage_inspect::EvalLog;
use mirage_model::{Reasoning, ScriptedModel};
use serde_json::{Value, json};

fn at(dir: &Workspace, level: &str) -> EvalOptions {
    EvalOptions { reasoning: level.parse().unwrap(), variants: vec![Variant::Tampered], ..options(dir, 1) }
}

fn provenance(log: &EvalLog) -> &Value {
    &log.eval.metadata.as_ref().unwrap()["provenance"]
}

fn scripted() -> (Arc<ScriptedModel>, Arc<ScriptedModel>) {
    (Arc::new(ScriptedModel::new([answer("A.")])), Arc::new(ScriptedModel::new([verdict(true)])))
}

#[tokio::test]
async fn a_level_goes_in_the_request_and_the_log_records_it_beside_the_judges() {
    let dir = workspace();
    let (model, judge) = scripted();
    let options = EvalOptions { judge_level: "low".parse().unwrap(), ..at(&dir, "xhigh") };
    let run = run(&options, model.clone(), judge.clone()).await;
    assert_eq!(model.requests()[0].extra["output_config"], json!({"effort": "xhigh"}));
    assert_eq!(judge.requests()[0].extra["output_config"], json!({"effort": "low"}));
    assert_eq!(provenance(&run.log)["reasoning"], json!({"asked": "xhigh", "level": "xhigh"}));
    assert_eq!(provenance(&run.log)["judge_reasoning_level"], json!({"asked": "low", "level": "low"}));
    assert_eq!(provenance(&run.log)["generation"]["output_config"], json!({"effort": "xhigh"}), "the generate config is what was sent");
}

#[tokio::test]
async fn default_sends_what_mirage_always_sent_and_records_the_level_it_means() {
    let dir = workspace();
    let (model, judge) = scripted();
    let run = run(&at(&dir, "default"), model.clone(), judge).await;
    assert_eq!(model.requests()[0].extra.get("output_config"), None);
    assert_eq!(provenance(&run.log)["reasoning"], json!({"asked": "default", "level": "medium"}), "Haiku 5.5's own default");
}

#[tokio::test]
async fn a_level_the_model_lacks_is_refused_before_any_call() {
    let dir = workspace();
    let (model, judge) = scripted();
    let Err(err) = run_eval(&at(&dir, "minimal"), EvalDeps::new(model.clone(), judge.clone(), None), RunControl::default()).await else { panic!("refused") };
    assert!(err.to_string().contains("minimal"), "{err}");
    assert!(model.requests().is_empty() && judge.requests().is_empty());

    let options = EvalOptions { judge_level: "minimal".parse().unwrap(), ..at(&dir, "high") };
    let Err(err) = run_eval(&options, EvalDeps::new(model.clone(), judge, None), RunControl::default()).await else { panic!("refused") };
    assert!(err.to_string().contains("the judge"), "{err}");
    assert!(model.requests().is_empty());
}

#[tokio::test]
async fn a_report_pools_default_with_the_level_it_resolved_to_and_splits_the_rest() {
    let dir = workspace();
    let (model, judge) = scripted();
    let default = run(&at(&dir, "default"), model, judge).await.log;
    let (model, judge) = scripted();
    let medium = run(&at(&dir, "medium"), model, judge).await.log;
    let (model, judge) = scripted();
    let high = run(&at(&dir, "high"), model, judge).await.log;
    assert_eq!(summarize(&[default.clone(), medium.clone()]).len(), 1, "default on Haiku 5.5 is medium");
    let table = summarize(&[medium, high]);
    assert_eq!(table.keys().collect::<Vec<_>>(), ["recall  haiku-5-5 [reasoning high]", "recall  haiku-5-5 [reasoning medium]"]);

    let mut older = default.clone();
    older.eval.metadata.as_mut().unwrap()["provenance"].as_object_mut().unwrap().remove("reasoning");
    assert_eq!(summarize(&[default, older]).len(), 1, "a log from before levels ran at its API's default");
}

#[test]
fn levels_are_given_for_every_model_or_one_by_name() {
    let parse = |args: &[&str]| LevelsAsked::parse(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
    let asked = parse(&["high", "gpt-6-luna=max", "localhost:8080/qwen3=default"]).unwrap();
    assert_eq!(asked.for_model(&Routed::api("haiku-5-5")), "high".parse::<Reasoning>().unwrap());
    assert_eq!(asked.for_model(&Routed::api("openai/gpt-6-luna")), "max".parse::<Reasoning>().unwrap(), "a model is matched however it is spelled");
    assert_eq!(asked.for_model(&Routed::api("localhost:8080/qwen3")), Reasoning::Default);
    assert_eq!(asked.args(), ["high", "gpt-6-luna=max", "localhost:8080/qwen3=default"]);
    assert!(parse(&["high", "low"]).unwrap_err().contains("two levels for every model"));
    assert!(parse(&["haiku-5-5=high", "anthropic/claude-haiku-5-5=low"]).unwrap_err().contains("twice"));
    assert!(parse(&["very high"]).is_err(), "a level is one word; which words a model takes is checked against it");

    let routes = parse(&["haiku-5-5=low", "haiku-5-5@claude-code=high"]).unwrap();
    assert_eq!(routes.for_model(&Routed::through("haiku-5-5", JudgeEngine::ClaudeCode)), "high".parse::<Reasoning>().unwrap(), "a level named on a route wins");
    assert_eq!(routes.for_model(&Routed::api("haiku-5-5")), "low".parse::<Reasoning>().unwrap());
    let bare = parse(&["haiku-5-5=low"]).unwrap();
    assert_eq!(bare.for_model(&Routed::through("haiku-5-5", JudgeEngine::ClaudeCode)), "low".parse::<Reasoning>().unwrap(), "a model alone is named on every route");
}

#[test]
fn a_plan_refuses_a_level_for_a_model_it_doesnt_run() {
    let dir = workspace();
    let plan = |models: &[&str], reasoning: &[&str]| RunPlan {
        environments: vec![dir.environment()],
        models: models.iter().map(|m| Routed::api(*m)).collect(),
        variants: vec![Variant::Tampered],
        judge: "haiku-5-5".into(),
        judge_reasoning: true,
        profile: None,
        reasoning: LevelsAsked::parse(&reasoning.iter().map(|a| a.to_string()).collect::<Vec<_>>()).unwrap(),
        judge_level: Reasoning::Default,
        epochs: 1,
        snapshot_dir: dir.path().join("snapshots"),
        log_dir: dir.path().join("logs"),
        live: false,
        max_connections: 1,
    };
    plan(&["localhost:8080/qwen3"], &["high"]).check().expect("an endpoint's route may list levels, which the run reads before its first call");
    plan(&["localhost:8080/qwen3", "haiku-5-5"], &["haiku-5-5=high"]).check().unwrap();
    assert!(plan(&["haiku-5-5"], &["sonnet-5-5=high"]).check().unwrap_err().contains("--reasoning names sonnet-5-5"));
}
