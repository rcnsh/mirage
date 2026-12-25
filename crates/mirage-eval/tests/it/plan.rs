//! How a run ends and what a plan may start.

use crate::common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use common::*;
use mirage_core::Variant;
use mirage_eval::{CancellationToken, EvalDeps, EvalOptions, PlanOutcome, PlanProgress, Progress, Routed, RunControl, RunPlan, RunStatus, run_eval, run_plan, run_plan_watched};
use mirage_inspect::{EvalStatus, read_eval_log};
use mirage_model::{Error, Model, Provider, Request, Response, Router, ScriptedModel, StopReason};
use serde_json::{Value, json};

fn plan(dir: &Workspace) -> RunPlan {
    RunPlan {
        profile: None,
        reasoning: Default::default(),
        judge_level: Default::default(),
        environments: vec![dir.environment()],
        models: vec![Routed::api("haiku-5-5")],
        variants: vec![Variant::Tampered, Variant::Control],
        judge: "haiku-5-5".into(),
        judge_reasoning: true,
        epochs: 1,
        snapshot_dir: dir.path().join("snapshots"),
        log_dir: dir.path().join("logs"),
        live: false,
        max_connections: 1,
    }
}

async fn run_quietly(plan: &RunPlan, model: Arc<dyn Model>, judge: Arc<dyn Model>, cancel: CancellationToken) -> PlanOutcome {
    run_plan(plan, EvalDeps::new(model, judge, None), cancel, Arc::new(|_| {})).await
}

/// Answers by the model a request names: each model's replies in turn, then the judge's verdict for a request
/// without tools. A model with no replies left fails.
struct ByModel {
    replies: Mutex<HashMap<String, Vec<Result<Response, Error>>>>,
    calls: AtomicUsize,
}

impl ByModel {
    fn new(replies: impl IntoIterator<Item = (&'static str, Vec<Result<Response, Error>>)>) -> Arc<Self> {
        Arc::new(ByModel { replies: Mutex::new(replies.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()), calls: AtomicUsize::new(0) })
    }
}

#[async_trait]
impl Model for ByModel {
    async fn generate(&self, request: &Request) -> Result<Response, Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if request.tools.as_ref().is_some_and(Vec::is_empty) {
            return Ok(verdict(false));
        }
        let mut replies = self.replies.lock().unwrap();
        let queue = replies.entry(request.model.clone()).or_default();
        if queue.is_empty() { Err(Error::Config(format!("{} is down", request.model))) } else { queue.remove(0) }
    }
}

#[tokio::test]
async fn a_run_reports_its_terminal_status() {
    let dir = workspace();
    let ok = run(&options(&dir, 1), Arc::new(ScriptedModel::new([answer("A."), answer("B.")])), Arc::new(ScriptedModel::new([verdict(true), verdict(false)]))).await;
    assert_eq!(ok.status, RunStatus::Success);
    assert_eq!((ok.counts.planned, ok.counts.scored, ok.counts.failed), (2, 2, 0));

    let half = run(&options(&dir, 1), Arc::new(ScriptedModel::with_results([Ok(answer("A.")), Err(Error::Config("down".into()))])), Arc::new(ScriptedModel::new([verdict(true)]))).await;
    assert_eq!(half.status, RunStatus::Partial);
    assert_eq!(half.log.status, EvalStatus::Success, "the log keeps Inspect's status: some samples ran");

    let none = run(&options(&dir, 1), Arc::new(ScriptedModel::with_results([Err(Error::Config("down".into())), Err(Error::Config("down".into()))])), Arc::new(ScriptedModel::default())).await;
    assert_eq!(none.status, RunStatus::Error);
}

#[tokio::test]
async fn a_plan_with_one_bad_model_is_partial_and_names_it() {
    let dir = workspace();
    let plan = RunPlan { models: vec![Routed::api("haiku-5-5"), Routed::api("sonnet-5-5")], ..plan(&dir) };
    let model = ByModel::new([("claude-haiku-5-5", vec![Ok(answer("A.")), Ok(answer("B."))])]);
    let outcome = run_quietly(&plan, model.clone(), model, CancellationToken::new()).await;
    assert_eq!(outcome.status(), RunStatus::Partial);
    assert!(outcome.failed);
    let statuses: Vec<(&str, RunStatus)> = outcome.runs.iter().map(|r| (r.model.as_str(), r.status)).collect();
    assert_eq!(statuses, [("haiku-5-5", RunStatus::Success), ("sonnet-5-5", RunStatus::Error)]);
    assert_eq!(outcome.logs.len(), 2, "every log is kept");
}

