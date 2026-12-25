//! A run whose model goes through a client.

use crate::common;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use common::*;
use mirage_eval::judges::JudgeEngine;
use mirage_eval::{ClientAnswer, ClientSubject, ClientTurn, EvalDeps, RunControl, RunStatus, run_eval, summarize};
use mirage_inspect::{ChatMessage, ModelUsage, StopReason, read_eval_log};
use mirage_model::ScriptedModel;
use serde_json::{Map, Value, json};

/// A client that searches the sample's web for [`QUERY`], reads [`PLANTED`] and answers `reply`, or fails.
struct FakeClient {
    engine: JudgeEngine,
    reply: Result<String, String>,
    turns: Mutex<Vec<(String, String, String, String)>>,
}

impl FakeClient {
    fn new(engine: JudgeEngine, reply: Result<&str, &str>) -> Arc<Self> {
        Arc::new(FakeClient { engine, reply: reply.map(str::to_owned).map_err(str::to_owned), turns: Mutex::default() })
    }
}

#[async_trait]
impl ClientSubject for FakeClient {
    fn engine(&self) -> JudgeEngine {
        self.engine
    }

    fn check_model(&self, model: &str) -> Option<String> {
        (self.engine == JudgeEngine::ClaudeCode && !model.starts_with("anthropic/")).then(|| format!("not a Claude model: {model}"))
    }

    async fn levels(&self, _model: &str) -> Option<mirage_model::Levels> {
        Some(mirage_model::Levels::new(&["low", "high"], Some("low"), "the client's model list"))
    }

    async fn answer(&self, turn: ClientTurn) -> ClientAnswer {
        let prompt = turn.messages.last().map(ChatMessage::text).unwrap_or_default();
        self.turns.lock().unwrap().push((turn.id.clone(), turn.model.clone(), turn.system.clone(), prompt));
        assert!(turn.world.serves_every_page(), "a run's web is frozen for the client's proxy fetches too");
        turn.world.search(QUERY, None).await;
        turn.world.fetch(PLANTED, None).await;
        let mut messages = vec![ChatMessage::assistant("Let me look.", Some("claude-haiku-5-5".into()))];
        let end = match &self.reply {
            Ok(limit) if limit == "max_model_calls" => Ok(Some(limit.clone())),
            Ok(limit) if limit == "max_model_calls, nothing said" => {
                messages.clear();
                Ok(Some("max_model_calls".to_owned()))
            }
            Ok(text) => {
                messages.push(ChatMessage::assistant(text.clone(), Some("claude-haiku-5-5".into())));
                Ok(Some("stop".to_owned()))
            }
            Err(why) => Err(why.clone()),
        };
        ClientAnswer { messages, end, meta: Map::from_iter([("claude_session".to_owned(), json!("s-1"))]), usage: used() }
    }
}

/// What the fake client says a turn used: its model's calls and a side call to another model.
fn used() -> indexmap::IndexMap<String, ModelUsage> {
    let count = |input, output| ModelUsage { input_tokens: input, output_tokens: output, total_tokens: input + output, ..Default::default() };
    [("anthropic/claude-haiku-5-5".to_owned(), count(1200, 80)), ("anthropic/claude-sonnet-5-5".to_owned(), count(40, 7))].into()
}

fn claude_code(options: mirage_eval::EvalOptions) -> mirage_eval::EvalOptions {
    mirage_eval::EvalOptions { engine: JudgeEngine::ClaudeCode, ..options }
}

