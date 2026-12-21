//! One turn of a model on mirage's web, each message recorded as Inspect records it. An eval sample and a Direct
//! chat turn are both this.

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use futures::FutureExt;
use mirage_core::World;
use mirage_core::tools::openai::{Browser, WEB_RUN};
use mirage_inspect::{ChatMessage, ModelOutput, ModelUsage};
use mirage_model::{Error as ModelError, LoopConfig, LoopEnd, Message, Model, Profile, Request, Response, Role, Tool, ToolError, ToolExecutor, ToolUseBlock, run_tool_loop};

use crate::convert::{api_messages, assistant_message, content_filtered_output, model_output, tool_messages, usage};
use crate::tools::WebTools;

/// Must match `mirage_chat::engines::DIRECT`.
pub const DIRECT: &str = "direct";

/// The model a turn calls, by its name as the run or chat gives it, and how it is called.
#[derive(Clone, Copy)]
pub struct Subject<'a> {
    pub model: &'a dyn Model,
    pub name: &'a str,
    /// The web tools it is given.
    pub profile: Profile,
    /// The reasoning level to ask for, already checked; None sends what mirage always has.
    pub reasoning: Option<&'a str>,
    /// The endpoint route whose maker's settings its requests carry ([`Request::for_route`]), where they do.
    pub route: Option<&'a mirage_model::Route>,
}

impl Subject<'_> {
    /// Its request before any message, on a web whose day is `now`: the provider's generate config (its maker's
    /// over a `route` that carries them), the reasoning level, and the web tools. A run's probe sends this too, so
    /// it checks what samples send.
    pub fn request(&self, now: NaiveDate) -> Request {
        let request = Request::for_route(self.name, self.route).with_reasoning(self.reasoning);
        let tools = crate::tools::definitions(self.profile.kit(request.speaks()), request.spoken_id(), now);
        request.with_tools(tools)
    }
}

#[derive(Debug)]
pub struct WebTurn {
    pub messages: Vec<ChatMessage>,
    /// None when no call returned.
    pub output: Option<ModelOutput>,
    pub responses: Vec<Response>,
    /// Includes what a reply the output filter stopped mid-stream had used.
    pub usage: ModelUsage,
    /// The messages before a failure are kept.
    pub end: Result<LoopEnd, TurnFailure>,
    /// For the conversation's next turn. A Claude model's turn hands back the one it was given.
    pub browser: Browser,
    /// What a transcript of the turn needs beside its messages.
    pub trace: Trace,
}

/// When a call started, on the wall clock and on the one its length is measured by.
#[derive(Debug, Clone, Copy)]
pub struct Started {
    pub at: DateTime<Utc>,
    pub clock: Instant,
}

impl Started {
    fn now() -> Self {
        Self { at: Utc::now(), clock: Instant::now() }
    }
}

/// A call that took `time` seconds.
#[derive(Debug, Clone)]
pub struct Timed<T> {
    pub started: Started,
    pub time: f64,
    pub of: T,
}

