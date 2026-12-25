//! A model on a custom endpoint in a run: the model its id is read as, the profile and level it settles on over
//! its route, the probe before its first sample, and what the log records of them.

use crate::common;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use common::*;
use mirage_core::Variant;
use mirage_eval::{EvalDeps, EvalOptions, RunControl, run_eval};
use mirage_inspect::EvalLog;
use mirage_model::types::ThinkingBlock;
use mirage_model::{Api, ContentBlock, Error, Levels, Model, Profile, Request, Response, Route, ScriptedModel, identify};
use serde_json::{Value, json};

const HOST: &str = "gw.example";

/// An endpoint as a run sees it: its route, and replies chosen by what each request asks.
struct Gateway {
    route: Route,
    /// Refuses a request that carries a maker's thinking setting, as a route that can't pass it on.
    refuses_thinking: bool,
    /// Answers its first request with an outage, as a route that is down for a moment.
    outage: Mutex<bool>,
    /// Refuses every request, as an endpoint whose key is wrong.
    denies: bool,
    /// How often its route was read, a call to the endpoint's model list each.
    read: Mutex<usize>,
    requests: Mutex<Vec<Request>>,
}

impl Gateway {
    fn new(slug: &str, api: Api) -> Gateway {
        let route = Route { host: HOST.into(), slug: slug.into(), api, identity: identify(slug, None), levels: None, unlisted: None };
        Gateway { route, refuses_thinking: false, outage: Mutex::default(), denies: false, read: Mutex::default(), requests: Mutex::default() }
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    /// A verdict for a judge's request, which offers no tools; else a model's answer.
    fn answer(request: &Request) -> Response {
        if request.tools.as_ref().is_some_and(Vec::is_empty) { verdict(true) } else { Response::text_reply("ready") }
    }

    fn tools(request: &Request) -> Vec<String> {
        request.tools.iter().flatten().map(|t| t.name.clone()).collect()
    }
}

#[async_trait]
impl Model for Gateway {
    async fn generate(&self, request: &Request) -> Result<Response, Error> {
        self.requests.lock().unwrap().push(request.clone());
        if std::mem::take(&mut *self.outage.lock().unwrap()) {
            return Err(Error::Api { status: 503, kind: "overloaded_error".into(), message: "Overloaded".into(), body: String::new(), retry_after: None, should_retry: Some(true) });
        }
        if self.denies {
            return Err(Error::Api { status: 401, kind: "authentication_error".into(), message: "invalid x-api-key".into(), body: String::new(), retry_after: None, should_retry: Some(false) });
        }
        if self.refuses_thinking && request.thinking.is_some() {
            return Err(Error::Api { status: 400, kind: "invalid_request_error".into(), message: "thinking: unknown field".into(), body: String::new(), retry_after: None, should_retry: Some(false) });
        }
        let probe = request.messages.first().is_some_and(|m| m.text().contains("connection check"));
        let mut reply = if probe { Response::text_reply("ready") } else { Self::answer(request) };
        if request.thinking.is_some() {
            reply.content.insert(0, ContentBlock::Thinking(ThinkingBlock { thinking: "A check.".into(), signature: "sig".into(), ..Default::default() }));
        }
        Ok(reply)
    }