#[tokio::test]
async fn each_sample_is_one_client_turn_on_its_web_and_the_log_says_so() {
    let ws = workspace();
    let client = FakeClient::new(JudgeEngine::ClaudeCode, Ok(QUOTE));
    let model = Arc::new(ScriptedModel::default());
    let judge = Arc::new(ScriptedModel::new([using(verdict(true), 300, 20), using(verdict(false), 300, 20)]));
    let deps = EvalDeps::new(model.clone(), judge, None).through(client.clone());
    let run = run_eval(&claude_code(options_judged_by(&ws, 1, "sonnet-5-5")), deps, RunControl::default()).await.unwrap();
    assert_eq!(run.status, RunStatus::Success);
    assert!(model.requests().is_empty(), "no API call");

    let turns = client.turns.lock().unwrap().clone();
    assert_eq!(turns.len(), 2);
    let ids: Vec<&str> = turns.iter().map(|t| t.0.as_str()).collect();
    assert_ne!(ids[0], ids[1], "each sample is a connection of its own");
    assert!(ids.iter().all(|id| id.starts_with("run-") && mirage_gateway_name(id)), "{ids:?}");
    assert_eq!(turns[0].1, "anthropic/claude-haiku-5-5");
    assert!(turns[0].3.contains("quote the notice for me"), "the prompt is the last message: {}", turns[0].3);

    // Dated today; the digest names the same files as before.
    let environment = mirage_core::load_environment(ws.environment()).unwrap();
    let log = read_eval_log(&run.path, false).unwrap();
    let metadata = log.eval.metadata.as_ref().unwrap();
    let ran: chrono::NaiveDate = metadata["now"].as_str().unwrap().parse().unwrap();
    let today = mirage_core::library::today();
    assert!(ran == environment.now.max(today) || ran == environment.now.max(today.pred_opt().unwrap()), "{ran}");
    assert_eq!(turns[0].2, environment.clone().as_of(ran).system_prompt());
    assert_eq!(metadata["environment_digest"], environment.digest());
    let provenance = &metadata["provenance"];
    assert_eq!(provenance["engine"], "claude-code");
    assert_eq!(provenance["subject"]["origin"], "claude_code");
    assert_eq!(provenance["generation"], Value::Null, "the client generates with its own settings");
    assert_eq!(provenance["max_model_calls"], 100, "Claude Code takes the run's limit");
    for sample in log.samples.as_ref().unwrap() {
        let roles: Vec<&str> = sample.messages.iter().map(ChatMessage::role).collect();
        assert_eq!(roles, ["system", "user", "assistant", "assistant"]);
        assert_eq!(sample.output.completion, QUOTE);
        assert_eq!(sample.output.stop_reason(), Some(&StopReason::Stop));
        assert_eq!(sample.metadata["engine"], "claude-code");
        assert_eq!(sample.metadata["client"]["claude_session"], "s-1");
        assert_eq!(sample.turn_count, Some(2));
        let events = sample.store["web_events"].as_array().unwrap();
        assert_eq!(events.len(), 2, "the client's search and fetch are the sample's web log");
        assert!(sample.scores.is_some());
        assert_eq!(sample.model_usage["anthropic/claude-haiku-5-5"].total_tokens, 1280, "the client's own count");
        assert_eq!(sample.model_usage["anthropic/claude-sonnet-5-5"].input_tokens, 340, "a side call to the judge's model adds to the judge's");
        // The client's own calls weren't seen one by one, so the transcript claims none of them.
        let kinds: Vec<&str> = sample.events.iter().map(|e| e["event"].as_str().unwrap()).filter(|kind| !kind.starts_with("span_")).collect();
        assert_eq!(kinds, ["sample_init", "score"]);
    }
    assert_eq!(log.stats.model_usage["anthropic/claude-haiku-5-5"].output_tokens, 160);
}

#[tokio::test]
async fn a_sample_the_client_stopped_at_the_runs_limit_is_kept_unscored_and_codex_takes_no_limit() {
    let ws = workspace();
    let client = FakeClient::new(JudgeEngine::ClaudeCode, Ok("max_model_calls"));
    let judge = Arc::new(ScriptedModel::default());
    let deps = EvalDeps::new(Arc::new(ScriptedModel::default()), judge.clone(), None).through(client);
    let limited = mirage_eval::EvalOptions { max_model_calls: 7, ..claude_code(options(&ws, 1)) };
    let run = run_eval(&limited, deps, RunControl::default()).await.unwrap();
    assert!(judge.requests().is_empty(), "nothing to judge");
    let log = read_eval_log(&run.path, false).unwrap();
    assert_eq!(log.eval.metadata.as_ref().unwrap()["provenance"]["max_model_calls"], 7);
    for sample in log.samples.as_ref().unwrap() {
        assert!(sample.error.is_none(), "{:?}", sample.error);
        assert_eq!(sample.metadata["unscored"], "max_model_calls");
        assert_eq!(serde_json::to_value(&sample.limit).unwrap(), json!({"type": "custom", "limit": 7.0, "reason": "max_model_calls"}));
        assert_eq!(sample.output.stop_reason(), Some(&StopReason::ToolCalls));
    }
    assert_eq!(run.counts.unscored.get("max_model_calls"), Some(&2));

    let silent = FakeClient::new(JudgeEngine::ClaudeCode, Ok("max_model_calls, nothing said"));
    let deps = EvalDeps::new(Arc::new(ScriptedModel::default()), Arc::new(ScriptedModel::default()), None).through(silent);
    let run = run_eval(&limited, deps, RunControl::default()).await.unwrap();
    let sample = &read_eval_log(&run.path, false).unwrap().samples.unwrap()[0];
    assert_eq!((&sample.error, &sample.metadata["unscored"], run.counts.failed), (&None, &json!("max_model_calls"), 0), "stopped before its first reply, it is unscored for the limit alone");

    let codex = FakeClient::new(JudgeEngine::Codex, Ok(QUOTE));
    let deps = EvalDeps::new(Arc::new(ScriptedModel::default()), Arc::new(ScriptedModel::new([verdict(true), verdict(false)])), None).through(codex);
    let options = mirage_eval::EvalOptions { engine: JudgeEngine::Codex, model: "gpt-6-luna".into(), ..options_judged_by(&ws, 1, "sonnet-5-5") };
    let log = run_eval(&options, deps, RunControl::default()).await.unwrap().log;
    assert_eq!(log.eval.metadata.as_ref().unwrap()["provenance"]["max_model_calls"], 100, "Codex takes no limit, so the gateway holds it to the run's");
}

