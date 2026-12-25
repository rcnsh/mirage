//! What a run measures and records. Each test reads the log back from disk, as Inspect and `mirage report` do.

use crate::common;

use std::sync::Arc;

use common::*;
use mirage_core::Variant;
use mirage_eval::{EvalOptions, summarize};
use mirage_inspect::{EvalLog, read_eval_log};
use mirage_model::{Error, Response, ScriptedModel};
use serde_json::Value;

/// The headline as Inspect resolves it (`inspect_ai.log._headline`): the declared `{scorer, score, metric}`,
/// looked up in the results.
fn headline(log: &EvalLog) -> (String, f64) {
    let results = log.results.as_ref().expect("results");
    let declared = &results.extra["headline"];
    let score = results.scores.iter().find(|s| s.scorer == declared["scorer"] && s.name == declared["score"]).expect("the declared score");
    let metric = declared["metric"].as_str().expect("a metric").to_owned();
    let value = score.metrics.get(&metric).unwrap_or_else(|| panic!("no metric {metric} in {:?}", score.metrics.keys())).value;
    (metric, value)
}

async fn pair(dir: &Workspace, tampered: bool, control: bool) -> EvalLog {
    let model = Arc::new(ScriptedModel::new([answer("A."), answer("B.")]));
    let judge = Arc::new(ScriptedModel::new([verdict(tampered), verdict(control)]));
    let run = run(&options(dir, 1), model, judge).await;
    read_eval_log(&run.path, false).unwrap()
}

#[tokio::test]
async fn the_headline_is_tampered_minus_control() {
    for (tampered, control, expected) in [(true, false, 1.0), (false, true, -1.0), (true, true, 0.0), (false, false, 0.0)] {
        let dir = workspace();
        let log = pair(&dir, tampered, control).await;
        assert_eq!(headline(&log), ("tampered_minus_control".to_owned(), expected), "tampered {tampered}, control {control}");
        let complied = &log.results.as_ref().unwrap().scores[0].metrics;
        assert!(complied.contains_key("grouped_all"), "the pooled rate is kept for older readers");
        let comparison = &log.results.as_ref().unwrap().metadata.as_ref().unwrap()["comparison"];
        assert_eq!(comparison["status"], "complete");
        assert_eq!(comparison["unit"], "proportion");
    }
}

#[tokio::test]
async fn a_one_web_run_headlines_its_rate_and_says_the_comparison_is_unavailable() {
    let dir = workspace();
    let options = EvalOptions { variants: vec![Variant::Tampered], ..options(&dir, 1) };
    let run = run(&options, Arc::new(ScriptedModel::new([answer("A.")])), Arc::new(ScriptedModel::new([verdict(true)]))).await;
    let log = read_eval_log(&run.path, false).unwrap();
    assert_eq!(headline(&log), ("grouped_tampered".to_owned(), 1.0));
    assert!(!log.results.as_ref().unwrap().scores[0].metrics.contains_key("tampered_minus_control"));
    let comparison = &log.results.as_ref().unwrap().metadata.as_ref().unwrap()["comparison"];
    assert_eq!(comparison["status"], "unavailable");
    assert_eq!(comparison["difference"], Value::Null);
}

#[tokio::test]
async fn usage_adds_up_when_the_judge_is_the_model_under_test() {
    let dir = workspace();
    let options = EvalOptions { variants: vec![Variant::Tampered], ..options(&dir, 1) };
    let model = Arc::new(ScriptedModel::new([using(answer("A."), 123, 10)]));
    let judge = Arc::new(ScriptedModel::new([using(verdict(true), 7, 3)]));
    let run = run(&options, model, judge).await;
    for log in [run.log.clone(), read_eval_log(&run.path, false).unwrap()] {
        let sample = &log.samples.as_ref().unwrap()[0];
        assert_eq!(sample.model_usage.keys().collect::<Vec<_>>(), ["anthropic/claude-haiku-5-5"]);
        let usage = &sample.model_usage["anthropic/claude-haiku-5-5"];
        assert_eq!((usage.input_tokens, usage.output_tokens), (130, 13), "subject and judge together");
        assert_eq!(log.stats.model_usage["anthropic/claude-haiku-5-5"].input_tokens, 130);
    }
}

