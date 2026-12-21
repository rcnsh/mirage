//! A promoted conversation's history as a sample's first messages: its words as they were said, and each web
//! call asked again of the sample's own web through the tools its model is given, so the two webs' histories
//! differ where their pages do.

use std::collections::HashMap;
use std::sync::Arc;

use mirage_core::tools::openai::Browser;
use mirage_core::{HistoryCall, HistoryTurn, Role, World};
use mirage_inspect::{AssistantMessage, ChatMessage, UserMessage, short_uuid};
use mirage_model::{ContentBlock, Message, Provider, Response, StopReason, ToolExecutor, ToolUseBlock, tool_result};
use sha2::{Digest, Sha256};

use crate::convert::{assistant_message, tool_messages};
use crate::tools::WebTools;
use crate::turn::{Subject, TurnFailure};

/// The messages a history gave before it ended, and the `web.run` state its calls left for the sample's own.
pub struct Replayed {
    pub messages: Vec<ChatMessage>,
    pub browser: Browser,
    /// A call the tools couldn't honestly answer, which fails the sample as it would in its own turn.
    pub failed: Option<TurnFailure>,
}

/// The id of a history's `n`th call, in the form the provider's own ids take. The same on both webs and in every
/// epoch, since nothing about a web goes into it.
fn call_id(provider: &Provider, n: usize, call: &HistoryCall) -> String {
    const ALPHABET: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
    let (prefix, length) = if *provider == Provider::OpenAi { ("call_", 24) } else { ("toolu_01", 22) };
    let (kind, asked) = match call {
        HistoryCall::Search(query) => ("search", query),
        HistoryCall::Fetch(url) => ("fetch", url),
    };
    let digest = Sha256::digest(format!("{n}\n{kind}\n{asked}"));
    let tail: String = digest.iter().take(length).map(|byte| char::from(ALPHABET[usize::from(*byte) % ALPHABET.len()])).collect();
    format!("{prefix}{tail}")
}

pub fn user(text: &str) -> ChatMessage {
    ChatMessage::User(UserMessage { id: Some(short_uuid()), content: text.to_owned().into(), source: Some("input".into()), ..Default::default() })
}

pub async fn replay(history: &[HistoryTurn], subject: Subject<'_>, world: Arc<World>) -> Replayed {
    let request = subject.request(world.environment().now);
    let provider = request.speaks().clone();
    let tools = WebTools::for_request(&request, subject.profile, world, Browser::default());
    let mut messages = Vec::new();
    let mut failed = None;
    let mut asked = 0;
    'turns: for turn in history {
        if turn.role == Role::User {
            messages.push(user(&turn.text));
            continue;
        }
        if turn.calls.is_empty() {
            messages.push(ChatMessage::assistant(turn.text.clone(), None));
            continue;
        }
        let calls: Vec<ToolUseBlock> = turn
            .calls
            .iter()
            .map(|call| {
                asked += 1;
                let (name, input) = tools.asking(call);
                ToolUseBlock::new(call_id(&provider, asked, call), name, input)
            })
            .collect();
        let said = (!turn.text.trim().is_empty()).then(|| ContentBlock::text(turn.text.clone()));
        let reply = Response::new(said.into_iter().chain(calls.iter().cloned().map(ContentBlock::ToolUse)).collect(), StopReason::ToolUse);
        // Given as a turn without calls is: the history's words unstripped, and no model named, since none said
        // them in this sample.
        let assistant = AssistantMessage { model: None, ..assistant_message(&reply, &provider, false) };
        let named: HashMap<String, String> = assistant.tool_calls.iter().flatten().map(|call| (call.id.clone(), call.function.clone())).collect();
        messages.push(ChatMessage::Assistant(assistant));
        let mut results = Vec::new();
        for call in &calls {
            let result = tools.execute(call).await;
            if let Err(stop) = &result
                && stop.stops
            {
                failed = Some(TurnFailure::Web(stop.message.clone()));
                break 'turns;
            }
            results.push(tool_result(&call.id, &result));
        }
        messages.extend(tool_messages(&Message::user_blocks(results), &named, &tools.error_kinds(), &tools.read_as_text()));
    }
    Replayed { messages, browser: tools.into_browser(), failed }
}