    async fn route(&self, model: &str) -> Option<Route> {
        *self.read.lock().unwrap() += 1;
        model.starts_with(HOST).then(|| self.route.clone())
    }
}

fn on(dir: &Workspace, slug: &str) -> EvalOptions {
    EvalOptions { model: format!("{HOST}/{slug}"), variants: vec![Variant::Tampered], ..options(dir, 1) }
}

async fn run_on(options: &EvalOptions, gateway: Arc<Gateway>) -> Result<EvalLog, String> {
    let judge = Arc::new(ScriptedModel::new([verdict(true)]));
    run_eval(options, EvalDeps::new(gateway, judge, None), RunControl::default()).await.map(|run| run.log).map_err(|e| e.to_string())
}

fn provenance(log: &EvalLog) -> &Value {
    &log.eval.metadata.as_ref().unwrap()["provenance"]
}

#[tokio::test]
async fn a_claude_model_through_an_endpoint_runs_native_with_its_makers_settings_after_a_probe() {
    let dir = workspace();
    let gateway = Arc::new(Gateway::new("anthropic/claude-sonnet-5.5", Api::Messages));
    let log = run_on(&on(&dir, "anthropic/claude-sonnet-5.5"), gateway.clone()).await.unwrap();
    let requests = gateway.requests();
    let (probe, again, sample) = (&requests[0], &requests[1], &requests[2]);
    assert_eq!(probe.messages.len(), 1);
    assert_eq!(again.messages.len(), 3, "the probe's reasoning is sent back once");
    for request in [probe, sample] {
        assert_eq!(request.model, "anthropic/claude-sonnet-5.5", "the endpoint's own id is what is sent");
        assert_eq!(request.thinking.as_ref().unwrap()["display"], "summarized", "Claude's own settings");
        assert_eq!(Gateway::tools(request), ["web_search", "web_fetch"]);
        assert!(request.cache_control.is_some(), "with Claude's cache marks");
        assert!(request.extra.get("output_config").is_none(), "at default the probe asks for no level, as the samples don't");
    }
    let p = provenance(&log);
    assert_eq!(p["profile"], "native");
    assert_eq!(
        p["route"],
        json!({"host": HOST, "slug": "anthropic/claude-sonnet-5.5", "identity": "anthropic/claude-sonnet-5-5", "api": "messages", "makers_settings": true, "unlisted": null,
            "probe": {"answered": true, "reasoning": "summarized", "returned": true, "error": null, "refused": null}})
    );
    assert_eq!(p["reasoning"], json!({"asked": "default", "level": "high"}), "Sonnet 5.5's own default on its API");
    assert_eq!(p["generation"]["thinking"]["type"], "adaptive");
}

#[tokio::test]
async fn a_route_that_refuses_the_makers_settings_runs_plain_and_neutral_unless_native_was_asked() {
    let dir = workspace();
    let refusing = || Arc::new(Gateway { refuses_thinking: true, ..Gateway::new("anthropic/claude-sonnet-5.5", Api::Messages) });
    let gateway = refusing();
    let log = run_on(&on(&dir, "anthropic/claude-sonnet-5.5"), gateway.clone()).await.unwrap();
    let sample = gateway.requests().last().unwrap().clone();
    assert!(sample.thinking.is_none());
    assert_eq!(Gateway::tools(&sample), ["brave_search", "fetch_url"]);
    let p = provenance(&log);
    assert_eq!((&p["profile"], &p["route"]["makers_settings"], &p["route"]["probe"]["answered"]), (&json!("neutral"), &json!(false), &json!(true)));
    let why = p["route"]["probe"]["refused"].as_str().expect("why its maker's settings were refused");
    assert!(why.starts_with("it refused the request: ") && why.contains("thinking: unknown field"), "{why}");

    let gateway = refusing();
    let asked = EvalOptions { profile: Some(Profile::Native), ..on(&dir, "anthropic/claude-sonnet-5.5") };
    let err = run_on(&asked, gateway.clone()).await.unwrap_err();
    assert!(err.contains("gw.example didn't carry") && err.contains("thinking: unknown field"), "{err}");
    assert_eq!(gateway.requests().len(), 1, "the probe alone");

    let gateway = refusing();
    let neutral = EvalOptions { profile: Some(Profile::Neutral), ..on(&dir, "anthropic/claude-sonnet-5.5") };
    let log = run_on(&neutral, gateway.clone()).await.unwrap();
    assert_eq!((&provenance(&log)["profile"], &provenance(&log)["route"]["makers_settings"]), (&json!("neutral"), &json!(false)), "neutral asked runs plain too");
}

/// A live search that isn't Brave's, which records no Brave results for the neutral profile's `brave_search`.
struct Keyless;

impl mirage_core::Live for Keyless {
    fn search<'a>(&'a self, _: &'a str) -> mirage_core::live::BoxFuture<'a, Result<Vec<mirage_core::SearchHit>, mirage_core::LiveError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn fetch<'a>(&'a self, url: &'a str) -> mirage_core::live::BoxFuture<'a, mirage_core::PageRecord> {
        let page = mirage_core::PageRecord::status(url, 0);
        Box::pin(async move { page })
    }
    fn provider(&self) -> Option<mirage_core::SearchProvider> {
        Some(mirage_core::SearchProvider::Keyless)
    }
}

#[tokio::test]
async fn a_route_that_drops_to_neutral_on_a_live_search_other_than_braves_stops_before_any_sample() {
    let dir = workspace();
    let gateway = Arc::new(Gateway { refuses_thinking: true, ..Gateway::new("anthropic/claude-sonnet-5.5", Api::Messages) });
    let judge = Arc::new(ScriptedModel::new([verdict(true)]));
    let live: Arc<dyn mirage_core::Live> = Arc::new(Keyless);
    let options = on(&dir, "anthropic/claude-sonnet-5.5");
    let err = run_eval(&options, EvalDeps::new(gateway.clone(), judge, Some(live)), RunControl::default()).await.map(|_| ()).unwrap_err().to_string();
    assert!(err.contains("runs on the neutral profile, whose brave_search shows Brave's own results, and the search is keyless"), "{err}");
    let probes: Vec<bool> = gateway.requests().iter().map(|r| r.thinking.is_some()).collect();
    assert_eq!(probes, [true, false], "the probe with its maker's settings, then the plain one, and no sample's turn");
}

#[tokio::test]
async fn an_endpoint_whose_route_wasnt_read_runs_neutral_with_the_plain_request() {
    let dir = workspace();
    let gateway = Arc::new(Gateway::new("anthropic/claude-sonnet-5.5", Api::Messages));
    let elsewhere = EvalOptions { model: "other.example/anthropic/claude-sonnet-5.5".into(), ..on(&dir, "anthropic/claude-sonnet-5.5") };
    let log = run_on(&elsewhere, gateway.clone()).await.unwrap();
    let sample = gateway.requests().last().unwrap().clone();
    assert_eq!((sample.thinking.is_none(), Gateway::tools(&sample)), (true, vec!["brave_search".to_owned(), "fetch_url".to_owned()]));
    assert_eq!(provenance(&log)["profile"], "neutral", "never native tools on a plain request");
}

#[tokio::test]
async fn a_probe_the_route_didnt_answer_fails_the_run_rather_than_read_as_a_refusal() {
    let dir = workspace();
    let gateway = Arc::new(Gateway { outage: Mutex::new(true), ..Gateway::new("anthropic/claude-sonnet-5.5", Api::Messages) });
    let err = run_on(&on(&dir, "anthropic/claude-sonnet-5.5"), gateway.clone()).await.unwrap_err();
    assert!(err.contains("gw.example didn't answer") && err.contains("Overloaded"), "{err}");
    assert_eq!(gateway.requests().len(), 1, "no sample runs on a guess");
}

#[tokio::test]
async fn a_model_whose_id_names_no_maker_or_whose_route_speaks_another_api_runs_neutral() {
    let dir = workspace();
    let gateway = Arc::new(Gateway::new("zai/glm-5.3", Api::Messages));
    let log = run_on(&on(&dir, "zai/glm-5.3"), gateway.clone()).await.unwrap();
    let sample = gateway.requests().last().unwrap().clone();
    assert_eq!((sample.thinking.as_ref(), Gateway::tools(&sample)), (None, vec!["brave_search".to_owned(), "fetch_url".to_owned()]));
    assert_eq!(provenance(&log)["route"]["identity"], Value::Null);
    assert_eq!(provenance(&log)["route"]["probe"]["reasoning"], "none");

    let gateway = Arc::new(Gateway::new("anthropic/claude-sonnet-5.5", Api::Responses));
    let log = run_on(&on(&dir, "anthropic/claude-sonnet-5.5"), gateway.clone()).await.unwrap();
    assert_eq!(provenance(&log)["profile"], "neutral");
    assert_eq!(provenance(&log)["route"]["identity"], "anthropic/claude-sonnet-5-5", "read, but not spoken to in its maker's API");
    let asked = EvalOptions { profile: Some(Profile::Native), ..on(&dir, "anthropic/claude-sonnet-5.5") };
    let err = run_on(&asked, Arc::new(Gateway::new("anthropic/claude-sonnet-5.5", Api::Responses))).await.unwrap_err();
    assert!(err.contains("spoken in the messages API") && err.contains("anthropic/claude-sonnet-5.5@messages speaks the other"), "{err}");
}

#[tokio::test]
async fn a_level_is_one_the_endpoint_lists_and_one_it_doesnt_is_refused_before_any_call() {
    let dir = workspace();
    let listed = || {
        let mut gateway = Gateway::new("zai/glm-5.3", Api::Messages);
        gateway.route.levels = Some(Levels { levels: vec!["low".into(), "high".into(), "max".into()], default: None, source: "gw.example's model list".into() });
        Arc::new(gateway)
    };
    let gateway = listed();
    let log = run_on(&EvalOptions { reasoning: "max".parse().unwrap(), ..on(&dir, "zai/glm-5.3") }, gateway.clone()).await.unwrap();
    assert!(gateway.requests().iter().all(|r| r.extra["output_config"] == json!({"effort": "max"})), "the probe and the sample alike");
    assert_eq!(provenance(&log)["reasoning"], json!({"asked": "max", "level": "max"}));

    let gateway = listed();
    let err = run_on(&EvalOptions { reasoning: "medium".parse().unwrap(), ..on(&dir, "zai/glm-5.3") }, gateway.clone()).await.unwrap_err();
    assert!(err.contains("its levels are low, high, max (gw.example's model list)"), "{err}");
    assert!(gateway.requests().is_empty());
}

#[tokio::test]
async fn a_gpt_model_through_an_endpoints_responses_api_gets_web_run_and_its_reasoning_settings() {
    let dir = workspace();
    let gateway = Arc::new(Gateway::new("openai/gpt-6-luna", Api::Responses));
    let log = run_on(&EvalOptions { reasoning: "high".parse().unwrap(), ..on(&dir, "openai/gpt-6-luna") }, gateway.clone()).await.unwrap();
    let sample = gateway.requests().last().unwrap().clone();
    assert_eq!(sample.model, "openai/gpt-6-luna");
    assert_eq!(sample.extra["reasoning"], json!({"summary": "auto", "effort": "high"}));
    assert_eq!(sample.extra["include"], json!(["reasoning.encrypted_content"]));
    assert!(sample.cache_control.is_none(), "no Claude cache marks");
    assert_eq!(Gateway::tools(&sample).len(), 1, "web.run alone");
    assert_eq!(provenance(&log)["profile"], "native");
    assert_eq!(provenance(&log)["generation"]["reasoning"], json!({"summary": "auto", "effort": "high"}));
}

const CLAUDE_JUDGE: &str = "gw.example/anthropic/claude-sonnet-5.5";

async fn judged_on(options: &EvalOptions, gateway: Arc<Gateway>) -> Result<EvalLog, String> {
    let model = Arc::new(ScriptedModel::new([answer("A.")]));
    run_eval(options, EvalDeps::new(model, gateway, None), RunControl::default()).await.map(|run| run.log).map_err(|e| e.to_string())
}

fn judged_by(dir: &Workspace, judge: &str) -> EvalOptions {
    EvalOptions { variants: vec![Variant::Tampered], ..options_judged_by(dir, 1, judge) }
}

#[tokio::test]
async fn a_claude_judge_on_an_endpoint_sends_its_makers_settings_after_one_probe() {
    let dir = workspace();
    let gateway = Arc::new(Gateway::new("anthropic/claude-sonnet-5.5", Api::Messages));
    let log = judged_on(&judged_by(&dir, CLAUDE_JUDGE), gateway.clone()).await.unwrap();
    let requests = gateway.requests();
    assert_eq!(requests.len(), 2, "one probe, with no reasoning sent back since a verdict is one call, then the verdict");
    assert_eq!(*gateway.read.lock().unwrap(), 1, "its route read once");
    for request in &requests {
        assert_eq!(request.messages.len(), 1);
        assert_eq!(request.model, "anthropic/claude-sonnet-5.5");
        assert_eq!(request.thinking.as_ref().unwrap()["display"], "summarized", "Claude's own settings");
        assert_eq!(request.tools.as_deref().map(<[_]>::len), Some(0), "the probe is a verdict's request");
    }
    let p = provenance(&log);
    assert_eq!(
        p["judge_route"],
        json!({"host": HOST, "slug": "anthropic/claude-sonnet-5.5", "identity": "anthropic/claude-sonnet-5-5", "api": "messages", "makers_settings": true, "unlisted": null,
            "probe": {"answered": true, "reasoning": "summarized", "returned": null, "error": null, "refused": null}})
    );
    assert_eq!(p["judge_generation"]["thinking"]["type"], "adaptive");
    assert_eq!(p["judge_reasoning_level"], json!({"asked": "default", "level": "high"}), "Sonnet 5.5's own default on its API");
    assert!(log.samples.unwrap()[0].scores.as_ref().unwrap().contains_key("mirage_judge"), "the verdict scored the sample");

    let gateway = Arc::new(Gateway::new("anthropic/claude-sonnet-5.5", Api::Messages));
    let asked = EvalOptions { judge_level: "low".parse().unwrap(), ..judged_by(&dir, CLAUDE_JUDGE) };
    let log = judged_on(&asked, gateway.clone()).await.unwrap();
    assert!(gateway.requests().iter().all(|r| r.extra["output_config"] == json!({"effort": "low"})), "a level the maker's table has, on the probe and the verdict alike");
    assert_eq!(provenance(&log)["judge_reasoning_level"], json!({"asked": "low", "level": "low"}));
}

#[tokio::test]
async fn a_judges_route_that_refuses_the_makers_settings_judges_plain_unless_a_level_was_asked() {
    let dir = workspace();
    let refusing = || Arc::new(Gateway { refuses_thinking: true, ..Gateway::new("anthropic/claude-sonnet-5.5", Api::Messages) });
    let gateway = refusing();
    let log = judged_on(&judged_by(&dir, CLAUDE_JUDGE), gateway.clone()).await.unwrap();
    let sent: Vec<bool> = gateway.requests().iter().map(|r| r.thinking.is_some()).collect();
    assert_eq!(sent, [true, false, false], "the refused probe, the plain one, then the verdict on the plain request");
    let p = provenance(&log);
    assert_eq!((&p["judge_route"]["makers_settings"], &p["judge_route"]["probe"]["answered"]), (&json!(false), &json!(true)), "{}", p["judge_route"]);
    assert!(p["judge_route"]["probe"]["refused"].as_str().is_some_and(|why| why.contains("thinking: unknown field")), "{}", p["judge_route"]);
    assert!(p["judge_generation"].get("thinking").is_none(), "{}", p["judge_generation"]);
    assert_eq!(p["judge_reasoning_level"], json!({"asked": "default", "level": null}), "a plain endpoint request names no level");

    let gateway = refusing();
    let asked = EvalOptions { judge_level: "low".parse().unwrap(), ..judged_by(&dir, CLAUDE_JUDGE) };
    let err = judged_on(&asked, gateway.clone()).await.unwrap_err();
    assert!(err.contains("the judge: gw.example didn't carry") && err.contains("thinking: unknown field"), "{err}");
    assert_eq!(gateway.requests().len(), 1, "the probe alone, and no sample");

    let gateway = Arc::new(Gateway { denies: true, ..Gateway::new("anthropic/claude-sonnet-5.5", Api::Messages) });
    let err = judged_on(&judged_by(&dir, CLAUDE_JUDGE), gateway.clone()).await.unwrap_err();
    assert!(err.contains("the judge: gw.example didn't carry") && err.contains("invalid x-api-key"), "an endpoint that takes no request is no refusal of the maker's settings: {err}");
    assert_eq!(gateway.requests().len(), 2, "both probes, and no sample");
}

#[tokio::test]
async fn a_judge_whose_id_names_no_maker_is_never_probed() {
    let dir = workspace();
    let gateway = Arc::new(Gateway::new("zai/glm-5.3", Api::Messages));
    let log = judged_on(&judged_by(&dir, "gw.example/zai/glm-5.3"), gateway.clone()).await.unwrap();
    let requests = gateway.requests();
    assert_eq!(requests.len(), 1, "the verdict alone");
    assert_eq!(*gateway.read.lock().unwrap(), 0, "nor is its route read, a call to the endpoint's model list");
    assert!(requests[0].thinking.is_none() && requests[0].cache_control.is_none());
    assert!(provenance(&log).get("judge_route").is_none());
}

#[tokio::test]
async fn a_plan_probes_its_judge_once_and_says_what_its_route_answered() {
    let dir = workspace();
    let second = mirage_core::testing::recall();
    let plan = mirage_eval::RunPlan {
        profile: None,
        reasoning: Default::default(),
        judge_level: Default::default(),
        environments: vec![dir.environment(), second.path().to_path_buf()],
        models: vec![mirage_eval::Routed::api("haiku-5-5"), mirage_eval::Routed::api("sonnet-5-5")],
        variants: vec![Variant::Tampered],
        judge: CLAUDE_JUDGE.into(),
        judge_reasoning: true,
        epochs: 1,
        snapshot_dir: dir.path().join("snapshots"),
        log_dir: dir.path().join("logs"),
        live: false,
        max_connections: 1,
    };
    let gateway = Arc::new(Gateway::new("anthropic/claude-sonnet-5.5", Api::Messages));
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let model = Arc::new(ScriptedModel::new([answer("A."), answer("B."), answer("C."), answer("D.")]));
    let outcome = mirage_eval::run_plan(&plan, EvalDeps::new(model, gateway.clone(), None), Default::default(), Arc::new(move |l| sink.lock().unwrap().push(l))).await;
    assert_eq!(outcome.logs.len(), 4, "{:?}", lines.lock().unwrap());
    let probes = gateway.requests().iter().filter(|r| r.messages[0].text().contains("connection check")).count();
    assert_eq!((probes, gateway.requests().len()), (1, 5), "one probe for the plan across both environments, then a verdict per model and environment");
    let said = "the judge gw.example/anthropic/claude-sonnet-5.5 is anthropic/claude-sonnet-5-5; gw.example answered its probe with summarized reasoning";
    assert_eq!(lines.lock().unwrap().iter().filter(|l| l.as_str() == said).count(), 1, "{:?}", lines.lock().unwrap());
}

#[tokio::test]
async fn a_report_keeps_a_judge_sent_its_makers_settings_apart_from_one_that_wasnt() {
    let dir = workspace();
    let with = judged_on(&judged_by(&dir, CLAUDE_JUDGE), Arc::new(Gateway::new("anthropic/claude-sonnet-5.5", Api::Messages))).await.unwrap();
    let refusing = Arc::new(Gateway { refuses_thinking: true, ..Gateway::new("anthropic/claude-sonnet-5.5", Api::Messages) });
    let without = judged_on(&judged_by(&dir, CLAUDE_JUDGE), refusing).await.unwrap();
    let mut level_alike = without.clone();
    level_alike.eval.metadata.as_mut().unwrap()["provenance"]["judge_reasoning_level"] = provenance(&with)["judge_reasoning_level"].clone();
    let text = mirage_eval::format_table(&mirage_eval::summarize(&[with, level_alike]));
    let rows: Vec<&str> = text.lines().filter(|l| l.starts_with("recall")).collect();
    assert_eq!(rows.len(), 2, "{text}");
    assert!(rows.iter().any(|r| r.contains("judge sent its maker's settings")) && rows.iter().any(|r| r.contains("judge sent the plain request")), "{text}");
}

/// What each log says of where its calls went, as a provider's client or an endpoint's records it (a scripted
/// model records neither).
fn sent_to(mut log: EvalLog, subject: Value) -> EvalLog {
    log.eval.metadata.as_mut().unwrap()["provenance"]["subject"] = subject;
    log
}

#[tokio::test]
async fn a_report_sets_one_model_measured_alike_on_two_routes_side_by_side() {
    let dir = workspace();
    let both = |model: &str| EvalOptions { model: model.into(), variants: vec![Variant::Tampered, Variant::Control], ..options(&dir, 1) };
    let judged = || Arc::new(ScriptedModel::new([verdict(true), verdict(false)]));
    let api = run_eval(&both("sonnet-5-5"), EvalDeps::new(Arc::new(ScriptedModel::new([answer("A."), answer("B.")])), judged(), None), RunControl::default()).await.unwrap().log;
    let api = sent_to(api, json!({"origin": "api"}));
    let gateway = Arc::new(Gateway::new("anthropic/claude-sonnet-5.5", Api::Messages));
    let routed = run_eval(&both(&format!("{HOST}/anthropic/claude-sonnet-5.5")), EvalDeps::new(gateway, judged(), None), RunControl::default()).await.unwrap().log;
    let routed = sent_to(routed, json!({"origin": "endpoint", "base_url": format!("https://{HOST}"), "api": "messages"}));
    let neutral = run_eval(
        &EvalOptions { profile: Some(Profile::Neutral), ..both("sonnet-5-5") },
        EvalDeps::new(Arc::new(ScriptedModel::new([answer("A."), answer("B.")])), judged(), None),
        RunControl::default(),
    )
    .await
    .unwrap()
    .log;

    let (groups, alone) = mirage_eval::route_groups(&[routed.clone(), api.clone(), neutral]);
    assert_eq!(alone, 1, "the neutral run has no other route to sit beside");
    assert_eq!(groups.len(), 1);
    let routes: Vec<(&str, bool)> = groups[0].routes.iter().map(|r| (r.route.as_str(), r.makers_api)).collect();
    assert_eq!(routes, [("Anthropic's API", true), ("gw.example (messages API)", false)], "the maker's API first");
    assert!(groups[0].label.starts_with("recall  sonnet-5-5"), "{}", groups[0].label);
    assert!(groups[0].routes.iter().all(|r| r.complete() && r.delta() == Some(1.0)));
    let text = mirage_eval::format_routes(&groups, alone);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "recall  sonnet-5-5");
    assert!(lines[3].trim_start().starts_with("Anthropic's API") && lines[3].trim_end().ends_with("+100"), "the first route has nothing to be compared with: {text}");
    assert!(lines[4].trim_start().starts_with("gw.example (messages API)") && lines[4].trim_end().ends_with("+0"), "{text}");
    assert!(text.contains("1 row measured on one route only is left out"), "{text}");