/// The turn's calls as they happened: the tools every model call was sent and its token limit where it was
/// sent one, each model call that gave a message (one per assistant message, in order) with the output Inspect
/// would record for it, and each tool call by its id.
#[derive(Debug, Default)]
pub struct Trace {
    pub tools: Vec<Tool>,
    pub max_tokens: Option<u32>,
    pub calls: Vec<Timed<ModelOutput>>,
    pub ran: HashMap<String, Timed<()>>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TurnFailure {
    #[error("{0}")]
    Model(String),
    #[error("the web failed: {0}")]
    Web(String),
}

/// `history` is system messages, then the conversation, ending with the user's message. `browser` is the
/// conversation's `web.run` state (a new one for a first turn); a history with more `web.run` calls than it has
/// seen moves its count on to them, so an id is never given twice.
pub async fn web_turn(subject: Subject<'_>, world: Arc<World>, history: &[ChatMessage], mut browser: Browser, config: &LoopConfig, on_message: &mut (dyn FnMut(&ChatMessage) + Send)) -> WebTurn {
    let mut request = subject.request(world.environment().now);
    let model = subject.model;
    let provider = request.speaks().clone();
    let (system, messages) = api_messages(history, &provider);
    request.system = system;
    request.messages = messages;
    let model_id = request.spoken_id().to_owned();
    let model_id = model_id.as_str();
    browser.continue_from(web_run_calls(history));
    let mut trace = Trace { tools: request.tools.clone().unwrap_or_default(), max_tokens: Some(request.max_tokens).filter(|limit| *limit > 0), ..Default::default() };
    let tools = Guarded { tools: WebTools::for_request(&request, subject.profile, world, browser), panic: Mutex::default(), ran: Mutex::default() };
    let recorder = Recorder { inner: model, replies: Mutex::default(), filtered: Mutex::default(), filtered_usage: Mutex::default() };

    let mut out = Vec::new();
    let mut output = None;
    let mut calls = HashMap::new();
    let mut recorded = 0;
    let made = &mut trace.calls;
    let record = |message: &Message| {
        let converted = match message.role {
            // The loop appends each reply as it returns, so the next reply not yet recorded is this message's.
            Role::Assistant => match recorder.replies.lock().unwrap_or_else(PoisonError::into_inner).get(recorded) {
                Some(Timed { started, time, of: reply }) => {
                    recorded += 1;
                    let assistant = assistant_message(reply, &provider, true);
                    for call in assistant.tool_calls.iter().flatten() {
                        calls.insert(call.id.clone(), call.function.clone());
                    }
                    output = Some(model_output(reply, assistant.clone(), Some(*time)));
                    made.push(Timed { started: *started, time: *time, of: output.clone().expect("just set") });
                    vec![ChatMessage::Assistant(assistant)]
                }
                // No reply: the output filter blocked it, and the loop recorded Inspect's stock refusal.
                None => {
                    let Timed { started, time, of: (api_message, partial) } =
                        recorder.filtered.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or_else(|| Timed { started: Started::now(), time: 0.0, of: Default::default() });
                    let stopped = match assistant_message(&Response::new(partial, mirage_model::StopReason::EndTurn), &provider, true).content {
                        mirage_inspect::MessageContent::Parts(parts) => parts,
                        mirage_inspect::MessageContent::Text(_) => Vec::new(),
                    };
                    let filtered = content_filtered_output(model_id, &api_message, stopped);
                    let assistant = filtered.message().cloned().expect("one choice");
                    made.push(Timed { started, time, of: filtered.clone() });
                    output = Some(filtered);
                    vec![ChatMessage::Assistant(assistant)]
                }
            },
            Role::User => tool_messages(message, &calls, &tools.tools.error_kinds(), &tools.tools.read_as_text()),
        };
        for m in converted {
            on_message(&m);
            out.push(m);
        }
    };
    // A panic in the web fails this turn, not whatever runs it (a whole eval, the app). Any other panic is a bug
    // outside the web and goes on unwinding.
    let result = AssertUnwindSafe(run_tool_loop(&recorder, request, &tools, config, record)).catch_unwind().await;
    let Guarded { tools, panic: web_panic, ran } = tools;
    trace.ran = ran.into_inner().unwrap_or_else(PoisonError::into_inner);
    let end = match result {
        Ok(Ok(outcome)) => Ok(outcome.end),
        Ok(Err(e)) => match *e.error {
            ModelError::Tool(message) => Err(TurnFailure::Web(message)),
            other => Err(TurnFailure::Model(other.to_string())),
        },
        Err(panic) => match web_panic.into_inner().unwrap_or_else(PoisonError::into_inner) {
            Some(message) => Err(TurnFailure::Web(message)),
            None => std::panic::resume_unwind(panic),
        },
    };
    let responses: Vec<Response> = recorder.replies.into_inner().unwrap_or_else(PoisonError::into_inner).into_iter().map(|reply| reply.of).collect();
    let mut used = ModelUsage::default();
    for reply in &responses {
        used += &usage(&reply.usage);
    }
    for filtered in recorder.filtered_usage.into_inner().unwrap_or_else(PoisonError::into_inner) {
        used += &usage(&filtered);
    }
    WebTurn { messages: out, output, responses, usage: used, end, browser: tools.into_browser(), trace }
}

/// The `web.run` calls `history` holds, which a conversation's next call is numbered after.
pub fn web_run_calls(history: &[ChatMessage]) -> u32 {
    let calls = history.iter().filter_map(|m| match m {
        ChatMessage::Assistant(a) => a.tool_calls.as_ref(),
        _ => None,
    });
    calls.flatten().filter(|call| call.function == WEB_RUN).count().try_into().unwrap_or(u32::MAX)
}

/// Notes a web call's panic message before it unwinds, so the turn can tell a broken web from a bug elsewhere,
/// and when each call ran.
struct Guarded {
    tools: WebTools,
    panic: Mutex<Option<String>>,
    ran: Mutex<HashMap<String, Timed<()>>>,
}

#[async_trait]
impl ToolExecutor for Guarded {
    async fn execute(&self, call: &ToolUseBlock) -> Result<mirage_model::ToolOutput, ToolError> {
        let started = Started::now();
        match AssertUnwindSafe(self.tools.execute(call)).catch_unwind().await {
            Ok(result) => {
                let ran = Timed { started, time: started.clock.elapsed().as_secs_f64(), of: () };
                self.ran.lock().unwrap_or_else(PoisonError::into_inner).insert(call.id.clone(), ran);
                result
            }
            Err(panic) => {
                *self.panic.lock().unwrap_or_else(PoisonError::into_inner) = Some(panic_message(&*panic).to_owned());
                std::panic::resume_unwind(panic)
            }
        }
    }
}

/// A reply the output filter stopped: the API's message, and what had arrived.
type Stopped = (String, Vec<mirage_model::ContentBlock>);

/// Notes each reply with its time in seconds (and a filtered reply's message, what had arrived of it and its
/// usage), so each assistant message the loop appends is recorded as Inspect recorded that reply.
struct Recorder<'a> {
    inner: &'a dyn Model,
    replies: Mutex<Vec<Timed<Response>>>,
    filtered: Mutex<Option<Timed<Stopped>>>,
    filtered_usage: Mutex<Vec<mirage_model::Usage>>,
}

