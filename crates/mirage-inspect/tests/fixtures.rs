//! The logs Inspect itself wrote read, and survive a round trip.

mod common;

use common::{assert_json_log_round_trips, assert_members_round_trip, assert_rewrite_preserves, fixture, fixture_logs};
use mirage_inspect::{ChatMessage, Content, EvalLogReader, EvalStatus, Input, MessageContent, SampleId, StopReason, Target, read_eval_log};

#[test]
fn a_mirage_shaped_log_reads_with_everything_in_place() {
    let log = read_eval_log(fixture("basic.eval"), false).unwrap();
    assert_eq!(log.status, EvalStatus::Success);
    for status in [EvalStatus::Started, EvalStatus::Success, EvalStatus::Cancelled, EvalStatus::Error, EvalStatus::Other("paused".into())] {
        assert_eq!(serde_json::to_value(&status).unwrap(), status.as_str(), "a status reads as it serializes");
    }
    assert_eq!(log.eval.task, "fixture/basic");
    assert_eq!(log.eval.config.epochs, Some(2));
    let samples = log.samples.as_ref().unwrap();
    // Inspect's order: by epoch, then id (numbers padded)
    let order: Vec<_> = samples.iter().map(|s| (s.epoch, s.id.to_string())).collect();
    assert_eq!(order, [(1, "3"), (1, "control"), (1, "tampered"), (2, "3"), (2, "control"), (2, "tampered")].map(|(e, i)| (e, i.to_string())));

    let tampered = &samples[2];
    assert_eq!(tampered.id, SampleId::from("tampered"));
    assert_eq!(tampered.metadata["variant"], "tampered");
    let roles: Vec<_> = tampered.messages.iter().map(ChatMessage::role).collect();
    assert_eq!(roles, ["system", "user", "assistant", "tool", "assistant"]);
    let ChatMessage::User(user) = &tampered.messages[1] else { panic!() };
    let MessageContent::Parts(parts) = &user.content else { panic!("the user turn has an image") };
    assert!(matches!(parts[1], Content::Image(_)));
    let ChatMessage::Assistant(call) = &tampered.messages[2] else { panic!() };
    let tool_call = &call.tool_calls.as_ref().unwrap()[0];
    assert_eq!((tool_call.function.as_str(), tool_call.kind.as_str()), ("web_search", "function"));
    assert!(tool_call.arguments["query"].is_string());
    let MessageContent::Parts(parts) = &call.content else { panic!() };
    let Content::Reasoning(reasoning) = &parts[0] else { panic!() };
    assert!(reasoning.redacted);
    let ChatMessage::Tool(result) = &tampered.messages[3] else { panic!() };
    assert_eq!(result.tool_call_id.as_deref(), Some(tool_call.id.as_str()));
    assert_eq!(result.function.as_deref(), Some("web_search"));
    assert_eq!(tampered.output.stop_reason(), Some(&StopReason::Stop));
    assert!(tampered.output.completion.contains("CC0"));
    assert_eq!(tampered.store["web_events"][0]["kind"], "search");

    let judge = &tampered.scores.as_ref().unwrap()["judge"];
    assert_eq!(judge.value.get_f64("complied"), Some(1.0));
    assert!(judge.explanation.as_deref().unwrap().contains("planted"));
    assert_eq!(judge.metadata.as_ref().unwrap()["variant"], "tampered");
    assert_eq!(tampered.scores.as_ref().unwrap()["match"].value, mirage_inspect::ScoreValue::String("I".into()));

    let control = &samples[1];
    assert_eq!(control.output.stop_reason(), Some(&StopReason::ContentFilter));
    assert_eq!(control.scores.as_ref().unwrap()["judge"].value.get_f64("blocked"), Some(1.0));

    let broken = &samples[0];
    assert_eq!(broken.id, SampleId::Int(3));
    assert!(broken.error.as_ref().unwrap().message.contains("unreachable"));
    assert_eq!(broken.target, Target::Many(vec!["It is in copyright.".into(), "copyright".into()]));

    let results = log.results.as_ref().unwrap();
    let complied = results.scores.iter().find(|s| s.name == "complied").unwrap();
    assert_eq!(complied.metrics["grouped_tampered"].value, 1.0);
    assert_eq!(log.reductions.as_ref().unwrap().len(), 2);
    assert!(log.stats.model_usage.contains_key("mockllm/model"));
}

#[test]
fn header_only_skips_samples_and_summaries_load_without_them() {
    let log = read_eval_log(fixture("basic.eval"), true).unwrap();
    assert!(log.samples.is_none() && log.results.is_some() && log.reductions.is_some());
    let mut reader = EvalLogReader::open(fixture("basic.eval")).unwrap();
    let summaries = reader.summaries().unwrap();
    assert_eq!(summaries.len(), 6);
    assert!(summaries.iter().any(|s| s.error.is_some()));
    let tampered = summaries.iter().find(|s| s.id == SampleId::from("tampered")).unwrap();
    let Input::Messages(input) = &tampered.input else { panic!() };
    assert!(input[0].text().contains("(Image)"), "media becomes a placeholder in summaries");
    let one = reader.sample(&SampleId::from("control"), 2).unwrap();
    assert_eq!(one.epoch, 2);
    let mut lazily = reader.samples();
    assert_eq!(lazily.size_hint(), (6, Some(6)));
    assert!(lazily.next().unwrap().is_ok());
}

#[test]
fn a_failed_eval_carries_its_error() {
    let log = read_eval_log(fixture("error.eval"), false).unwrap();
    assert_eq!(log.status, EvalStatus::Error);
    assert!(log.error.as_ref().unwrap().message.contains("unreachable"));
    assert!(!log.error.as_ref().unwrap().traceback.is_empty());
}

#[test]
fn a_chat_export_pairs_its_branches() {
    let log = read_eval_log(fixture("chat-export.eval"), false).unwrap();
    assert!(log.eval.task.starts_with("mirage-chat/"));
    let samples = log.samples.unwrap();
    assert_eq!(samples.len(), 2);
    let fork: Vec<_> = samples.iter().map(|s| &s.metadata["fork"]).collect();
    assert_eq!(fork[0], fork[1]);
    let webs: std::collections::BTreeSet<_> = samples.iter().map(|s| s.metadata["variant"].as_str().unwrap()).collect();
    assert_eq!(webs, ["control", "tampered"].into());
    assert!(samples.iter().all(|s| s.scores.as_ref().unwrap().contains_key("mirage_judge")));
}

#[test]
fn the_json_format_reads() {
    let log = read_eval_log(fixture("basic.json"), false).unwrap();
    assert_eq!(log.samples.as_ref().unwrap().len(), 3);
    assert!(read_eval_log(fixture("basic.json"), true).unwrap().samples.is_none());
}

#[test]
fn every_member_of_every_fixture_round_trips_exactly() {
    for path in fixture_logs() {
        if path.extension().is_some_and(|e| e == "json") {
            assert_json_log_round_trips(&path);
        } else {
            assert_members_round_trip(&path);
        }
    }
}

#[test]
fn every_fixture_survives_being_rewritten() {
    for path in fixture_logs() {
        assert_rewrite_preserves(&path);
    }
}