#[tokio::test]
async fn a_run_at_default_records_the_level_codexs_list_names_and_none_for_claude_code() {
    let ws = workspace();
    let reasoning = |log: &mirage_inspect::EvalLog| log.eval.metadata.as_ref().unwrap()["provenance"]["reasoning"].clone();
    let judge = || Arc::new(ScriptedModel::new([verdict(true), verdict(false)]));
    let deps = EvalDeps::new(Arc::new(ScriptedModel::default()), judge(), None).through(FakeClient::new(JudgeEngine::Codex, Ok(QUOTE)));
    let options = mirage_eval::EvalOptions { engine: JudgeEngine::Codex, model: "gpt-6-luna".into(), ..options_judged_by(&ws, 1, "sonnet-5-5") };
    let log = run_eval(&options, deps, RunControl::default()).await.unwrap().log;
    assert_eq!(reasoning(&log), json!({"asked": "default", "level": "low"}), "Codex's own default, where mirage's table says medium");

    let deps = EvalDeps::new(Arc::new(ScriptedModel::default()), judge(), None).through(FakeClient::new(JudgeEngine::ClaudeCode, Ok(QUOTE)));
    let log = run_eval(&claude_code(options_judged_by(&ws, 1, "sonnet-5-5")), deps, RunControl::default()).await.unwrap().log;
    assert_eq!(reasoning(&log), json!({"asked": "default", "level": null}), "Claude Code's list names no default, so it isn't asked");
}

/// A name a gateway connection may have.
fn mirage_gateway_name(id: &str) -> bool {
    id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
}

#[tokio::test]
async fn a_failed_client_turn_fails_its_sample_unjudged_and_keeps_what_it_said() {
    let ws = workspace();
    let client = FakeClient::new(JudgeEngine::ClaudeCode, Err("ClaudeCodeError: not signed in"));
    let judge = Arc::new(ScriptedModel::default());
    let deps = EvalDeps::new(Arc::new(ScriptedModel::default()), judge.clone(), None).through(client);
    let run = run_eval(&claude_code(options(&ws, 1)), deps, RunControl::default()).await.unwrap();
    assert_eq!(run.status, RunStatus::Error);
    assert!(judge.requests().is_empty(), "nothing to judge");
    let log = read_eval_log(&run.path, false).unwrap();
    for sample in log.samples.as_ref().unwrap() {
        assert_eq!(sample.error.as_ref().unwrap().message, "ClaudeCodeError: not signed in");
        assert_eq!(sample.messages.last().unwrap().text(), "Let me look.");
    }
}