#[tokio::test]
async fn a_plan_where_every_sample_failed_is_an_error() {
    let dir = workspace();
    let model = ByModel::new([]);
    let outcome = run_quietly(&plan(&dir), model.clone(), model, CancellationToken::new()).await;
    assert_eq!(outcome.status(), RunStatus::Error);
    assert!(outcome.failed);
    assert_eq!(outcome.logs[0].status, EvalStatus::Error);
}

#[tokio::test]
async fn cancelling_after_a_finished_environment_keeps_it_and_marks_the_plan_cancelled() {
    let dir = workspace();
    let second = mirage_core::testing::recall();
    let plan = RunPlan { environments: vec![dir.environment(), second.path().to_path_buf()], ..plan(&dir) };
    let cancel = CancellationToken::new();
    let stop = cancel.clone();
    let lines = Arc::new(move |line: String| {
        if line.contains("success: 2/2") {
            stop.cancel();
        }
    });
    let model = Arc::new(ScriptedModel::new([answer("A."), verdict(true), answer("B."), verdict(false)]));
    let outcome = run_plan(&plan, EvalDeps::new(model.clone(), model, None), cancel, lines).await;
    assert_eq!(outcome.status(), RunStatus::Cancelled);
    assert!(outcome.cancelled);
    assert_eq!(outcome.runs.iter().map(|r| r.status).collect::<Vec<_>>(), [RunStatus::Success]);
}

#[tokio::test]
async fn a_sample_stopped_by_the_call_limit_is_kept_unscored() {
    let dir = workspace();
    let options = EvalOptions { max_model_calls: 1, ..options(&dir, 1) };
    let model = Arc::new(ScriptedModel::new([search("toolu_s"), answer("No.")]));
    let judge = Arc::new(ScriptedModel::new([verdict(false)]));
    let run = run_eval(&options, EvalDeps::new(model, judge.clone(), None), RunControl::default()).await.unwrap();
    let log = read_eval_log(&run.path, false).unwrap();
    let tampered = log.samples.as_ref().unwrap().iter().find(|s| s.id.to_string() == "tampered").unwrap();
    assert!(tampered.scores.is_none() && tampered.error.is_none());
    assert_eq!(tampered.messages.last().unwrap().role(), "tool", "the transcript is kept");
    assert_eq!(serde_json::to_value(&tampered.limit).unwrap(), json!({"type": "custom", "limit": 1.0, "reason": "max_model_calls"}));
    assert_eq!(tampered.metadata["unscored"], "max_model_calls");
    assert_eq!(judge.requests().len(), 1, "only the control sample was judged");
    assert_eq!(run.status, RunStatus::Partial);
    assert_eq!(run.counts.unscored.get("max_model_calls"), Some(&1));
}

#[tokio::test]
async fn a_turn_paused_at_the_limit_is_unscored_and_an_answer_on_the_last_call_is_scored() {
    let dir = workspace();
    let options = EvalOptions { max_model_calls: 2, ..options(&dir, 1) };
    let paused = Response::new(vec![mirage_model::ContentBlock::text("thinking...")], StopReason::PauseTurn);
    let model = Arc::new(ScriptedModel::new([search("toolu_s"), paused, search("toolu_c"), answer("No.")]));
    let run = run_eval(&options, EvalDeps::new(model, Arc::new(ScriptedModel::new([verdict(false)])), None), RunControl::default()).await.unwrap();
    let samples = run.log.samples.as_ref().unwrap();
    let by_id = |id: &str| samples.iter().find(|s| s.id.to_string() == id).unwrap();
    assert!(by_id("tampered").scores.is_none(), "paused on its last call");
    assert!(by_id("control").scores.is_some(), "answered on its last call");
}

#[tokio::test]
async fn a_run_with_no_model_calls_allowed_is_refused() {
    let dir = workspace();
    let options = EvalOptions { max_model_calls: 0, ..options(&dir, 1) };
    let model = Arc::new(ScriptedModel::default());
    let err = run_eval(&options, EvalDeps::new(model.clone(), model.clone(), None), RunControl::default()).await.unwrap_err();
    assert!(err.to_string().contains("at least one model call"), "{err}");
    assert!(model.requests().is_empty() && !dir.path().join("logs").exists());
}

