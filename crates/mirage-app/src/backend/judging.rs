//! Which judge scores a run or a chat export, and which engine a run's model goes through, on this
//! machine now: `mirage_chat`'s walk, answered from what the engine holds ([`Machine`]).

use std::sync::Arc;

use async_trait::async_trait;
use mirage_chat::choice::Machine;
use mirage_chat::judge::choose;
use mirage_chat::{Client, SignIn};
use mirage_eval::judges::{JudgeChoice, JudgeEngine, JudgeWith, Judging};
use mirage_model::names::{endpoint, resolve};
use mirage_model::{Model, ModelList};

use super::Backend;

/// `note`: a line to show when a client judges with another model than the one named.
#[derive(Clone)]
pub struct Judged {
    pub judging: Judging,
    pub model: Arc<dyn Model>,
    pub note: Option<String>,
}

#[async_trait]
impl Machine for Backend {
    fn api(&self, model: &str) -> Result<(), String> {
        let (provider, _) = resolve(model).map_err(|e| e.to_string())?;
        let why = match endpoint(model) {
            Some((host, _)) => self.0.model.endpoint_unavailable(&host),
            None => self.0.model.unavailable(provider),
        };
        why.map_or(Ok(()), Err)
    }

    async fn sign_in(&self, client: Client) -> Result<SignIn, String> {
        let env = self.env();
        let asked = (self.0.client_sign_in)(client, self.home(), (*env).clone()).await;
        client.usable(self.home(), &env, asked)
    }

    async fn models(&self, client: Client) -> Result<ModelList, String> {
        (self.0.client_models)(client, self.home(), (*self.env()).clone()).await
    }
}

impl Backend {
    /// `Err` names a model nothing can run, and why.
    pub(super) async fn subjects(&self, with: JudgeWith, models: &[String]) -> Result<Vec<JudgeEngine>, String> {
        let mut engines = Vec::new();
        for model in models {
            engines.push(mirage_chat::subject::choose(with, model, self).await.map_err(|e| format!("{model}: {e}"))?);
        }
        Ok(engines)
    }

    pub(super) async fn judge(&self, choice: &JudgeChoice) -> Result<Judged, String> {
        let (judging, note) = choose(choice, self).await?;
        let model = match Client::of(judging.engine) {
            None => self.model(),
            Some(client) => (self.0.client_judge)(client, self.home(), &self.env()),
        };
        Ok(Judged { judging, model, note })
    }
}