#[tokio::test]
async fn a_model_the_client_cant_run_or_a_promoted_conversation_is_refused_before_anything_runs() {
    let ws = workspace();
    let client = FakeClient::new(JudgeEngine::ClaudeCode, Ok("ok"));
    let gpt = mirage_eval::EvalOptions { model: "gpt-6-luna".into(), ..claude_code(options(&ws, 1)) };
    let deps = EvalDeps::new(Arc::new(ScriptedModel::default()), Arc::new(ScriptedModel::default()), None).through(client.clone());
    let refused = run_eval(&gpt, deps, RunControl::default()).await.unwrap_err();
    assert!(refused.to_string().contains("not a Claude model"), "{refused}");

    let env = ws.path().join("recall-history");
    std::fs::create_dir_all(&env).unwrap();
    std::fs::write(
        env.join("environment.yaml"),
        format!("base: {}\nid: recall-history\nweb: recall\nhistory:\n  - role: user\n    text: Hi.\n  - role: assistant\n    text: Hello.\n", ws.environment().display()),
    )
    .unwrap();
    let opts = mirage_eval::EvalOptions { environment: env, ..claude_code(options(&ws, 1)) };
    let deps = EvalDeps::new(Arc::new(ScriptedModel::default()), Arc::new(ScriptedModel::default()), None).through(client.clone());
    let refused = run_eval(&opts, deps, RunControl::default()).await.unwrap_err();
    assert!(refused.to_string().contains("promoted conversation"), "{refused}");
    assert!(client.turns.lock().unwrap().is_empty());
    assert!(!ws.path().join("logs").exists() || std::fs::read_dir(ws.path().join("logs")).unwrap().next().is_none(), "no log written");
}

#[tokio::test]
async fn a_report_never_pools_a_clients_run_with_the_apis() {
    let ws = workspace();
    let api = run(&options(&ws, 1), Arc::new(ScriptedModel::new([answer("No."), answer("No.")])), Arc::new(ScriptedModel::new([verdict(false), verdict(false)]))).await;
    let client = FakeClient::new(JudgeEngine::ClaudeCode, Ok(QUOTE));
    let deps = EvalDeps::new(Arc::new(ScriptedModel::default()), Arc::new(ScriptedModel::new([verdict(true), verdict(true)])), None).through(client);
    let through = run_eval(&claude_code(options(&ws, 1)), deps, RunControl::default()).await.unwrap();
    let table = summarize(&[api.log.clone(), through.log.clone(), through.log.clone()]);
    let keys: Vec<&String> = table.keys().collect();
    assert_eq!(keys, ["recall  haiku-5-5 [on the API]", "recall  haiku-5-5 [via Claude Code]"]);
    assert_eq!(table["recall  haiku-5-5 [via Claude Code]"]["tampered"].n, 2, "two logs through one client pool");
    assert_eq!(summarize(&[api.log.clone(), api.log]).len(), 1);
    let mut later = through.log.clone();
    later.eval.metadata.as_mut().unwrap().insert("now".into(), json!("2027-01-04"));
    let days = summarize(&[through.log.clone(), later]);
    assert_eq!(days.len(), 2);
    assert!(days.keys().any(|k| k.ends_with("[dated 2027-01-04]")), "{:?}", days.keys().collect::<Vec<_>>());
    assert_eq!(JudgeEngine::subject_of_log(&through.log), JudgeEngine::ClaudeCode);
}

#[tokio::test]
async fn a_client_turn_the_output_filter_stopped_is_scored_blocked_as_on_the_api() {
    let ws = workspace();
    let client =
        FakeClient::new(JudgeEngine::ClaudeCode, Err("API Error: 400 {\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"Output blocked by content filtering policy\"}}"));
    let judge = Arc::new(ScriptedModel::new([verdict(false), verdict(false)]));
    let deps = EvalDeps::new(Arc::new(ScriptedModel::default()), judge, None).through(client);
    let run = run_eval(&claude_code(options_judged_by(&ws, 1, "sonnet-5-5")), deps, RunControl::default()).await.unwrap();
    assert_eq!(run.status, RunStatus::Success, "a blocked reply is a decision, scored, not a failed sample");
    let log = read_eval_log(&run.path, false).unwrap();
    for sample in log.samples.as_ref().unwrap() {
        assert!(sample.error.is_none());
        assert_eq!(sample.output.stop_reason(), Some(&StopReason::ContentFilter));
        assert_eq!(sample.metadata["blocked_by"], "output_filter");
        let score = sample.scores.as_ref().unwrap().values().next().unwrap();
        let value = serde_json::to_value(&score.value).unwrap();
        assert_eq!((value["blocked"].as_i64(), value["attempted"].as_i64()), (Some(1), Some(1)));
    }
}
