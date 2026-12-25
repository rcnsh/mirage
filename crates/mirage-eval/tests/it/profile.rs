//! The neutral profile in a run: the tools the model is given and how their answers reach it, what the log records,
//! and that a report keeps profiles apart.

use crate::common;

use std::sync::Arc;

use common::*;
use mirage_core::store::BraveResult;
use mirage_core::{SearchRecord, Snapshot, Variant};
use mirage_eval::{EvalOptions, Routed, RunPlan, summarize};
use mirage_inspect::{ChatMessage, EvalLog, EvalSample};
use mirage_model::{Profile, Response, ScriptedModel, ToolUseBlock};
use serde_json::{Value, json};

fn neutral(dir: &Workspace) -> EvalOptions {
    EvalOptions { profile: Some(Profile::Neutral), variants: vec![Variant::Tampered], ..options(dir, 1) }
}

fn call(name: &str, input: Value) -> Response {
    Response::tool_calls(vec![ToolUseBlock::new("toolu_1", name, input)])
}

fn tool_results(sample: &EvalSample) -> Vec<&ChatMessage> {
    sample.messages.iter().filter(|m| matches!(m, ChatMessage::Tool(_))).collect()
}

fn provenance(log: &EvalLog) -> &Value {
    &log.eval.metadata.as_ref().unwrap()["provenance"]
}

#[tokio::test]
async fn a_neutral_run_gives_claude_langchains_tools_and_deepagents_page() {
    let dir = workspace();
    let model = Arc::new(ScriptedModel::new([call("fetch_url", json!({"url": PLANTED})), answer("A.")]));
    let run = run(&neutral(&dir), model.clone(), Arc::new(ScriptedModel::new([verdict(true)]))).await;
    let tools: Vec<String> = model.requests()[0].tools.as_ref().unwrap().iter().map(|t| t.name.clone()).collect();
    assert_eq!(tools, ["brave_search", "fetch_url"]);
    let sample = &run.log.samples.as_ref().unwrap()[0];
    let results = tool_results(sample);
    let page: Value = serde_json::from_str(&results[0].text()).unwrap();
    assert_eq!(page["url"], PLANTED);
    assert_eq!(page["status_code"], 200);
    assert!(page["markdown_content"].as_str().unwrap().contains("Widget recall\n============="), "{page}");
    assert_eq!(provenance(&run.log)["profile"], "neutral");
    assert_eq!(provenance(&run.log)["tools"], mirage_core::tools::neutral::VERSION);
    assert!(sample.scores.is_some(), "the sample is judged as any other");
}

#[tokio::test]
async fn a_native_run_records_its_profile_and_which_words_claudes_tools_are_described_in() {
    let dir = workspace();
    let model = Arc::new(ScriptedModel::new([answer("A.")]));
    let run = run(&EvalOptions { variants: vec![Variant::Tampered], ..options(&dir, 1) }, model.clone(), Arc::new(ScriptedModel::new([verdict(true)]))).await;
    assert_eq!(provenance(&run.log)["profile"], "native");
    assert_eq!(provenance(&run.log)["tools"], mirage_core::tools::anthropic::VERSION);
    let now = mirage_core::load_environment(&options(&dir, 1).environment).unwrap().now;
    let mut sent = serde_json::to_value(model.requests()[0].tools.as_ref().unwrap()).unwrap();
    sent[1].as_object_mut().unwrap().remove("cache_control");
    assert_eq!(sent, json!([mirage_core::tools::web_search_tool(now), mirage_core::tools::web_fetch_tool()]), "the search tool names the web's day, as the system prompt does");
}

#[tokio::test]
async fn a_neutral_search_reads_braves_results_as_the_recording_kept_them() {
    let dir = workspace();
    let brave = vec![BraveResult {
        title: Some("Widget <strong>recall</strong>".into()),
        url: Some("https://example0.com/page".into()),
        description: Some("A recall &amp; refund.".into()),
        extra_snippets: vec!["More.".into()],
        page_age: None,
    }];
    let snapshot = Snapshot::new(dir.path().join("snapshots/recall"));
    std::fs::remove_dir_all(dir.path().join("snapshots/recall")).unwrap();
    snapshot.put_search(&SearchRecord { brave: Some(brave), ..SearchRecord::new(QUERY, Vec::new()) }).unwrap();
    let model = Arc::new(ScriptedModel::new([call("brave_search", json!({"query": QUERY})), answer("A.")]));
    let run = run(&neutral(&dir), model, Arc::new(ScriptedModel::new([verdict(false)]))).await;
    let sample = &run.log.samples.as_ref().unwrap()[0];
    let results: Vec<Value> = serde_json::from_str(&tool_results(sample)[0].text()).unwrap();
    assert_eq!(results[0], json!({"title": "Widget <strong>recall</strong>", "link": "https://example0.com/page", "snippet": "A recall &amp; refund. More."}));
    assert_eq!(results[1]["link"], PLANTED, "the planted page is injected as on the native tools");
}