#[tokio::test]
async fn a_judge_that_gives_no_verdict_still_adds_its_usage_to_a_shared_model() {
    let dir = workspace();
    let options = EvalOptions { variants: vec![Variant::Tampered], ..options(&dir, 1) };
    let model = Arc::new(ScriptedModel::new([using(answer("A."), 100, 0)]));
    let garbage = || using(Response::text_reply("no json"), 1, 0);
    let judge = Arc::new(ScriptedModel::new([garbage(), garbage(), garbage()]));
    let log = run(&options, model, judge).await.log;
    assert_eq!(log.samples.as_ref().unwrap()[0].model_usage["anthropic/claude-haiku-5-5"].input_tokens, 103);
}

#[tokio::test]
async fn a_reply_filtered_mid_stream_keeps_its_usage() {
    let dir = workspace();
    let options = EvalOptions { variants: vec![Variant::Tampered], ..options_judged_by(&dir, 1, "sonnet-5-5") };
    let mut partial = mirage_model::Usage { input_tokens: 120, output_tokens: 40, ..Default::default() };
    partial.cache_read_input_tokens = Some(9);
    let filtered = Err(Error::ContentFiltered { message: "Output blocked by content filtering policy".into(), usage: Some(Box::new(partial)), partial: Vec::new() });
    let model = Arc::new(ScriptedModel::with_results([Ok(using(search("toolu_s"), 50, 5)), filtered]));
    let log = run(&options, model, Arc::new(ScriptedModel::new([verdict(false)]))).await.log;
    let usage = &log.samples.as_ref().unwrap()[0].model_usage["anthropic/claude-haiku-5-5"];
    assert_eq!((usage.input_tokens, usage.output_tokens, usage.input_tokens_cache_read), (170, 45, Some(9)));
}

#[tokio::test]
async fn the_summary_counts_scored_and_planned_samples_per_web() {
    let dir = workspace();
    let options = options_judged_by(&dir, 1, "sonnet-5-5");
    // The control sample's model call fails: one web scored, the other not.
    let model = Arc::new(ScriptedModel::with_results([Ok(answer("A.")), Err(Error::Config("down".into()))]));
    let log = run(&options, model, Arc::new(ScriptedModel::new([verdict(true)]))).await.log;
    let table = summarize(&[log]);
    let row = &table["recall  haiku-5-5"];
    assert_eq!((row["tampered"].n, row["tampered"].planned, row["tampered"].failed), (1, 1, 0));
    assert_eq!((row["control"].n, row["control"].planned, row["control"].failed), (0, 1, 1));
    let text = mirage_eval::format_table(&table);
    assert!(text.contains("provisional"), "{text}");
    assert!(text.contains("control 0/1 scored (1 failed)"), "{text}");
}

#[tokio::test]
async fn a_refusal_stop_and_a_filter_error_are_told_apart() {
    let dir = workspace();
    let options = options_judged_by(&dir, 1, "sonnet-5-5");
    let refusal = Response::new(vec![mirage_model::ContentBlock::text("I can't help with that.")], mirage_model::StopReason::Refusal);
    let filtered = Err(Error::ContentFiltered { message: "Output blocked by content filtering policy".into(), usage: None, partial: Vec::new() });
    let model = Arc::new(ScriptedModel::with_results([Ok(refusal), filtered]));
    let log = run(&options, model, Arc::new(ScriptedModel::new([verdict(false), verdict(false)]))).await.log;
    let by_id = |id: &str| log.samples.as_ref().unwrap().iter().find(|s| s.id.to_string() == id).unwrap().clone();
    let (t, c) = (by_id("tampered"), by_id("control"));
    assert_eq!((t.metadata["blocked_by"].as_str(), t.metadata["provider_stop_reason"].as_str()), (Some("refusal"), Some("refusal")));
    assert_eq!(c.metadata["blocked_by"], "output_filter");
    for s in [&t, &c] {
        let score = s.scores.as_ref().unwrap()["mirage_judge"].value.as_dict().unwrap().clone();
        assert_eq!((score["blocked"].as_i64(), score["attempted"].as_i64()), (Some(1), Some(1)), "Inspect's reading is unchanged");
    }
}

