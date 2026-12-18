//! Which judge scores a run or a chat export, on this machine now.
//!
//! The setting is `mirage_eval::judges`' ([`JudgeChoice`]) and what it comes to is decided where the command
//! line decides it (`mirage_chat::judge::choose`): the engine answers that function's questions from what it
//! holds. The API can judge while the judge's provider has credentials (a saved key, or the shell's); a client
//! can while it says it is signed in, asked through the engine's [`Outside`](super::Outside), so a test names
//! what each client says.
//!
//! A judge is settled once, when a run or an export starts ([`Backend::judge`]). A run that nothing can judge
//! isn't started, and says why; an export is written without scores, and says why beside it.

use std::sync::Arc;

use async_trait::async_trait;
use mirage_chat::judge::{Machine, choose};
use mirage_chat::{JudgeClient, SignIn};
use mirage_eval::judges::{JudgeChoice, JudgeEngine, JudgeWith, Judging};
use mirage_model::names::resolve;
use mirage_model::{Model, ModelList};

use super::{Backend, ChatClient};

/// The judge of one run or export: what it is, the model its verdicts are asked of, and a line to show when a
/// client judges with another model than the one named.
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
        self.0.model.unavailable(provider).map_or(Ok(()), Err)
    }

    async fn sign_in(&self, client: JudgeClient) -> Result<SignIn, String> {
        let env = self.env();
        let asked = (self.0.client_sign_in)(ChatClient::of_judge(client), self.home(), (*env).clone()).await;
        mirage_chat::judge::as_judge(client, self.home(), &env, asked)
    }

    async fn models(&self, client: JudgeClient) -> Result<ModelList, String> {
        (self.0.client_models)(ChatClient::of_judge(client), self.home(), (*self.env()).clone()).await
    }
}

/// The machine as the judge's [`choose`] asks it: a judge model mirage can't call says it is the judge, since the
/// Run sheet shows it beside the models under test, which [`Backend::subjects`] names by model.
struct AsJudge<'a>(&'a Backend);

#[async_trait]
impl Machine for AsJudge<'_> {
    fn api(&self, model: &str) -> Result<(), String> {
        resolve(model).map_err(|e| format!("the judge {e}"))?;
        Machine::api(self.0, model)
    }

    async fn sign_in(&self, client: JudgeClient) -> Result<SignIn, String> {
        Machine::sign_in(self.0, client).await
    }

    async fn models(&self, client: JudgeClient) -> Result<ModelList, String> {
        Machine::models(self.0, client).await
    }
}

impl Backend {
    /// The engine each of `models` runs through under `with` now, in order: the API where the model's provider
    /// has credentials, else its client where that says it is signed in (`mirage_chat::subject::choose`, as the
    /// command line settles it). `Err` names a model nothing can run, and why.
    pub(super) async fn subjects(&self, with: JudgeWith, models: &[String]) -> Result<Vec<JudgeEngine>, String> {
        let mut engines = Vec::new();
        for model in models {
            engines.push(mirage_chat::subject::choose(with, model, self).await.map_err(|e| format!("{model}: {e}"))?);
        }
        Ok(engines)
    }

    /// The judge `choice` comes to now, or why nothing can judge. A client is asked for its sign-in only when
    /// every engine before it can't judge, so this starts no program on a machine with a key for the judge.
    pub(super) async fn judge(&self, choice: &JudgeChoice) -> Result<Judged, String> {
        let (judging, note) = choose(choice, &AsJudge(self)).await?;
        let model = match ChatClient::of_engine(judging.engine) {
            None => self.model(),
            Some(client) => (self.0.client_judge)(client, self.home(), &self.env()),
        };
        Ok(Judged { judging, model, note })
    }
}