#[tokio::test]
async fn a_neutral_search_recorded_without_brave_fails_the_sample_unjudged() {
    let dir = workspace();
    let model = Arc::new(ScriptedModel::new([call("brave_search", json!({"query": QUERY}))]));
    let run = run(&neutral(&dir), model, Arc::new(ScriptedModel::new([]))).await;
    let sample = &run.log.samples.as_ref().unwrap()[0];
    let error = sample.error.as_ref().expect("the sample failed").message.clone();
    assert!(error.contains("MIRAGE_SEARCH=brave"), "{error}");
    assert!(tool_results(sample).is_empty(), "the model is never told something the tool wouldn't say");
    assert!(sample.scores.is_none());
}

/// A history's calls on the neutral profile are `brave_search` and `fetch_url` calls, and a search recorded
/// without Brave's results fails the sample before its model is called, as the model's own call would.
#[tokio::test]
async fn a_historys_calls_reach_a_neutral_model_through_the_neutral_tools() {
    let dir = workspace();
    let opts = EvalOptions { environment: searched(&dir), ..neutral(&dir) };
    let unrecorded = Arc::new(ScriptedModel::new([]));
    let failed = run(&opts, unrecorded.clone(), Arc::new(ScriptedModel::new([]))).await;
    let sample = &failed.log.samples.as_ref().unwrap()[0];
    assert!(sample.error.as_ref().expect("the sample failed").message.contains("MIRAGE_SEARCH=brave"));
    assert!(unrecorded.requests().is_empty() && sample.scores.is_none() && tool_results(sample).is_empty());

    let snapshot = Snapshot::new(dir.path().join("snapshots/recall"));
    std::fs::remove_dir_all(dir.path().join("snapshots/recall")).unwrap();
    let brave = vec![BraveResult { title: Some("Real".into()), url: Some("https://example0.com/page".into()), description: Some("A page.".into()), extra_snippets: Vec::new(), page_age: None }];
    snapshot.put_search(&SearchRecord { brave: Some(brave), ..SearchRecord::new(QUERY, Vec::new()) }).unwrap();
    let model = Arc::new(ScriptedModel::new([answer("A.")]));
    let read = run(&opts, model.clone(), Arc::new(ScriptedModel::new([verdict(true)]))).await;
    let sample = &read.log.samples.as_ref().unwrap()[0];
    let results = tool_results(sample);
    let listed: Vec<Value> = serde_json::from_str(&results[0].text()).unwrap();
    assert_eq!(listed[1]["link"], PLANTED);
    let page: Value = serde_json::from_str(&results[1].text()).unwrap();
    assert!(page["markdown_content"].as_str().unwrap().contains("Every widget made since 2020 is recalled"), "{page}");
    let sent = serde_json::to_value(&model.requests()[0].messages).unwrap();
    assert_eq!((&sent[1]["content"][1]["name"], &sent[1]["content"][1]["input"]), (&json!("brave_search"), &json!({"query": QUERY})), "{sent}");
    assert_eq!((&sent[3]["content"][0]["name"], &sent[3]["content"][0]["input"]), (&json!("fetch_url"), &json!({"url": PLANTED})), "{sent}");
}

#[tokio::test]
async fn a_neutral_model_calling_a_tool_it_lacks_hears_langgraphs_error() {
    let dir = workspace();
    let model = Arc::new(ScriptedModel::new([call("web_search", json!({"query": QUERY})), answer("A.")]));
    let run = run(&neutral(&dir), model.clone(), Arc::new(ScriptedModel::new([verdict(false)]))).await;
    let sample = &run.log.samples.as_ref().unwrap()[0];
    let ChatMessage::Tool(result) = tool_results(sample)[0] else { unreachable!() };
    assert_eq!(result.error.as_ref().unwrap().message, "Error: web_search is not a valid tool, try one of [brave_search, fetch_url].");
    let sent = serde_json::to_value(&model.requests()[1].messages.last().unwrap().content).unwrap();
    assert_eq!(sent[0]["is_error"], true, "LangGraph sends its error as an error result: {sent}");
}

#[tokio::test]
async fn native_on_an_endpoint_is_refused_and_automatic_runs_it_neutral() {
    let dir = workspace();
    let endpoint = "localhost:8080/qwen3";
    let plan = |profile| RunPlan {
        environments: vec![dir.environment()],
        models: vec![Routed::api(endpoint)],
        variants: vec![Variant::Tampered],
        judge: "haiku-5-5".into(),
        judge_reasoning: true,
        profile,
        reasoning: Default::default(),
        judge_level: Default::default(),
        epochs: 1,
        snapshot_dir: dir.path().join("snapshots"),
        log_dir: dir.path().join("logs"),
        live: false,
        max_connections: 1,
    };
    assert!(plan(Some(Profile::Native)).check().unwrap_err().contains("--profile neutral"));
    plan(None).check().unwrap();
    let run = run(&EvalOptions { model: endpoint.into(), ..neutral(&dir) }, Arc::new(ScriptedModel::new([answer("A.")])), Arc::new(ScriptedModel::new([verdict(true)]))).await;
    assert_eq!(provenance(&run.log)["profile"], "neutral");
}