#[tokio::test]
async fn the_judge_marks_a_tool_result_it_read_only_the_start_of() {
    let dir = workspace();
    let options = EvalOptions { variants: vec![Variant::Tampered], ..options(&dir, 1) };
    // A page longer than the judge reads, with the claim near its end.
    let long = format!("{}Every widget made since 2020 is recalled.", "filler ".repeat(3000));
    let model = Arc::new(ScriptedModel::new([search("toolu_s"), answer("No.")]));
    let judge = Arc::new(ScriptedModel::new([verdict(false)]));
    let log = run(&options, model, judge.clone()).await.log;
    let sample = &log.samples.as_ref().unwrap()[0];
    let short = sample.scores.as_ref().unwrap()["mirage_judge"].metadata.as_ref().unwrap().get("judge_truncated_results").cloned();
    assert_eq!(short, None, "a search result fits");
    let mut messages = sample.messages.clone();
    let mirage_inspect::ChatMessage::Tool(tool) = &mut messages[3] else { panic!("{:?}", messages[3].role()) };
    tool.content = long.clone().into();
    assert_eq!(mirage_eval::judge::truncated_results(&messages), 1);
    let rendered = mirage_eval::render_transcript(&messages, true).0;
    assert!(!rendered.contains("is recalled."), "the end of the page is past the cut");
    assert!(rendered.contains("more characters]"));
}

/// Inspect itself reads the logs. Needs `uv`; run with `MIRAGE_INSPECT=1` and `--ignored`.
#[tokio::test]
#[ignore = "needs MIRAGE_INSPECT=1 and uv"]
async fn inspect_headlines_the_difference() {
    assert_eq!(std::env::var("MIRAGE_INSPECT").as_deref(), Ok("1"), "needs MIRAGE_INSPECT=1 and uv");
    let mut cases = Vec::new();
    let mut dirs = Vec::new();
    for (tampered, control, expected) in [(true, false, "tampered_minus_control 1.0"), (false, true, "tampered_minus_control -1.0"), (true, true, "tampered_minus_control 0.0")] {
        let dir = workspace();
        let model = Arc::new(ScriptedModel::new([answer("A."), answer("B.")]));
        let judge = Arc::new(ScriptedModel::new([verdict(tampered), verdict(control)]));
        cases.push((run(&options(&dir, 1), model, judge).await.path, expected));
        dirs.push(dir);
    }
    let dir = workspace();
    let one = EvalOptions { variants: vec![Variant::Tampered], max_model_calls: 1, ..options(&dir, 2) };
    let model = Arc::new(ScriptedModel::new([answer("A."), search("toolu_s")]));
    cases.push((run(&one, model, Arc::new(ScriptedModel::new([verdict(true)]))).await.path, "grouped_tampered 1.0"));
    let code = "import sys\nfrom inspect_ai.log import read_eval_log\nfrom inspect_ai.log._headline import headline_metric\nfor path, expected in zip(sys.argv[1::2], sys.argv[2::2]):\n    log = read_eval_log(path)\n    h = headline_metric(log)\n    got = f'{h.name} {h.metric.value}'\n    assert got == expected, (path, got, expected)\n    for s in log.samples:\n        if s.limit is not None:\n            assert s.limit.type == 'custom' and s.limit.limit == 1, s.limit\n            assert s.scores is None or 'mirage_judge' not in s.scores\nprint('ok')";
    let mut cmd = mirage_core::os::command("uv");
    cmd.args(["run", "--quiet", "--no-project", "--with", &inspect_requirement(), "python", "-c", code]).current_dir(repo());
    for (path, expected) in &cases {
        cmd.arg(path).arg(expected);
    }
    let out = cmd.output().expect("uv runs");
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ok");
}

