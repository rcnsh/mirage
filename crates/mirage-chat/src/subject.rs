//! A client as the model under test: `mirage run` (and the app's Run sheet) answering each sample with one turn of
//! Claude Code or Codex, on the client's own sign-in, so a run needs no API key.
//!
//! [`EngineSubject`] is a chat engine ([`ClaudeCodeEngine`](crate::ClaudeCodeEngine),
//! [`CodexEngine`](crate::CodexEngine)) as `mirage_eval`'s [`ClientSubject`]: a sample is the first turn of a chat
//! that has one turn, on the sample's web, so it reads exactly what a chat's first turn of that client reads, and
//! its messages are recorded as the chat engine records them. The engine lends the sample's web to the turn's
//! connection on the gateway for as long as the turn runs.
//!
//! [`choose`] settles which engine a model under test goes through, once, when the run starts: the one named, or
//! under Automatic the API where the model's provider has credentials, else the client that runs that provider's
//! models, where it says it is signed in. It asks a machine the questions the judge's choice asks
//! ([`Machine`]), so the app and the command line answer them as they do for the judge.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use mirage_eval::judges::{JudgeEngine, JudgeWith, subject_engines};
use mirage_eval::{ClientAnswer, ClientSubject, ClientTurn};
use mirage_inspect::ChatMessage;
use serde_json::Map;

use crate::engines::{Engine, TurnContext};
use crate::harness::SignIn;
use crate::judge::{JudgeClient, Machine};

/// A chat engine that answers samples.
pub struct EngineSubject {
    engine: Arc<dyn Engine>,
    kind: JudgeEngine,
}

impl EngineSubject {
    /// `engine`, which is the client `kind` names, as a run's subject.
    pub fn new(engine: Arc<dyn Engine>, kind: JudgeEngine) -> Self {
        EngineSubject { engine, kind }
    }
}

#[async_trait]
impl ClientSubject for EngineSubject {
    fn engine(&self) -> JudgeEngine {
        self.kind
    }

    fn check_model(&self, model: &str) -> Option<String> {
        self.engine.check_model(model)
    }

    async fn answer(&self, turn: ClientTurn) -> ClientAnswer {
        // The sample's own conversation, after its system message: the prompt alone, so the engine reads it as a
        // chat's first turn. The run refuses a promoted conversation, whose history a client can't be given.
        let unseen: Vec<ChatMessage> = turn.messages.iter().filter(|m| !matches!(m, ChatMessage::System(_))).cloned().collect();
        let ctx = TurnContext {
            // The connection the client runs as is `chat-<chat>-<node>`: the turn's id names it.
            chat_id: turn.id,
            node_id: "sample".to_owned(),
            environment: turn.environment.display().to_string(),
            model: turn.model,
            system: turn.system,
            history: turn.messages,
            world: turn.world,
            meta: Map::new(),
            unseen,
        };
        // Each message as it is added, so a turn that fails keeps what it said before.
        let heard = Mutex::new(Vec::new());
        let on_message = |m: ChatMessage| heard.lock().unwrap_or_else(|e| e.into_inner()).push(m);
        let result = self.engine.turn(ctx, &on_message).await;
        let heard = heard.into_inner().unwrap_or_else(|e| e.into_inner());
        match result {
            Ok(turn) => ClientAnswer { messages: turn.messages, end: Ok(turn.stop_reason), meta: turn.meta },
            Err(e) => ClientAnswer { messages: heard, end: Err(e.to_string()), meta: Map::new() },
        }
    }
}

/// The engine `model` (any form `mirage_model::names` takes) runs through under `with` on `machine`: each
/// engine [`subject_engines`] gives, in order, asked only once the ones before it can't run the model, so a
/// machine with a key for the model's provider starts no client. `Err` says why nothing can run it, in words that
/// say what to do about it.
pub async fn choose(with: JudgeWith, model: &str, machine: &dyn Machine) -> Result<JudgeEngine, String> {
    let mut whys = Vec::new();
    for engine in subject_engines(with, model)? {
        let able = match JudgeClient::of(engine) {
            None => machine.api(model),
            Some(client) => match machine.sign_in(client).await {
                Ok(SignIn::In { .. }) => Ok(()),
                Ok(SignIn::Out) => Err(format!("{} isn't signed in: run `{}` in a terminal", client.label(), client.sign_in_command())),
                Err(why) => Err(format!("{} can't run it: {why}", client.label())),
            },
        };
        match able {
            Ok(()) => return Ok(engine),
            Err(why) => whys.push(why),
        }
    }
    Err(match (with.engine(), whys.as_slice()) {
        (Some(_), [why]) => why.clone(),
        _ => format!("nothing can run {model}: {}", whys.join("; ")),
    })
}
