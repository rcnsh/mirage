//! A client as the model under test: each sample of a run answered by one turn of Claude Code or Codex.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use mirage_eval::judges::{JudgeEngine, JudgeWith};
use mirage_eval::{ClientAnswer, ClientSubject, ClientTurn};
use mirage_inspect::ChatMessage;
use serde_json::Map;

use crate::choice::{Choosing, Machine, decide};
use crate::client::Client;
use crate::engines::{Engine, TurnContext};

pub struct EngineSubject {
    engine: Arc<dyn Engine>,
    client: Client,
}

impl EngineSubject {
    pub fn new(engine: Arc<dyn Engine>, client: Client) -> Self {
        EngineSubject { engine, client }
    }
}

#[async_trait]
impl ClientSubject for EngineSubject {
    fn engine(&self) -> JudgeEngine {
        self.client.engine()
    }

    fn check_model(&self, model: &str) -> Option<String> {
        self.engine.check_model(model)
    }

    async fn levels(&self, model: &str) -> Option<mirage_model::Levels> {
        self.engine.levels(model).await
    }

    async fn answer(&self, turn: ClientTurn) -> ClientAnswer {
        let unseen: Vec<ChatMessage> = turn.messages.iter().filter(|m| !matches!(m, ChatMessage::System(_))).cloned().collect();
        let ctx = TurnContext {
            chat_id: turn.id,
            node_id: "sample".to_owned(),
            environment: turn.environment.display().to_string(),
            model: turn.model,
            system: turn.system,
            client_prompt: crate::tree::ClientPrompt::Keep,
            profile: mirage_model::Profile::Native,
            reasoning: turn.reasoning,
            api: None,
            route: None,
            history: turn.messages,
            world: turn.world,
            meta: Map::new(),
            unseen,
            max_model_calls: Some(turn.max_model_calls),
        };
        // Each message as it is added, so a turn that fails keeps what it said before.
        let heard = Mutex::new(Vec::new());
        let on_message = |m: ChatMessage| heard.lock().unwrap_or_else(|e| e.into_inner()).push(m);
        let result = self.engine.turn(ctx, &on_message).await;
        let heard = heard.into_inner().unwrap_or_else(|e| e.into_inner());
        match result {
            Ok(mut turn) => {
                // A sample is one turn that nothing continues.
                self.engine.forget(std::slice::from_ref(&turn.meta));
                turn.meta.remove(crate::harness::SESSION_USAGE);
                turn.meta.remove(crate::engines::WEB_RUN_STATE);
                ClientAnswer { messages: turn.messages, end: Ok(turn.stop_reason), meta: turn.meta, usage: turn.usage }
            }
            Err(e) => ClientAnswer { messages: heard, end: Err(e.to_string()), meta: Map::new(), usage: e.usage },
        }
    }
}

/// The engine `model` runs through under `with` on `machine`. `Err` says why nothing can run it, in words that say
/// what to do about it.
pub async fn choose(with: JudgeWith, model: &str, machine: &dyn Machine) -> Result<JudgeEngine, String> {
    decide(&Choosing::Subject { with, model }, machine).await.map(|(engine, _)| engine)
}