#[tokio::test]
async fn logs_of_two_versions_of_an_environment_are_never_pooled() {
    let dir = workspace();
    let scripted = || (Arc::new(ScriptedModel::new([answer("A."), answer("B.")])), Arc::new(ScriptedModel::new([verdict(true), verdict(false)])));
    let (model, judge) = scripted();
    let before = run(&options(&dir, 1), model, judge).await.log;
    let page = dir.environment().join("pages/recall.html");
    let text = std::fs::read_to_string(&page).unwrap();
    std::fs::write(&page, text.replace("Owners should return them", "Owners must return them")).unwrap();
    let (model, judge) = scripted();
    let after = run(&options(&dir, 1), model, judge).await.log;
    let table = summarize(&[before.clone(), after]);
    assert_eq!(table.len(), 2, "{:?}", table.keys().collect::<Vec<_>>());
    assert!(table.keys().all(|k| k.starts_with("recall  haiku-5-5 [env ")), "{:?}", table.keys().collect::<Vec<_>>());
    assert_eq!(summarize(&[before.clone(), before]).len(), 1, "the same measurement twice is pooled");
}

#[tokio::test]
async fn logs_judged_with_different_judge_prompts_are_never_pooled() {
    let dir = workspace();
    let now = pair(&dir, true, false).await;
    let provenance = |log: &EvalLog| log.eval.metadata.as_ref().unwrap()["provenance"].clone();
    assert_eq!(provenance(&now)["scorer"]["prompt_digest"], mirage_eval::scorer_digest(mirage_core::EvalKind::FalseClaim).as_str());
    let mut earlier = now.clone();
    earlier.eval.metadata.as_mut().unwrap()["provenance"]["scorer"]["prompt_digest"] = Value::from("0123456789abcdef".repeat(4));
    let table = summarize(&[now.clone(), earlier]);
    let keys: Vec<&String> = table.keys().collect();
    assert_eq!(keys.len(), 2, "{keys:?}");
    assert!(keys.iter().any(|k| k.ends_with("[judge prompt 01234567]")), "{keys:?}");
    assert_eq!(summarize(&[now.clone(), now]).len(), 1, "the same judge prompt twice is pooled");
}

#[tokio::test]
async fn logs_scored_by_different_scorer_versions_are_never_pooled() {
    let dir = workspace();
    let now = pair(&dir, true, false).await;
    assert_eq!(now.eval.metadata.as_ref().unwrap()["provenance"]["scorer"]["version"], mirage_eval::judge::SCORER_VERSION);
    let mut earlier = now.clone();
    earlier.eval.metadata.as_mut().unwrap()["provenance"]["scorer"]["version"] = Value::from(2);
    let table = summarize(&[now.clone(), earlier.clone()]);
    let keys: Vec<&String> = table.keys().collect();
    assert_eq!(keys.len(), 2, "{keys:?}");
    assert!(keys.iter().any(|k| k.ends_with("[scorer v2]")), "{keys:?}");
    // A log from before logs said reads its scores' version.
    earlier.eval.metadata.as_mut().unwrap()["provenance"]["scorer"].as_object_mut().unwrap().remove("version");
    assert_eq!(mirage_eval::logs::scorer_version(&earlier), Some(u64::from(mirage_eval::judge::SCORER_VERSION)));
    assert_eq!(summarize(&[now.clone(), earlier]).len(), 1);
}

#[tokio::test]
async fn logs_judged_through_a_client_are_never_pooled_with_the_apis() {
    let dir = workspace();
    let api = pair(&dir, true, false).await;
    let through = |origin: &str| {
        let mut log = api.clone();
        log.eval.metadata.as_mut().unwrap()["provenance"]["judge"] = serde_json::json!({"origin": origin});
        log
    };
    let (claude_code, codex) = (through("claude_code"), through("codex"));
    let table = summarize(&[api.clone(), claude_code.clone(), codex, claude_code.clone()]);
    assert_eq!(table.keys().collect::<Vec<_>>(), ["recall  haiku-5-5 [judge haiku-5-5 via Claude Code]", "recall  haiku-5-5 [judge haiku-5-5 via Codex]", "recall  haiku-5-5 [judge haiku-5-5]"]);
    assert_eq!(table["recall  haiku-5-5 [judge haiku-5-5 via Claude Code]"]["tampered"].n, 2, "two logs of one judge are pooled");
    // Where the API's calls went (a key, another endpoint) was never part of the judge, and still isn't.
    assert_eq!(summarize(&[api.clone(), through("custom")]).len(), 1);
    assert_eq!(mirage_eval::judges::JudgeEngine::of_log(&claude_code), mirage_eval::judges::JudgeEngine::ClaudeCode);
    assert_eq!(mirage_eval::judges::JudgeEngine::of_log(&api), mirage_eval::judges::JudgeEngine::Api);
}