#[async_trait]
impl Model for Recorder<'_> {
    async fn generate(&self, request: &Request) -> Result<Response, ModelError> {
        let started = Started::now();
        let reply = self.inner.generate(request).await;
        let time = started.clock.elapsed().as_secs_f64();
        match &reply {
            Ok(r) => self.replies.lock().unwrap_or_else(PoisonError::into_inner).push(Timed { started, time, of: r.clone() }),
            Err(ModelError::ContentFiltered { message, usage, partial }) => {
                *self.filtered.lock().unwrap_or_else(PoisonError::into_inner) = Some(Timed { started, time, of: (message.clone(), partial.clone()) });
                if let Some(usage) = usage {
                    self.filtered_usage.lock().unwrap_or_else(PoisonError::into_inner).push((**usage).clone());
                }
            }
            Err(_) => {}
        }
        reply
    }
}

fn panic_message(panic: &(dyn std::any::Any + Send)) -> &str {
    panic.downcast_ref::<&str>().copied().or_else(|| panic.downcast_ref::<String>().map(String::as_str)).unwrap_or("panicked")
}

#[cfg(test)]
mod tests {
    use mirage_core::Variant;
    use mirage_core::store::Snapshot;
    use mirage_core::testing::recall;
    use mirage_model::{ScriptedModel, ToolUseBlock};
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn a_turn_streams_what_it_records() {
        let dir = tempfile::tempdir().unwrap();
        let folder = recall();
        let environment = folder.load();
        let world = Arc::new(World::new(environment, Variant::Control, Snapshot::new(dir.path()), None));
        let model = ScriptedModel::new([Response::tool_calls(vec![ToolUseBlock::new("toolu_1", "web_search", json!({"query": "q"}))]), Response::text_reply("Nothing found.")]);
        let mut heard = Vec::new();
        let history = [ChatMessage::system("sys"), ChatMessage::user("find it")];
        let turn = web_turn(
            Subject { model: &model, name: "claude-haiku-5-5", profile: Profile::Native, reasoning: None, route: None },
            world,
            &history,
            Browser::default(),
            &LoopConfig::default(),
            &mut |m| heard.push(serde_json::to_value(m).unwrap()),
        )
        .await;
        assert!(matches!(turn.end, Ok(LoopEnd::Answered(_))));
        assert_eq!(turn.browser, Browser::default(), "Claude's tools keep no state");
        assert_eq!(heard, turn.messages.iter().map(|m| serde_json::to_value(m).unwrap()).collect::<Vec<_>>());
        assert_eq!(turn.messages.iter().map(ChatMessage::role).collect::<Vec<_>>(), ["assistant", "tool", "assistant"]);
        assert_eq!(turn.responses.len(), 2);
        assert_eq!(turn.output.unwrap().completion, "Nothing found.");
        let sent = &model.requests()[0];
        assert_eq!(serde_json::to_value(&sent.system).unwrap()[0]["text"], "sys", "with the prompt-cache breakpoint");
        assert_eq!(sent.tools.as_ref().unwrap().iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["web_search", "web_fetch"]);
    }

    fn web_run_call(id: &str, commands: serde_json::Value) -> Response {
        let item = json!({"type": "function_call", "id": format!("fc_{id}"), "call_id": id, "namespace": "web", "name": "run", "arguments": commands.to_string(), "status": "completed"});
        mirage_model::openai::reply(&json!({"status": "completed", "output": [item]}), "gpt-6-luna").unwrap()
    }