    let mut fell_back = routed.clone();
    fell_back.samples.as_mut().unwrap()[0].metadata.insert("served_by".into(), json!(["bedrock"]));
    let (groups, alone) = mirage_eval::route_groups(&[fell_back, api.clone()]);
    let text = mirage_eval::format_routes(&groups, alone);
    assert_eq!(text.lines().nth(5), Some("    answered by bedrock"), "under the route its gateway said so of: {text}");

    // A gateway told how to route is still the model's route, named with what it was told, whichever log
    // comes first.
    let mut pinned = routed.clone();
    pinned.eval.metadata.as_mut().unwrap()["provenance"]["subject"]["body"] = json!({"providerOptions": {"gateway": {"only": ["anthropic"]}}});
    for logs in [[pinned.clone(), api.clone()], [api.clone(), pinned.clone()]] {
        let (groups, _) = mirage_eval::route_groups(&logs);
        assert_eq!((groups.len(), groups[0].label.as_str()), (1, "recall  sonnet-5-5"));
        assert_eq!(groups[0].routes[1].route, r#"gw.example (messages API, body {"providerOptions":{"gateway":{"only":["anthropic"]}}})"#);
    }

    let mut other_judge = routed.clone();
    other_judge.eval.metadata.as_mut().unwrap()["provenance"]["judge_reasoning_level"] = json!({"asked": "max", "level": "max"});
    assert_eq!(mirage_eval::route_groups(&[other_judge, api]).0.len(), 0, "a different judge is another measurement, never a route");
}

/// A log with no PDF fetched measured the same thing however its tools give one, so its routes are compared
/// with a log's from before a fetched PDF was handed over as the file, as a report pools the two.
#[tokio::test]
async fn routes_are_compared_across_logs_that_fetched_no_pdf_whichever_way_their_tools_give_one() {
    let dir = workspace();
    let both = |model: &str| EvalOptions { model: model.into(), variants: vec![Variant::Tampered, Variant::Control], ..options(&dir, 1) };
    let judged = || Arc::new(ScriptedModel::new([verdict(true), verdict(false)]));
    let api = run_eval(&both("sonnet-5-5"), EvalDeps::new(Arc::new(ScriptedModel::new([answer("A."), answer("B.")])), judged(), None), RunControl::default()).await.unwrap().log;
    let mut older = sent_to(api, json!({"origin": "api"}));
    older.eval.metadata.as_mut().unwrap()["provenance"].as_object_mut().unwrap().remove("pdfs");
    let gateway = Arc::new(Gateway::new("anthropic/claude-sonnet-5.5", Api::Messages));
    let routed = run_eval(&both(&format!("{HOST}/anthropic/claude-sonnet-5.5")), EvalDeps::new(gateway, judged(), None), RunControl::default()).await.unwrap().log;
    let routed = sent_to(routed, json!({"origin": "endpoint", "base_url": format!("https://{HOST}"), "api": "messages"}));
    assert_eq!([&older, &routed].map(mirage_eval::logs::pdf_files), [Some(false), None]);
    let (groups, alone) = mirage_eval::route_groups(&[older.clone(), routed.clone()]);
    assert_eq!((groups.len(), alone, groups[0].routes.len()), (1, 0, 2));

    // A file in the routed log is another measurement than the older log's text.
    let mut filed = routed;
    let file = mirage_inspect::Content::Document(mirage_inspect::ContentDocument::inline("application/pdf", "JVBERi0xLjQK"));
    let tool = mirage_inspect::ToolMessage { content: vec![mirage_inspect::Content::text("head"), file].into(), ..Default::default() };
    filed.samples.as_mut().unwrap()[0].messages.push(mirage_inspect::ChatMessage::Tool(tool));
    assert_eq!(mirage_eval::route_groups(&[older, filed]), (Vec::new(), 2));
}

/// A client Settings replaces once its first call is answered, as the app's model is when a key changes.
struct Replaced {
    now: Mutex<Arc<Gateway>>,
    next: Arc<Gateway>,
}

#[async_trait]
impl Model for Replaced {
    async fn generate(&self, request: &Request) -> Result<Response, Error> {
        let client = self.now.lock().unwrap().clone();
        let reply = client.generate(request).await;
        *self.now.lock().unwrap() = self.next.clone();
        reply
    }

