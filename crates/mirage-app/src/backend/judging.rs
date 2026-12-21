//! Which judge scores a run or a chat export, and which engine a run's model goes through, on this
//! machine now: `mirage_chat`'s walk, answered from what the engine holds ([`Machine`]).

use std::sync::Arc;

use async_trait::async_trait;
use mirage_chat::choice::Machine;
use mirage_chat::judge::{Chosen, JudgeApi};
use mirage_chat::{Client, SignIn};
use mirage_eval::credentials::Calls;
use mirage_eval::judges::JudgeChoice;
use mirage_model::{Api, Model, ModelList};

use super::Backend;

#[async_trait]
impl Machine for Backend {
    fn api(&self, model: &str) -> Result<(), String> {
        self.0.model.api(model)
    }

    fn speaks(&self, model: &str, api: Api) -> Result<(), String> {
        self.0.model.speaks(model, Some(api))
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
    /// The judge `choice` comes to, spoken to in `api` where it is an endpoint's model on the API, and what judges
    /// for it.
    pub(super) async fn judge(&self, choice: &JudgeChoice, api: Option<JudgeApi>) -> Result<(Chosen, Arc<dyn Model>), String> {
        let chosen = Chosen::of(choice, api, self).await?;
        let model = chosen.model(&*self.0.model, |client| self.client_judge(client));
        Ok((chosen, model))
    }

    /// `client` judging on its sign-in.
    pub(super) fn client_judge(&self, client: Client) -> Arc<dyn Model> {
        (self.0.client_judge)(client, self.home(), &self.env())
    }
}