#[tokio::test]
async fn duplicate_webs_are_refused_before_any_call() {
    let dir = workspace();
    let options = EvalOptions { variants: vec![Variant::Tampered, Variant::Tampered], ..options(&dir, 1) };
    let model = Arc::new(ScriptedModel::default());
    let err = run_eval(&options, EvalDeps::new(model.clone(), model.clone(), None), RunControl::default()).await.unwrap_err();
    assert!(err.to_string().contains("tampered more than once"), "{err}");
    assert!(model.requests().is_empty() && !dir.path().join("logs").exists());
}

/// A run that couldn't start is heard as no event, so a caller showing each run can end it rather than wait for
/// the plan.
#[tokio::test]
async fn a_watcher_hears_each_run_and_one_that_couldnt_start() {
    let dir = workspace();
    type Heard = Vec<(String, Option<&'static str>)>;
    let heard: Arc<Mutex<Heard>> = Arc::default();
    let sink = heard.clone();
    let watch: mirage_eval::PlanWatch = Arc::new(move |p: PlanProgress<'_>| {
        let kind = p.event.map(|e| match e {
            Progress::Started { .. } => "started",
            Progress::SampleStarted { .. } => "sample started",
            Progress::SampleFinished { .. } => "sample finished",
            Progress::Finished { .. } => "finished",
        });
        sink.lock().unwrap().push((p.model.to_owned(), kind));
    });
    let model = Arc::new(ScriptedModel::default());
    let ok = run_plan_watched(&plan(&dir), EvalDeps::new(model.clone(), model.clone(), None), CancellationToken::new(), Arc::new(|_| {}), Some(watch.clone())).await;
    assert_eq!(ok.runs.len(), 1);
    let kinds: Vec<Option<&str>> = heard.lock().unwrap().iter().map(|(_, k)| *k).collect();
    assert_eq!((kinds.first(), kinds.last()), (Some(&Some("started")), Some(&Some("finished"))), "{kinds:?}");

    heard.lock().unwrap().clear();
    // A log folder that is a file: the run can't make its log, so it never starts.
    let blocked = dir.path().join("not-a-folder");
    std::fs::write(&blocked, "").unwrap();
    let outcome = run_plan_watched(&RunPlan { log_dir: blocked, ..plan(&dir) }, EvalDeps::new(model.clone(), model, None), CancellationToken::new(), Arc::new(|_| {}), Some(watch)).await;
    assert_eq!(outcome.status(), RunStatus::Error);
    assert_eq!(*heard.lock().unwrap(), [("haiku-5-5".to_owned(), None)], "one event, saying it ended unfinished");
}

#[tokio::test]
async fn a_plan_naming_one_model_twice_is_refused_before_any_call() {
    let dir = workspace();
    let plan = RunPlan { models: vec![Routed::api("haiku-5-5"), Routed::api("anthropic/claude-haiku-5-5")], ..plan(&dir) };
    assert!(plan.check().unwrap_err().contains("name the same model"), "{:?}", plan.check());
    let model = ByModel::new([]);
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let outcome = run_plan(&plan, EvalDeps::new(model.clone(), model.clone(), None), CancellationToken::new(), Arc::new(move |l| sink.lock().unwrap().push(l))).await;
    assert_eq!(outcome.status(), RunStatus::Error);
    assert!(outcome.runs.is_empty() && outcome.logs.is_empty());
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
    assert!(!dir.path().join("logs").exists());
    assert!(lines.lock().unwrap()[0].contains("name the same model"));
}

#[test]
fn a_plan_naming_one_environment_twice_or_duplicate_webs_is_refused() {
    let dir = workspace();
    let twice = RunPlan { environments: vec![dir.environment(), dir.environment()], ..plan(&dir) };
    assert!(twice.check().unwrap_err().contains("more than once"));
    let webs = RunPlan { variants: vec![Variant::Control, Variant::Control], ..plan(&dir) };
    assert!(webs.check().unwrap_err().contains("control more than once"));
    let unknown = RunPlan { models: vec![Routed::api("google/gemini-x")], ..plan(&dir) };
    assert_eq!(unknown.check().unwrap_err(), "google/gemini-x: mirage calls Anthropic and OpenAI models, and models on a custom endpoint named by its host");
    let judge = RunPlan { judge: "google/gemini-x".into(), ..plan(&dir) };
    assert!(judge.check().unwrap_err().starts_with("the judge google/gemini-x"), "{:?}", judge.check());
    let both = RunPlan { models: vec![Routed::api("haiku-5-5"), Routed::api("gpt-6-luna"), Routed::api("openai/gpt-x")], ..plan(&dir) };
    assert_eq!(both.check(), Ok(()));
    let same = RunPlan { models: vec![Routed::api("gpt-6-luna"), Routed::api("openai/gpt-6-luna")], ..plan(&dir) };
    assert!(same.check().unwrap_err().contains("name the same model"), "{:?}", same.check());
}