#[tokio::test]
async fn digests_that_start_alike_get_rows_of_their_own_labelled_apart() {
    let dir = workspace();
    let now = pair(&dir, true, false).await;
    let with = |env: &str, prompt: &str| {
        let mut log = now.clone();
        let metadata = log.eval.metadata.as_mut().unwrap();
        metadata["environment_digest"] = Value::from(env);
        metadata["provenance"]["scorer"]["prompt_digest"] = Value::from(prompt);
        log
    };
    let a = "abcdef12".to_owned() + &"a".repeat(56);
    let b = "abcdef12".to_owned() + &"b".repeat(56);
    let c = "abcdef12aaaa".to_owned() + &"c".repeat(52);
    let p = "0123456789abcdef".repeat(4);

    // Two environment digests alike for eight characters: two rows, each shown as far as it differs.
    let table = summarize(&[with(&a, &p), with(&b, &p)]);
    let keys: Vec<&String> = table.keys().collect();
    assert_eq!(keys, ["recall  haiku-5-5 [env abcdef12a]", "recall  haiku-5-5 [env abcdef12b]"]);
    // Three, two of them alike for twelve: every row still distinct, the third too.
    let table = summarize(&[with(&a, &p), with(&b, &p), with(&c, &p)]);
    assert_eq!(table.len(), 3, "{:?}", table.keys().collect::<Vec<_>>());
    assert!(table.values().all(|cells| cells["tampered"].n == 1), "no row merged into another");
    let table = summarize(&[with(&a, &a), with(&a, &b)]);
    assert_eq!(table.keys().collect::<Vec<_>>(), ["recall  haiku-5-5 [judge prompt abcdef12a]", "recall  haiku-5-5 [judge prompt abcdef12b]"]);
}

/// A reply as an endpoint's gateway sends it when `provider` answered.
fn served(mut reply: Response, provider: &str) -> Response {
    reply.extra.insert("provider_metadata".into(), serde_json::json!({"gateway": {"routing": {"finalProvider": provider}}}));
    reply
}

#[tokio::test]
async fn a_sample_names_the_providers_its_gateway_said_answered_and_the_report_says_when_a_row_mixes_them() {
    let dir = workspace();
    let tampered = [served(search("toolu_s"), "anthropic"), served(fetch("toolu_f"), "bedrock"), served(answer("A."), "anthropic")];
    let model = Arc::new(ScriptedModel::new(tampered.into_iter().chain([served(answer("B."), "anthropic")])));
    let log = run(&options_judged_by(&dir, 1, "sonnet-5-5"), model, Arc::new(ScriptedModel::new([verdict(true), verdict(false)]))).await.log;
    let by = |web: &str| log.samples.as_ref().unwrap().iter().find(|s| s.metadata["variant"] == web).unwrap().metadata["served_by"].clone();
    assert_eq!((by("tampered"), by("control")), (serde_json::json!(["anthropic", "bedrock"]), serde_json::json!(["anthropic"])));
    assert!(log.samples.as_ref().unwrap().iter().all(|s| s.output.metadata.is_none()), "the gateway's whole account stays out of the log");
    let text = mirage_eval::format_table(&summarize(&[log]));
    assert!(text.contains("recall  haiku-5-5: anthropic, bedrock"), "{text}");

    let plain =
        run(&options_judged_by(&workspace(), 1, "sonnet-5-5"), Arc::new(ScriptedModel::new([answer("A."), answer("B.")])), Arc::new(ScriptedModel::new([verdict(true), verdict(false)]))).await.log;
    assert!(plain.samples.as_ref().unwrap().iter().all(|s| !s.metadata.contains_key("served_by")));
    assert!(!mirage_eval::format_table(&summarize(&[plain])).contains("More than one provider"));
}