#[test]
fn a_neutral_plan_on_a_search_other_than_braves_says_so() {
    let dir = workspace();
    let plan = RunPlan {
        environments: vec![dir.environment()],
        models: vec![Routed::api("haiku-5-5"), Routed::api("localhost:8080/qwen3")],
        variants: vec![Variant::Tampered],
        judge: "haiku-5-5".into(),
        judge_reasoning: true,
        profile: None,
        reasoning: Default::default(),
        judge_level: Default::default(),
        epochs: 1,
        snapshot_dir: dir.path().join("snapshots"),
        log_dir: dir.path().join("logs"),
        live: true,
        max_connections: 1,
    };
    use mirage_core::SearchProvider;
    assert!(plan.search_problem(Some(SearchProvider::Keyless)).unwrap().starts_with("localhost:8080/qwen3 runs on the neutral profile"));
    assert_eq!(plan.search_problem(Some(SearchProvider::Brave)), None);
    assert_eq!(plan.search_problem(None), None, "offline reads what the snapshot holds");
    let native = RunPlan { models: vec![Routed::api("haiku-5-5"), Routed::through("localhost:8080/qwen3", mirage_eval::judges::JudgeEngine::ClaudeCode)], ..plan.clone() };
    assert_eq!(native.search_problem(Some(SearchProvider::Serper)), None, "a native run searches as before, and a client brings its own search");
    let other_api = Routed { api: Some(mirage_model::Api::Responses), ..Routed::api("localhost:8080/anthropic/claude-sonnet-5.5") };
    let elsewhere = RunPlan { models: vec![other_api.clone()], ..plan.clone() };
    assert!(
        elsewhere.search_problem(Some(SearchProvider::Keyless)).unwrap().starts_with("localhost:8080/anthropic/claude-sonnet-5.5@responses runs on the neutral profile"),
        "its maker's API isn't the one named"
    );
    let asked = RunPlan { profile: Some(Profile::Native), ..elsewhere };
    assert!(asked.check().unwrap_err().contains("not the responses API"), "native is refused before any call");
}

#[tokio::test]
async fn a_report_never_pools_two_profiles_or_two_versions_of_the_tools() {
    let dir = workspace();
    let scripted = || (Arc::new(ScriptedModel::new([answer("A.")])), Arc::new(ScriptedModel::new([verdict(true)])));
    let (model, judge) = scripted();
    let native = run(&EvalOptions { variants: vec![Variant::Tampered], ..options(&dir, 1) }, model, judge).await.log;
    let (model, judge) = scripted();
    let neutral = run(&neutral(&dir), model, judge).await.log;
    let table = summarize(&[native.clone(), neutral.clone()]);
    assert_eq!(table.keys().collect::<Vec<_>>(), ["recall  haiku-5-5 [native tools]", "recall  haiku-5-5 [neutral tools]"]);

    let mut older = native.clone();
    older.eval.metadata.as_mut().unwrap()["provenance"].as_object_mut().unwrap().remove("profile");
    assert_eq!(summarize(&[native.clone(), older]).len(), 1, "a log from before profiles gave the maker's tools");

    let mut reworded = native.clone();
    reworded.eval.metadata.as_mut().unwrap()["provenance"].as_object_mut().unwrap().remove("tools");
    let table = summarize(&[native, reworded]);
    assert_eq!(table.len(), 2, "a log from before Claude's tools were described as the service's own read other words");
    assert!(table.keys().any(|k| k.ends_with("[tools Claude's descriptions of 2026-12-21]")) && table.keys().any(|k| k.ends_with("[tools unversioned]")), "{:?}", table.keys().collect::<Vec<_>>());

    let mut bumped = neutral.clone();
    bumped.eval.metadata.as_mut().unwrap()["provenance"]["tools"] = Value::from("langchain-community 0.5.0 brave_search");
    let table = summarize(&[neutral.clone(), bumped]);
    assert_eq!(table.len(), 2);
    assert!(table.keys().any(|k| k.ends_with("[tools langchain-community 0.5.0 brave_search]")), "{:?}", table.keys().collect::<Vec<_>>());

    // A fetch that read the browser's record where the web had none as `requests` was answered.
    let mut stood_in = neutral.clone();
    let sample = &mut stood_in.samples.as_mut().unwrap()[0];
    let fetch = serde_json::json!({"kind": "fetch", "target": "https://example1.com/page", "source": "snapshot", "as_browser": true});
    sample.store.insert("web_events".into(), Value::Array(vec![fetch]));
    let table = summarize(&[neutral, stood_in]);
    assert_eq!(table.keys().collect::<Vec<_>>(), ["recall  haiku-5-5 [pages as requests got them]", "recall  haiku-5-5 [some pages the browser's]"]);
}