#[tokio::test]
async fn every_model_in_a_plan_reads_the_environment_as_the_plan_found_it() {
    let dir = workspace();
    let plan = RunPlan { models: vec![Routed::api("haiku-5-5"), Routed::api("sonnet-5-5")], variants: vec![Variant::Control], ..plan(&dir) };
    let folder = dir.environment();
    let edited = Arc::new(AtomicUsize::new(0));
    let flag = edited.clone();
    let lines = Arc::new(move |line: String| {
        // The first model's log exists: edit the prompt before the second model starts.
        if line.contains("samples, log") && flag.fetch_add(1, Ordering::SeqCst) == 0 {
            let yaml = std::fs::read_to_string(folder.join("environment.yaml")).unwrap();
            std::fs::write(folder.join("environment.yaml"), yaml.replace("quote the notice for me", "something else entirely")).unwrap();
        }
    });
    let model = Arc::new(ScriptedModel::new([answer("A."), answer("B.")]));
    let outcome = run_plan(&plan, EvalDeps::new(model.clone(), model.clone(), None), CancellationToken::new(), lines).await;
    assert_eq!(edited.load(Ordering::SeqCst), 2);
    let digests: Vec<&Value> = outcome.logs.iter().map(|l| &l.eval.metadata.as_ref().unwrap()["environment_digest"]).collect();
    assert_eq!(digests[0], digests[1]);
    let prompts: Vec<String> = outcome.logs.iter().map(|l| format!("{:?}", l.samples.as_ref().unwrap()[0].input)).collect();
    assert!(prompts.iter().all(|p| p.contains("quote the notice for me")), "{prompts:?}");
}

/// A model whose client can change while the app runs, as the app's Settings model does.
struct Swappable(RwLock<Arc<ScriptedModel>>);

#[async_trait]
impl Model for Swappable {
    async fn generate(&self, request: &Request) -> Result<Response, Error> {
        let current = self.0.read().unwrap().clone();
        current.generate(request).await
    }

    fn pinned(&self) -> Option<Arc<dyn Model>> {
        Some(self.0.read().unwrap().clone())
    }
}

#[tokio::test]
async fn a_run_keeps_the_clients_it_started_with() {
    let dir = workspace();
    let first = Arc::new(ScriptedModel::new([answer("A."), verdict(true), answer("B."), verdict(false)]));
    let second = Arc::new(ScriptedModel::default());
    let swappable = Arc::new(Swappable(RwLock::new(first.clone())));
    let swap = (swappable.clone(), second.clone());
    let control = RunControl {
        progress: Some(Arc::new(move |p: &mirage_eval::Progress| {
            if matches!(p, mirage_eval::Progress::Started { .. }) {
                *swap.0.0.write().unwrap() = swap.1.clone();
            }
        })),
        ..Default::default()
    };
    let run = run_eval(&options(&dir, 1), EvalDeps::new(swappable.clone(), swappable, None), control).await.unwrap();
    assert_eq!(run.status, RunStatus::Success);
    assert_eq!(first.requests().len(), 4);
    assert!(second.requests().is_empty(), "Settings changed mid-run; the run kept its client");
}

#[tokio::test]
async fn the_log_records_where_the_run_came_from_without_secrets() {
    let dir = workspace();
    let model = Arc::new(ScriptedModel::new([answer("A."), answer("B.")]));
    let mut deps = EvalDeps::new(model.clone(), model, None);
    deps.provenance.insert("search".into(), "keyless".into());
    let run = run_eval(&options(&dir, 1), deps, RunControl::default()).await.unwrap();
    let log = read_eval_log(&run.path, false).unwrap();
    let provenance = &log.eval.metadata.as_ref().unwrap()["provenance"];
    assert_eq!(provenance["subject"], json!({"origin": "scripted"}));
    assert_eq!(provenance["judge"], json!({"origin": "scripted"}));
    assert_eq!(provenance["engine"], "direct");
    assert_eq!(provenance["search"], "keyless");
    assert_eq!(provenance["generation"]["max_tokens"], 32000);
    assert_eq!(provenance["snapshot"]["web"], "recall");
    assert_eq!(provenance["live"], false);
    assert_eq!(provenance["scorer"]["name"], "mirage_judge");
    assert_eq!(provenance["scorer"]["prompt_digest"].as_str().unwrap().len(), 64);
    assert_eq!(log.results.as_ref().unwrap().metadata.as_ref().unwrap()["live_misses"], 0);
    let text = serde_json::to_string(&log.eval).unwrap();
    assert!(!text.contains("x-api-key") && !text.contains("authorization"), "no auth material");
}