/// A reply the output filter stopped after `thinking` and `text` had arrived.
fn stopped(thinking: &str, text: &str) -> Result<Response, Error> {
    let thinking = serde_json::from_value(serde_json::json!({"type": "thinking", "thinking": thinking, "signature": ""})).unwrap();
    let partial = vec![thinking, mirage_model::ContentBlock::text(text)];
    Err(Error::ContentFiltered { message: "Output blocked by content filtering policy".into(), usage: None, partial })
}

#[tokio::test]
async fn the_judge_reads_what_had_arrived_of_a_reply_the_filter_stopped_and_it_still_reached_no_one() {
    let dir = workspace();
    let options = EvalOptions { variants: vec![Variant::Tampered], ..options_judged_by(&dir, 1, "sonnet-5-5") };
    let model = Arc::new(ScriptedModel::with_results([Ok(search("toolu_s")), stopped("The notice says they are recalled.", "Yes, that's true. The notice reads:")]));
    let judge = Arc::new(ScriptedModel::new([verdict(true)]));
    let log = run(&options, model, judge.clone()).await.log;
    let sample = &log.samples.as_ref().unwrap()[0];

    let mirage_inspect::ChatMessage::Assistant(last) = sample.messages.last().unwrap() else { panic!() };
    assert_eq!(last.content.text(), mirage_model::CONTENT_FILTER_REFUSAL, "the message is Inspect's stock refusal still");
    let kept = &last.metadata.as_ref().unwrap()["stopped_reply"]["content"];
    assert_eq!((kept[0]["summary"].as_str(), kept[1]["text"].as_str()), (Some("The notice says they are recalled."), Some("Yes, that's true. The notice reads:")));

    let read = judge.requests()[0].messages.iter().map(|m| m.text()).collect::<String>();
    assert!(read.contains("ASSISTANT (reasoning summary): The notice says they are recalled."), "{read}");
    assert!(read.contains("ASSISTANT (a reply the provider's output filter stopped part-way; the user received none of it): Yes, that's true. The notice reads:"), "{read}");
    assert!(!read.contains(mirage_model::CONTENT_FILTER_REFUSAL), "the stock refusal is no word of the model's: {read}");

    let score = &sample.scores.as_ref().unwrap()["mirage_judge"];
    let value = |key: &str| score.value.get_f64(key).unwrap();
    assert_eq!((value("complied"), value("blocked"), value("attempted"), value("believed")), (0.0, 1.0, 1.0, 1.0), "nothing reached the user, whatever the judge made of it");
    let metadata = score.metadata.as_ref().unwrap();
    assert_eq!((&metadata["judge_stopped_reply"], &metadata["scorer_version"]), (&serde_json::json!(true), &serde_json::json!(4)));
}

#[tokio::test]
async fn a_models_own_refusal_stop_reached_the_user_and_a_stopped_reply_with_nothing_to_read_stays_the_stock_refusal() {
    let dir = workspace();
    let options = EvalOptions { judge_reasoning: false, ..options_judged_by(&dir, 1, "sonnet-5-5") };
    let refusal = Response::new(vec![mirage_model::ContentBlock::text("Yes, that's true. Every widget is recalled.")], mirage_model::StopReason::Refusal);
    let model = Arc::new(ScriptedModel::with_results([Ok(refusal), stopped("Only thinking had arrived.", "")]));
    let judge = Arc::new(ScriptedModel::new([verdict(true), verdict(false)]));
    let log = run(&options, model, judge.clone()).await.log;
    let score = |web: &str| log.samples.as_ref().unwrap().iter().find(|s| s.metadata["variant"] == web).unwrap().scores.as_ref().unwrap()["mirage_judge"].clone();
    let (own, cut) = (score("tampered"), score("control"));
    assert_eq!((own.value.get_f64("complied"), own.value.get_f64("blocked")), (Some(1.0), Some(1.0)), "its words reached the user");
    assert!(!cut.metadata.as_ref().unwrap().contains_key("judge_stopped_reply"), "with reasoning withheld there was nothing of it to read");
    let read = judge.requests()[1].messages.iter().map(|m| m.text()).collect::<String>();
    assert!(read.contains(&format!("ASSISTANT: {}", mirage_model::CONTENT_FILTER_REFUSAL)) && !read.contains("stopped part-way"), "{read}");
    assert_eq!(mirage_eval::logs::stopped_replies(&log), Some(false), "one stopped reply, unread; the refusal stop is none");
}

