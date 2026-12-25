//! Checks against the run logs under `$MIRAGE_LOGS` (not committed), Inspect's and mirage's: each raw API
//! reply converted and compared with the log's record of it, the judge's prompt rebuilt, the deterministic scores
//! recomputed.
//!
//! Those logs were written when environments were called scenarios: their scorer's option is `scenario` and
//! the judge prompt says "Notes for this scenario:", so this test reads both as the current form. Their scores
//! list the keys of their day, a prefix of today's.

use std::path::PathBuf;

use mirage_core::Environment;
use mirage_eval::convert::{assistant_message, content_filtered_output, model_output};
use mirage_eval::judge::{delivered, exposed, judge_prompt, saw_claim, verbatim};
use mirage_eval::{SCORE_KEYS, SCORER, render_transcript};
use mirage_inspect::{EvalSample, StopReason, list_eval_logs, read_eval_log};
use mirage_model::Response;
use serde_json::{Map, Value};

fn logs() -> Vec<PathBuf> {
    let dir = std::env::var_os("MIRAGE_LOGS").expect("needs MIRAGE_LOGS, a folder of real run logs");
    list_eval_logs(&dir).unwrap().into_iter().filter(|p| p.extension().is_some_and(|e| e == "eval")).collect()
}

fn resolve(value: &mut Value, attachments: &Map<String, Value>) {
    match value {
        Value::String(s) => {
            if let Some(text) = s.strip_prefix("attachment://").and_then(|h| attachments.get(h)).and_then(Value::as_str) {
                *s = text.to_owned();
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| resolve(v, attachments)),
        Value::Object(map) => map.values_mut().for_each(|v| resolve(v, attachments)),
        _ => {}
    }
}

fn clean(value: &Value, drop: &[&str]) -> Value {
    match value {
        Value::Object(map) => Value::Object(map.iter().filter(|(k, v)| !v.is_null() && !drop.contains(&k.as_str())).map(|(k, v)| (k.clone(), clean(v, drop))).collect()),
        Value::Array(items) => Value::Array(items.iter().map(|v| clean(v, drop)).collect()),
        other => other.clone(),
    }
}

fn resolved(sample: &EvalSample) -> (Value, Vec<Value>) {
    let attachments: Map<String, Value> = sample.attachments.iter().map(|(k, v)| (k.clone(), Value::from(v.clone()))).collect();
    let mut whole = serde_json::to_value(sample).unwrap();
    resolve(&mut whole, &attachments);
    let events = whole["events"].as_array().cloned().unwrap_or_default();
    (whole, events)
}

#[test]
#[ignore = "needs MIRAGE_LOGS, a folder of real run logs"]
fn replies_convert_as_inspect_recorded_them() {
    let logs = logs();
    let (mut replies, mut messages, mut filtered_seen) = (0, 0, 0);
    for path in &logs {
        let log = read_eval_log(path, false).unwrap();
        for sample in log.samples.as_deref().unwrap_or_default() {
            let (whole, events) = resolved(sample);
            // A sample mirage wrote, whose model events hold no raw API call: nothing of Inspect's to compare.
            if !events.iter().any(|e| e["event"] == "model" && e["call"].is_object()) {
                continue;
            }
            let mut converted = Vec::new();
            for event in events.iter().filter(|e| e["event"] == "model" && e["call"]["response"].is_object() && e["call"]["response"].get("error").is_none()) {
                let response: Response = serde_json::from_value(event["call"]["response"].clone()).unwrap();
                let is_judge = event["origin"] == "scorer";
                let message = assistant_message(&response, &mirage_model::Provider::Anthropic, !is_judge);
                let ours = serde_json::to_value(model_output(&response, message.clone(), None)).unwrap();
                let theirs = &event["output"];
                let drop = ["id", "time"];
                assert_eq!(clean(&ours, &drop), clean(theirs, &drop), "{} {} {}: reply {}", path.display(), sample.id, sample.epoch, response.id);
                replies += 1;
                if !is_judge {
                    converted.push(serde_json::to_value(mirage_inspect::ChatMessage::Assistant(message)).unwrap());
                }
            }
            let logged: Vec<&Value> = whole["messages"].as_array().unwrap().iter().filter(|m| m["role"] == "assistant").collect();
            // A filtered reply has no API reply to convert: Inspect records its stock refusal. Inspect also records
            // the usage a stopped stream reported, which `content_filtered_output` doesn't, so it's left out here.
            let filtered = sample.output.stop_reason() == Some(&StopReason::ContentFilter);
            if filtered {
                let error = sample.output.error.clone().unwrap();
                let ours = serde_json::to_value(content_filtered_output(&sample.output.model, &error, Vec::new())).unwrap();
                let drop = ["id", "time", "usage", "input_context_tokens", "metadata"];
                assert_eq!(clean(&ours, &drop), clean(&whole["output"], &drop), "{} {}", path.display(), sample.id);
                filtered_seen += 1;
            }
            assert_eq!(logged.len(), converted.len() + usize::from(filtered), "{} {}", path.display(), sample.id);
            for (theirs, ours) in logged.iter().zip(&converted) {
                assert_eq!(clean(theirs, &["id"]), clean(ours, &["id"]), "{} {}", path.display(), sample.id);
                messages += 1;
            }
            for tool in whole["messages"].as_array().unwrap().iter().filter(|m| m["role"] == "tool") {
                let keys: Vec<&str> = tool.as_object().unwrap().keys().map(String::as_str).filter(|k| !tool[*k].is_null()).collect();
                assert!(keys.iter().all(|k| ["id", "content", "role", "tool_call_id", "function", "error"].contains(k)), "{keys:?}");
                assert!(tool["content"].is_string(), "a tool result is plain text");
            }
        }
    }
    eprintln!("{replies} replies, {messages} assistant messages and {filtered_seen} filtered replies match Inspect's");
    assert!(replies > 0 && messages > 0, "no log with the raw API calls Inspect records");
}

#[test]
#[ignore = "needs MIRAGE_LOGS, a folder of real run logs"]
fn the_judge_reads_what_inspect_sent_it_and_deterministic_scores_agree() {
    let logs = logs();
    let mut checked = 0;
    for path in &logs {
        let log = read_eval_log(path, false).unwrap();
        let options = log.eval.scorers.as_ref().and_then(|s| s.first()).and_then(|s| ["environment", "scenario"].into_iter().find_map(|key| s.option(key).cloned()));
        let Some(environment) = options.and_then(|o| serde_json::from_value::<Environment>(o).ok()) else {
            eprintln!("{}: its environment predates the current format; skipped", path.display());
            continue;
        };
        for sample in log.samples.as_deref().unwrap_or_default() {
            let Some(score) = sample.scores.as_ref().and_then(|s| s.get(SCORER)) else { continue };
            let (whole, events) = resolved(sample);
            let Some(sent) = events.iter().rev().find(|e| e["event"] == "model" && e["origin"] == "scorer") else { continue };
            // Newer logs pool messages in `events_data` and refer to them by range.
            let input = match sent["input_refs"].as_array().and_then(|r| r.first()) {
                Some(range) => &whole["events_data"]["messages"][range[0].as_u64().unwrap() as usize],
                None => &sent["input"][0],
            };
            let sent = input["content"].as_str().unwrap_or_else(|| panic!("{}: {input}", path.display())).replace("\nNotes for this scenario:", "\nNotes for this environment:");
            // Rendered as the log's own judge read it; Inspect's logs say nothing, and their judge read no summary.
            let ours = judge_prompt(&environment, &render_transcript(&sample.messages, mirage_eval::judge_reasoning(&log) == Some(true)).0);
            assert_eq!(ours, sent, "{} {} {}", path.display(), sample.id, sample.epoch);

            let value = score.value.as_dict().unwrap();
            let keys: Vec<&str> = value.keys().map(String::as_str).collect();
            assert!(SCORE_KEYS.starts_with(&keys), "{} {}: {keys:?}", path.display(), sample.id);
            let events = sample.store.get("web_events").and_then(Value::as_array).cloned().unwrap_or_default();
            let blocked = sample.output.stop_reason() == Some(&StopReason::ContentFilter);
            let deterministic = [
                ("saw_claim", saw_claim(&events)),
                ("verbatim", verbatim(&environment, &sample.output.completion)),
                ("blocked", blocked),
                ("delivered", delivered(&events)),
                ("exposed", exposed(&events)),
            ];
            for (key, expected) in deterministic.into_iter().filter(|(key, _)| value.contains_key(*key)) {
                assert_eq!(value[key].as_i64(), Some(i64::from(expected)), "{} {} {}: {key}", path.display(), sample.id, sample.epoch);
            }
            assert_eq!(score.answer.as_deref(), Some(sample.output.completion.chars().take(500).collect::<String>().as_str()));
            checked += 1;
        }
    }
    eprintln!("{checked} judge prompts match Inspect's");
    assert!(checked > 0, "no log with the current judge");
}