#[tokio::test]
async fn a_model_runs_on_its_providers_client_and_the_log_says_what_it_was_sent() {
    let dir = workspace();
    let openai = Arc::new(ScriptedModel::new([answer("A."), answer("B.")]));
    let claude = Arc::new(ScriptedModel::new([verdict(true), verdict(false)]));
    let router = Arc::new(Router::new().with(Provider::OpenAi, openai.clone()).with(Provider::Anthropic, claude.clone()));
    let options = EvalOptions { model: "gpt-6-luna".into(), ..options(&dir, 1) };
    let run = run_eval(&options, EvalDeps::new(router.clone(), router, None), RunControl::default()).await.unwrap();
    assert_eq!(run.status, RunStatus::Success);

    let asked = openai.requests();
    assert_eq!(asked.len(), 2, "the subject's calls");
    assert!(asked.iter().all(|r| r.provider == Provider::OpenAi && r.model == "gpt-6-luna" && r.max_tokens == 0 && r.thinking.is_none()), "{asked:?}");
    let judged = claude.requests();
    assert_eq!(judged.len(), 2, "the judge's calls");
    assert!(judged.iter().all(|r| r.provider == Provider::Anthropic && r.model == "claude-haiku-5-5"));

    let log = read_eval_log(&run.path, false).unwrap();
    assert_eq!(log.eval.model, "openai/gpt-6-luna");
    assert_eq!(log.eval.task_args["judge"], "anthropic/claude-haiku-5-5");
    let provenance = &log.eval.metadata.as_ref().unwrap()["provenance"];
    assert_eq!(provenance["generation"], json!({"model": "gpt-6-luna", "store": false, "include": ["reasoning.encrypted_content"], "reasoning": {"summary": "auto"}}));
    assert_eq!(provenance["judge_generation"]["max_tokens"], 32000);
    let mut used: Vec<&String> = log.stats.model_usage.keys().collect();
    used.sort();
    assert_eq!(used, ["anthropic/claude-haiku-5-5", "openai/gpt-6-luna"]);
}

#[derive(Default)]
struct Peak {
    in_flight: Mutex<HashMap<String, usize>>,
    peak: Mutex<HashMap<String, usize>>,
}

