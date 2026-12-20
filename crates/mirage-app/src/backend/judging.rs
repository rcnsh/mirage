//! Which judge scores a run or a chat export, and which engine a run's model goes through, on this
//! machine now: `mirage_chat`'s walk, answered from what the engine holds ([`Machine`]).

use std::sync::Arc;

use async_trait::async_trait;
use mirage_chat::choice::Machine;
use mirage_chat::judge::choose;
use mirage_chat::{Client, SignIn};
use mirage_eval::Routed;
use mirage_eval::judges::{JudgeChoice, JudgeEngine, Judging};
use mirage_model::names::{endpoint, resolve};
use mirage_model::{Api, Model, ModelList, Provider};

use super::Backend;

/// `note`: a line to show when a client judges with another model than the one named.
#[derive(Clone)]
pub struct Judged {
    pub judging: Judging,
    /// The API spoken to the judge's endpoint, where it was named one.
    pub api: Option<Api>,
    pub model: Arc<dyn Model>,
    pub note: Option<String>,
}

#[async_trait]
impl Machine for Backend {
    fn api(&self, model: &str) -> Result<(), String> {
        let (provider, _) = resolve(model).map_err(|e| e.to_string())?;
        let why = match &provider {
            Provider::Endpoint(host) => self.0.model.endpoint_unavailable(host),
            provider => self.0.model.unavailable(provider),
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
    /// `Err` names a model its route can't reach, and why.
    pub(super) async fn subjects(&self, models: &[Routed]) -> Result<(), String> {
        for model in models {
            mirage_chat::subject::choose(model.engine.into(), &model.model, self).await.map_err(|e| format!("{model}: {e}"))?;
            if let (Some(api), Some((host, _))) = (model.api, endpoint(&model.model))
                && let Some(why) = self.0.model.endpoint_speaks(&host, api)
            {
                return Err(format!("{model}: {why}"));
            }
        }
        Ok(())
    }

    /// The saved API for an endpoint judge, while its endpoint still serves it; else `None`, its first.
    pub(super) fn saved_judge_api(&self, choice: &JudgeChoice, api: Option<Api>) -> Option<Api> {
        let api = api.filter(|_| choice.with.engine() == Some(JudgeEngine::Api))?;
        let (host, _) = endpoint(&choice.api)?;
        self.0.model.endpoint_speaks(&host, api).is_none().then_some(api)
    }

    /// `api` is spoken to the judge's endpoint, where it is one.
    pub(super) async fn judge(&self, choice: &JudgeChoice, api: Option<Api>) -> Result<Judged, String> {
        let (judging, note) = choose(choice, self).await?;
        // One the endpoint no longer serves is its first, as the Run sheet's toggle shows.
        let api = api.filter(|api| endpoint(&judging.model).is_none_or(|(host, _)| self.0.model.endpoint_speaks(&host, *api).is_none()));
        let model = match (Client::of(judging.engine), api) {
            (Some(client), _) => (self.0.client_judge)(client, self.home(), &self.env()),
            (None, None) => self.model(),
            (None, Some(api)) => self.0.model.speaking(api),
        };
        let api = api.filter(|_| judging.engine == JudgeEngine::Api && endpoint(&judging.model).is_some());
        Ok(Judged { judging, api, model, note })
    }
}