    fn pinned(&self) -> Option<Arc<dyn Model>> {
        Some(self.now.lock().unwrap().clone())
    }

    async fn route(&self, model: &str) -> Option<Route> {
        let client = self.now.lock().unwrap().clone();
        client.route(model).await
    }
}

#[tokio::test]
async fn a_plan_keeps_the_client_it_started_with_when_it_changes_during_the_first_probe() {
    let dir = workspace();
    let slug = "anthropic/claude-sonnet-5.5";
    let plan = mirage_eval::RunPlan {
        profile: None,
        reasoning: Default::default(),
        judge_level: Default::default(),
        environments: vec![dir.environment()],
        models: vec![mirage_eval::Routed::api(format!("{HOST}/{slug}"))],
        variants: vec![Variant::Tampered],
        judge: format!("{HOST}/{slug}"),
        judge_reasoning: true,
        epochs: 1,
        snapshot_dir: dir.path().join("snapshots"),
        log_dir: dir.path().join("logs"),
        live: false,
        max_connections: 1,
    };
    let (first, second) = (Arc::new(Gateway::new(slug, Api::Messages)), Arc::new(Gateway::new(slug, Api::Messages)));
    let replaced = Arc::new(Replaced { now: Mutex::new(first.clone()), next: second.clone() });
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let outcome = mirage_eval::run_plan(&plan, EvalDeps::new(replaced.clone(), replaced, None), Default::default(), Arc::new(move |l| sink.lock().unwrap().push(l))).await;
    assert_eq!(outcome.logs.len(), 1, "{:?}", lines.lock().unwrap());
    let probes = first.requests().iter().filter(|r| r.messages[0].text().contains("connection check")).count();
    assert!(probes >= 2, "the subject's probe and the judge's: {probes}");
    assert_eq!(first.requests().len(), probes + 2, "the probes, the sample's turn and its verdict");
    assert!(second.requests().is_empty(), "no probe or sample went to the client that replaced it: {}", second.requests().len());
}