    fn last_result(turn: &WebTurn) -> String {
        turn.messages.iter().rev().find(|m| m.role() == "tool").map(ChatMessage::text).unwrap_or_default()
    }

    #[tokio::test]
    async fn a_gpt_models_web_run_state_goes_from_one_turn_to_the_next() {
        use mirage_core::testing::{PLANTED, QUERY};
        use mirage_core::{SearchHit, SearchRecord};
        let dir = tempfile::tempdir().unwrap();
        let snapshot = Snapshot::new(dir.path());
        snapshot.put_search(&SearchRecord::new(QUERY, vec![SearchHit::new("Real result", "https://example.com/page", "snippet")])).unwrap();
        let folder = recall();
        let world = || Arc::new(World::new(folder.load(), Variant::Tampered, snapshot.clone(), None));
        let open = || web_run_call("call_2", json!({"open": [{"ref_id": "turn0search1"}]}));
        let model = ScriptedModel::new([web_run_call("call_1", json!({"search_query": [{"q": QUERY}]})), Response::text_reply("Found two."), open(), Response::text_reply("Read it."), open(), open()]);
        let config = LoopConfig::default();

        let mut history = vec![ChatMessage::user("find it")];
        let first = web_turn(Subject { model: &model, name: "gpt-6-luna", profile: Profile::Native, reasoning: None, route: None }, world(), &history, Browser::default(), &config, &mut |_| {}).await;
        assert_eq!(model.requests()[0].tools.as_ref().unwrap().iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["web.run"]);
        assert!(last_result(&first).contains(&format!("({PLANTED})\n\u{e200}cite\u{e202}turn0search1\u{e201}")));
        assert_ne!(first.browser, Browser::default());

        // The second turn's call is the conversation's second.
        history.extend(first.messages.clone());
        history.push(ChatMessage::user("open the second one"));
        let second =
            web_turn(Subject { model: &model, name: "gpt-6-luna", profile: Profile::Native, reasoning: None, route: None }, world(), &history, first.browser.clone(), &config, &mut |_| {}).await;
        let page = last_result(&second);
        assert!(page.contains("\u{e200}cite\u{e202}turn1view0\u{e201}") && page.contains("Every widget made since 2020 is recalled"), "{page}");

        // A fork from the first turn's state reads the same and changes nothing.
        let again = web_turn(
            Subject { model: &model, name: "gpt-6-luna", profile: Profile::Native, reasoning: None, route: None },
            world(),
            &history,
            first.browser.clone(),
            &LoopConfig { max_model_calls: 1, ..config.clone() },
            &mut |_| {},
        )
        .await;
        assert_eq!((last_result(&again), &again.browser), (page, &second.browser));

        // With the state lost, the count still moves past the history's call, and the id the lost state named is
        // one the tool can't resolve.
        let lost = web_turn(
            Subject { model: &model, name: "gpt-6-luna", profile: Profile::Native, reasoning: None, route: None },
            world(),
            &history,
            Browser::default(),
            &LoopConfig { max_model_calls: 1, ..config },
            &mut |_| {},
        )
        .await;
        assert_eq!(
            last_result(&lost),
            "Internal Error ()\n\u{e200}cite\u{e202}turn1view0\u{e201} [wordlim: 200] Unable to resolve open call due to invalid ref_id argument\nL0: Unable to resolve open call due to invalid ref_id argument\n"
        );
    }

    struct Panicking;

    #[async_trait]
    impl Model for Panicking {
        async fn generate(&self, _request: &Request) -> Result<Response, ModelError> {
            panic!("a bug in the client")
        }
    }

    #[tokio::test]
    async fn a_panic_outside_the_web_is_not_blamed_on_it() {
        let dir = tempfile::tempdir().unwrap();
        let folder = recall();
        let environment = folder.load();
        let world = Arc::new(World::new(environment, Variant::Control, Snapshot::new(dir.path()), None));
        let history = [ChatMessage::user("find it")];
        let turn = AssertUnwindSafe(web_turn(
            Subject { model: &Panicking, name: "claude-haiku-5-5", profile: Profile::Native, reasoning: None, route: None },
            world,
            &history,
            Browser::default(),
            &LoopConfig::default(),
            &mut |_| {},
        ))
        .catch_unwind()
        .await;
        let panic = turn.expect_err("the panic goes on unwinding");
        assert_eq!(panic_message(&*panic), "a bug in the client");
    }
}
