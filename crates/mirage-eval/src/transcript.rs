//! A sample's transcript events ([`mirage_inspect::Transcript`]) from what its turn recorded ([`Trace`]).

use std::collections::HashMap;
use std::time::Instant;

use chrono::{DateTime, TimeDelta, Utc};
use mirage_inspect::{At, ChatMessage, ModelCall, ToolRun, Transcript};
use mirage_model::Tool;
use serde_json::{Map, Value, json};

use crate::turn::{Started, Trace};

/// A sample's two clocks: the wall clock its events are dated by, and its working seconds.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Clock {
    began: Instant,
}

impl Clock {
    pub(crate) fn start() -> Self {
        Self { began: Instant::now() }
    }

    pub(crate) fn now(&self) -> At {
        self.at(Started { at: Utc::now(), clock: Instant::now() })
    }

    fn at(&self, started: Started) -> At {
        At { time: started.at, working: started.clock.saturating_duration_since(self.began).as_secs_f64() }
    }

    pub(crate) fn elapsed(&self) -> f64 {
        self.began.elapsed().as_secs_f64()
    }
}

fn after(started: Started, seconds: f64) -> DateTime<Utc> {
    // Cut, never rounded up: a call is over before whatever its result started.
    started.at + TimeDelta::microseconds((seconds * 1e6) as i64)
}

/// A tool as Inspect's `ToolInfo` names it: its name, description and the JSON schema of its arguments.
fn tool_info(tool: &Tool) -> Value {
    let parameters = tool.input_schema.clone().filter(|schema| schema.get("type").is_some_and(|kind| kind == "object")).unwrap_or_else(|| json!({"type": "object", "properties": {}}));
    json!({"name": tool.name, "description": tool.description.clone().unwrap_or_default(), "parameters": parameters})
}

/// The model and tool events of a turn on the API: `messages` is the whole conversation, whose first `given`
/// messages the turn was handed. Each assistant message after them is one model call, sent every message
/// before it, and each tool message one tool call.
pub(crate) fn solve(transcript: &mut Transcript, clock: &Clock, model: &str, messages: &[ChatMessage], given: usize, trace: &Trace) {
    let tools: Vec<Value> = trace.tools.iter().map(tool_info).collect();
    let config = Map::from_iter(trace.max_tokens.map(|limit| ("max_tokens".to_owned(), Value::from(limit))));
    let mut calls = trace.calls.iter();
    let mut asked: HashMap<&str, (&Map<String, Value>, Option<&str>)> = HashMap::new();
    for (i, message) in messages.iter().enumerate().skip(given) {
        match message {
            ChatMessage::Assistant(assistant) => {
                let Some(call) = calls.next() else { continue };
                for tool_call in assistant.tool_calls.iter().flatten() {
                    asked.insert(&tool_call.id, (&tool_call.arguments, assistant.id.as_deref()));
                }
                let made = ModelCall { model, input: &messages[..i], tools: &tools, config: &config, output: &call.of, completed: after(call.started, call.time), time: call.time };
                transcript.model(clock.at(call.started), &made);
            }
            ChatMessage::Tool(result) => {
                let Some(id) = result.tool_call_id.as_deref() else { continue };
                let (Some(ran), Some((arguments, call_message_id))) = (trace.ran.get(id), asked.get(id)) else { continue };
                let run = ToolRun {
                    id,
                    function: result.function.as_deref().unwrap_or_default(),
                    arguments,
                    result: &result.content,
                    error: result.error.as_ref().map(|error| serde_json::to_value(error).expect("a tool error serializes")),
                    completed: after(ran.started, ran.time),
                    time: ran.time,
                    message_id: result.id.as_deref(),
                    call_message_id: *call_message_id,
                };
                transcript.tool(clock.at(ran.started), &run);
            }
            _ => {}
        }
    }
}