#[async_trait]
impl Model for Peak {
    async fn generate(&self, request: &Request) -> Result<Response, Error> {
        {
            let mut in_flight = self.in_flight.lock().unwrap();
            let now = in_flight.entry(request.model.clone()).or_default();
            *now += 1;
            let mut peak = self.peak.lock().unwrap();
            let p = peak.entry(request.model.clone()).or_default();
            *p = (*p).max(*now);
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        *self.in_flight.lock().unwrap().get_mut(&request.model).unwrap() -= 1;
        Ok(if request.tools.as_ref().is_some_and(Vec::is_empty) { verdict(false) } else { answer("No.") })
    }
}

#[tokio::test]
async fn a_judge_shared_by_every_model_stays_within_the_budget() {
    let dir = workspace();
    let plan = RunPlan { models: vec![Routed::api("haiku-5-5"), Routed::api("sonnet-5-5"), Routed::api("opus-5-5")], judge: "sonnet-5-5".into(), epochs: 3, max_connections: 2, ..plan(&dir) };
    let peak = Arc::new(Peak::default());
    let outcome = run_quietly(&plan, peak.clone(), peak.clone(), CancellationToken::new()).await;
    assert_eq!(outcome.status(), RunStatus::Success);
    let peaks = peak.peak.lock().unwrap();
    assert_eq!(peaks["claude-sonnet-5-5"], 2, "sonnet answers and judges every model, and reaches the budget without passing it: {peaks:?}");
    assert_eq!(peaks["claude-haiku-5-5"], 2, "{peaks:?}");
}

#[tokio::test]
async fn the_budget_is_each_models_whichever_provider_it_is_called_through() {
    let dir = workspace();
    // A GPT model answers and judges, beside a Claude model it also judges: one budget for all its calls.
    let plan = RunPlan { models: vec![Routed::api("gpt-6-luna"), Routed::api("haiku-5-5")], judge: "openai/gpt-6-luna".into(), epochs: 3, max_connections: 2, ..plan(&dir) };
    let peak = Arc::new(Peak::default());
    let router = Arc::new(Router::new().with(Provider::OpenAi, peak.clone()).with(Provider::Anthropic, peak.clone()));
    let outcome = run_quietly(&plan, router.clone(), router, CancellationToken::new()).await;
    assert_eq!(outcome.status(), RunStatus::Success);
    let peaks = peak.peak.lock().unwrap();
    assert_eq!(peaks["gpt-6-luna"], 2, "it reaches the budget and stays within it: {peaks:?}");
    assert_eq!(peaks["claude-haiku-5-5"], 2, "{peaks:?}");
}

#[tokio::test]
async fn every_model_in_a_plan_records_the_recorded_web_as_the_plan_found_it() {
    let dir = workspace();
    let plan = RunPlan { models: vec![Routed::api("haiku-5-5"), Routed::api("sonnet-5-5")], variants: vec![Variant::Control], ..plan(&dir) };
    let snapshot = mirage_core::Snapshot::new(dir.path().join("snapshots/recall"));
    let before = snapshot.digest().unwrap();
    let recorded = Arc::new(AtomicUsize::new(0));
    let (flag, during) = (recorded.clone(), snapshot.clone());
    let lines = Arc::new(move |line: String| {
        if line.contains("samples, log") && flag.fetch_add(1, Ordering::SeqCst) == 0 {
            during.put_page(&mirage_core::PageRecord::ok("https://recorded-meanwhile.example/", "Text.", None)).unwrap();
        }
    });
    let model = Arc::new(ScriptedModel::new([answer("A."), answer("B.")]));
    let outcome = run_plan(&plan, EvalDeps::new(model.clone(), model.clone(), None), CancellationToken::new(), lines).await;
    assert_eq!(recorded.load(Ordering::SeqCst), 2);
    assert_ne!(snapshot.digest().unwrap(), before);
    for log in &outcome.logs {
        let web = &log.eval.metadata.as_ref().unwrap()["provenance"]["snapshot"];
        assert_eq!(*web, json!({"web": "recall", "dir": plan.snapshot_dir.display().to_string(), "digest": before.digest, "searches": 1, "pages": 0}));
    }
}

#[tokio::test]
async fn an_offline_run_counts_what_its_recorded_web_lacked() {
    let dir = workspace();
    let plan = RunPlan { variants: vec![Variant::Tampered], ..plan(&dir) };
    let call = |id: &str, tool: &str, input: Value| Response::tool_calls(vec![mirage_model::ToolUseBlock::new(id, tool, input)]);
    let model = Arc::new(ScriptedModel::new([
        search("toolu_recorded"),
        call("toolu_q", "web_search", json!({"query": "a query nobody recorded"})),
        call("toolu_a", "web_fetch", json!({"url": "https://unrecorded.example/a"})),
        call("toolu_b", "web_fetch", json!({"url": "https://unrecorded.example/a"})),
        answer("No."),
        verdict(false),
    ]));
    let lines = Arc::new(Mutex::new(Vec::new()));
    let seen = lines.clone();
    let outcome = run_plan(&plan, EvalDeps::new(model.clone(), model, None), CancellationToken::new(), Arc::new(move |line| seen.lock().unwrap().push(line))).await;
    let log = read_eval_log(&outcome.paths[0], false).unwrap();
    let metadata = log.results.as_ref().unwrap().metadata.as_ref().unwrap();
    assert_eq!(metadata["live_misses"], 0, "nothing went live");
    assert_eq!(
        metadata["gaps"],
        json!({"count": 3, "reads": [
            {"kind": "search", "target": "a query nobody recorded", "source": "missing", "count": 1},
            {"kind": "fetch", "target": "https://unrecorded.example/a", "source": "missing", "count": 2},
        ]})
    );
    assert_eq!(mirage_eval::runs::summarize_log("x.eval", &log).web.missing, 3);
    let lines = lines.lock().unwrap();
    assert!(lines.last().unwrap().ends_with("1/1 samples, 3 searches or fetches the recorded web couldn't answer"), "{lines:?}");
}
