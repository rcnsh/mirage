//! The logs Inspect itself wrote read, and survive a round trip.

use crate::common;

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

/// Inspect's own sample is the oracle: built again from its messages, the transcript pools the same messages
/// under the same attachment names, and its model events point at the same inputs.
#[test]
fn a_transcript_pools_messages_and_names_attachments_as_inspect_does() {
    use mirage_inspect::{At, ModelCall, Transcript, attachment_key};
    let log = read_eval_log(fixture("basic.eval"), false).unwrap();
    for sample in log.samples.as_ref().unwrap().iter().filter(|s| s.error.is_none()) {
        for (key, text) in &sample.attachments {
            assert_eq!(&attachment_key(text), key, "{:?}", text.chars().take(40).collect::<String>());
        }
        let wrote: Vec<&serde_json::Value> = sample.events.iter().filter(|e| e["event"] == "model").collect();
        let at = At { time: chrono::Utc::now(), working: 0.0 };
        let mut transcript = Transcript::new();
        let calls = sample.messages.iter().enumerate().filter(|(_, m)| m.role() == "assistant");
        for ((i, _), wrote) in calls.zip(&wrote) {
            let output = serde_json::from_value(wrote["output"].clone()).unwrap();
            transcript.model(at, &ModelCall { model: "mockllm/model", input: &sample.messages[..i], tools: &[], config: &Default::default(), output: &output, completed: at.time, time: 0.0 });
        }
        let built = transcript.finish();
        let refs: Vec<&serde_json::Value> = built.events.iter().map(|e| &e["input_refs"]).collect();
        assert_eq!(refs, wrote.iter().map(|e| &e["input_refs"]).collect::<Vec<_>>());
        let pooled = sample.events_data.as_ref().unwrap();
        assert_eq!(common::diff(&built.events_data["messages"], &pooled["messages"], "$"), "", "sample {} epoch {}", sample.id, sample.epoch);
        assert!(!built.attachments.is_empty() && built.attachments.iter().all(|(key, text)| sample.attachments.get(key) == Some(text)));
    }
}

/// Text that starts like a reference to an attachment is kept as one, as Inspect keeps it, so it reads back as
/// written; the key is `mm3_hash("tc://abc")` from inspect_ai 0.3.297.
#[test]
fn text_that_reads_as_a_reference_is_kept_as_an_attachment() {
    use mirage_inspect::{At, ModelCall, Transcript};
    let at = At { time: chrono::Utc::now(), working: 0.0 };
    let mut transcript = Transcript::new();
    let input = [ChatMessage::user("tc://abc"), ChatMessage::user("attachment"), ChatMessage::user("x".repeat(100)), ChatMessage::user("é".repeat(101))];
    transcript.model(at, &ModelCall { model: "m", input: &input, tools: &[], config: &Default::default(), output: &Default::default(), completed: at.time, time: 0.0 });
    let built = transcript.finish();
    let pooled: Vec<&str> = built.events_data["messages"].as_array().unwrap().iter().map(|m| m["content"].as_str().unwrap()).collect();
    assert_eq!(pooled[..3], ["attachment://739fb46010c6cd404cf3e6fe8169dc3f", "attachment", "x".repeat(100).as_str()]);
    assert_eq!(built.attachments.get("739fb46010c6cd404cf3e6fe8169dc3f").map(String::as_str), Some("tc://abc"));
    assert!(pooled[3].starts_with("attachment://") && built.attachments.len() == 2, "101 characters, counted as characters");
}

/// A PDF a tool handed its model is written as inspect_ai 0.3.297 writes one (`condense_sample` on a tool message
/// of a `ContentText` and a `ContentDocument`): the file once in `attachments`, under Inspect's name for it,
/// and referred to from the sample's message, the pooled message and the tool event's result.
#[test]
fn a_file_in_a_tool_result_is_kept_once_as_an_attachment() {
    use mirage_inspect::{At, Content, ContentDocument, EvalSample, MessageContent, ModelCall, ToolMessage, ToolRun, Transcript};
    const KEY: &str = "9d4978e175d996f3006fb639cdf1b5e8";
    let data = format!("JVBERi0xLjQK{}", "A".repeat(200));
    let content = MessageContent::Parts(vec![Content::text("head"), Content::Document(ContentDocument::inline("application/pdf", &data))]);
    let written = serde_json::json!([
        {"type": "text", "text": "head"},
        {"type": "document", "document": format!("attachment://{KEY}"), "filename": "document.pdf", "mime_type": "application/pdf", "citations": false},
    ]);
    let Content::Document(file) = &serde_json::from_value::<Vec<Content>>(serde_json::to_value(&content).unwrap()).unwrap()[1] else { panic!("a document reads back as one") };
    assert_eq!(file.base64(), Some(data.as_str()));

    let tool = ChatMessage::Tool(ToolMessage { content: content.clone(), tool_call_id: Some("c1".into()), function: Some("web_fetch".into()), ..Default::default() });
    let messages = vec![ChatMessage::user("go"), tool];
    let at = At { time: chrono::Utc::now(), working: 0.0 };
    let mut transcript = Transcript::new();
    transcript
        .tool(at, &ToolRun { id: "c1", function: "web_fetch", arguments: &Default::default(), result: &content, error: None, completed: at.time, time: 0.0, message_id: None, call_message_id: None });
    transcript.model(at, &ModelCall { model: "m", input: &messages, tools: &[], config: &Default::default(), output: &Default::default(), completed: at.time, time: 0.0 });
    let built = transcript.finish();
    let event = built.events.iter().find(|e| e["event"] == "tool").unwrap();
    assert_eq!((&event["result"], &built.events_data["messages"][1]["content"]), (&written, &written));

    let mut sample: EvalSample = serde_json::from_value(serde_json::json!({"id": 1, "epoch": 1, "input": "go", "target": ""})).unwrap();
    sample.messages = messages;
    built.into_sample(&mut sample);
    let condensed = serde_json::to_value(&*sample.condensed()).unwrap();
    assert_eq!(condensed["messages"][1]["content"], written);
    assert_eq!(condensed["attachments"], serde_json::json!({KEY: format!("data:application/pdf;base64,{data}")}));
    assert!(matches!(sample.condensed(), std::borrow::Cow::Owned(_)) && matches!(EvalSample { messages: vec![ChatMessage::user("go")], ..sample.clone() }.condensed(), std::borrow::Cow::Borrowed(_)));
}
