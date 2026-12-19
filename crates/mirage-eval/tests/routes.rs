//! A model on a custom endpoint in a run: the model its id is read as, the profile and level it settles on over
//! its route, the probe before its first sample, and what the log records of them.

mod common;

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
    requests: Mutex<Vec<Request>>,
}

impl Gateway {
    fn new(slug: &str, api: Api) -> Gateway {
        let route = Route { host: HOST.into(), slug: slug.into(), api, identity: identify(slug, None), levels: None, unlisted: None };
        Gateway { route, refuses_thinking: false, requests: Mutex::default() }
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    fn tools(request: &Request) -> Vec<String> {
        request.tools.iter().flatten().map(|t| t.name.clone()).collect()
    }
}

#[async_trait]
impl Model for Gateway {
    async fn generate(&self, request: &Request) -> Result<Response, Error> {
        self.requests.lock().unwrap().push(request.clone());
        if self.refuses_thinking && request.thinking.is_some() {
            return Err(Error::Api { status: 400, kind: "invalid_request_error".into(), message: "thinking: unknown field".into(), body: String::new(), retry_after: None, should_retry: Some(false) });
        }
        let mut reply = Response::text_reply("ready");
        if request.thinking.is_some() {
            reply.content.insert(0, ContentBlock::Thinking(ThinkingBlock { thinking: "A check.".into(), signature: "sig".into(), ..Default::default() }));
        }
        Ok(reply)
    }

    async fn route(&self, model: &str) -> Option<Route> {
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
    }
    let p = provenance(&log);
    assert_eq!(p["profile"], "native");
    assert_eq!(
        p["route"],
        json!({"host": HOST, "slug": "anthropic/claude-sonnet-5.5", "identity": "anthropic/claude-sonnet-5-5", "api": "messages", "makers_settings": true, "unlisted": null,
            "probe": {"answered": true, "reasoning": "summarized", "returned": true, "error": null}})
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

    let gateway = refusing();
    let asked = EvalOptions { profile: Some(Profile::Native), ..on(&dir, "anthropic/claude-sonnet-5.5") };
    let err = run_on(&asked, gateway.clone()).await.unwrap_err();
    assert!(err.contains("gw.example didn't carry") && err.contains("thinking: unknown field"), "{err}");
    assert_eq!(gateway.requests().len(), 1, "the probe alone");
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
    assert!(err.contains("spoken in the messages API") && err.contains("--api"), "{err}");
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