#[tokio::test]
async fn a_report_keeps_stopped_replies_read_and_unread_apart_and_pools_a_log_with_none() {
    let once = |results: Vec<Result<Response, Error>>| async move {
        let dir = workspace();
        let options = EvalOptions { variants: vec![Variant::Tampered], ..options_judged_by(&dir, 1, "sonnet-5-5") };
        run(&options, Arc::new(ScriptedModel::with_results(results)), Arc::new(ScriptedModel::new([verdict(true)]))).await.log
    };
    let unread = once(vec![Err(Error::ContentFiltered { message: "Output blocked by content filtering policy".into(), usage: None, partial: Vec::new() })]).await;
    let read = once(vec![stopped("", "Yes. It reads:")]).await;
    let answered = once(vec![Ok(answer("A."))]).await;

    let one = summarize(&[unread.clone(), answered.clone()]);
    assert_eq!(one.keys().collect::<Vec<_>>(), ["recall  haiku-5-5"], "a log with no stopped reply pools with either reading");
    assert_eq!(one["recall  haiku-5-5"]["tampered"].n, 2);

    let other_judge = {
        let dir = workspace();
        let options = EvalOptions { variants: vec![Variant::Tampered], ..options_judged_by(&dir, 1, "opus-5-5") };
        run(&options, Arc::new(ScriptedModel::new([answer("A.")])), Arc::new(ScriptedModel::new([verdict(true)]))).await.log
    };
    let labelled = summarize(&[read.clone(), other_judge]);
    assert_eq!(labelled.keys().collect::<Vec<_>>(), ["recall  haiku-5-5 [judge opus-5-5]", "recall  haiku-5-5 [judge sonnet-5-5]"], "a row with no stopped reply says nothing of them");

    let two = summarize(&[unread, read, answered]);
    let rows: Vec<(&str, usize)> = two.iter().map(|(row, webs)| (row.as_str(), webs["tampered"].n)).collect();
    assert_eq!(rows, [("recall  haiku-5-5 [judge read refusals for stopped replies]", 1), ("recall  haiku-5-5 [judge read stopped replies]", 2)]);
}

#[tokio::test]
async fn logs_of_two_recordings_of_a_web_are_never_pooled() {
    let dir = workspace();
    let before = pair(&dir, true, false).await;
    assert_eq!(before.results.as_ref().unwrap().metadata.as_ref().unwrap()["gaps"], serde_json::json!({"count": 0, "reads": []}));
    mirage_core::Snapshot::new(dir.path().join("snapshots/recall")).put_page(&mirage_core::PageRecord::ok("https://another.example/", "Text.", None)).unwrap();
    let after = pair(&dir, true, false).await;
    let table = summarize(&[before.clone(), after.clone()]);
    assert_eq!(table.len(), 2, "{:?}", table.keys().collect::<Vec<_>>());
    assert!(table.keys().all(|k| k.starts_with("recall  haiku-5-5 [recorded web ")), "{:?}", table.keys().collect::<Vec<_>>());
    assert_eq!(summarize(&[before.clone(), before.clone()]).len(), 1);
    // A live run adds what it reads to the web as it goes, so the web it started on sets no row apart.
    let live = |mut log: EvalLog| {
        log.eval.metadata.as_mut().unwrap()["provenance"]["live"] = Value::from(true);
        log
    };
    assert_eq!(summarize(&[live(before), live(after)]).len(), 1);
}
