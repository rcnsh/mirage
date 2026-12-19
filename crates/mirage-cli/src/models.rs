//! The models `mirage run` and `mirage chat` call: one router over a client per provider, each made the first
//! time a command needs it, so a command needs only the credentials of the providers it calls.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use mirage_chat::choice::Machine;
use mirage_chat::judge as client_judge;
use mirage_chat::{Client, ClientJudge, SignIn};
use mirage_core::live::{KeySource, api_key};
use mirage_core::os::{KEY_SERVICE, KEY_STORE};
use mirage_eval::judges::{JudgeChoice, JudgeEngine, JudgeWith, Judging};
use mirage_gateway::home::{mirage_home, process_env};
use mirage_model::{Model, ModelList, Provider, Router, openai};

const OPENAI_KEY: KeySource = KeySource { env: "OPENAI_API_KEY", account: "openai-api-key", name: "OpenAI API key" };

pub fn router() -> Router {
    fn made<M: Model + 'static, E: std::fmt::Display>(client: Result<M, E>) -> Result<Arc<dyn Model>, String> {
        client.map(|client| Arc::new(client) as Arc<dyn Model>).map_err(|e| e.to_string())
    }
    Router::new().lazy(Provider::Anthropic, || made(mirage_model::Client::from_env())).lazy(Provider::OpenAi, || made(openai_client(api_key(OPENAI_KEY), |name| std::env::var(name).ok())))
}

fn openai_client(key: Option<String>, var: impl Fn(&str) -> Option<String>) -> Result<openai::Client, String> {
    let config = openai::ClientConfig::from_vars(|name| if name == OPENAI_KEY.env { key.clone() } else { var(name) })
        .map_err(|e| format!("{e}, or keep the key in {KEY_STORE} (service {KEY_SERVICE}, account {})", OPENAI_KEY.account))?;
    openai::Client::new(config).map_err(|e| e.to_string())
}

const CLIENT_WAIT: Duration = Duration::from_secs(30);

struct Here<'a> {
    models: &'a Router,
    home: PathBuf,
    env: HashMap<String, String>,
}

#[async_trait]
impl Machine for Here<'_> {
    fn api(&self, model: &str) -> Result<(), String> {
        self.models.check(model)
    }

    async fn sign_in(&self, client: Client) -> Result<SignIn, String> {
        client.usable(&self.home, &self.env, client.ask_sign_in(&self.home, &self.env, CLIENT_WAIT).await)
    }

    async fn models(&self, client: Client) -> Result<ModelList, String> {
        client.ask_models(&self.home, &self.env, CLIENT_WAIT).await
    }
}

pub async fn judge(with: JudgeWith, named: Option<&str>, models: &Arc<Router>, say: impl Fn(String)) -> Result<(Judging, Arc<dyn Model>), String> {
    let choice = JudgeChoice::naming(with, named)?;
    let env = process_env();
    let here = Here { models, home: mirage_home(&env), env };
    let (judging, note) = client_judge::choose(&choice, &here).await?;
    note.into_iter().for_each(say);
    let model: Arc<dyn Model> = match Client::of(judging.engine) {
        None => models.clone(),
        Some(client) => Arc::new(ClientJudge::new(client, &here.home, here.env)),
    };
    Ok((judging, model))
}

pub async fn subjects(with: JudgeWith, models: &[String], router: &Router) -> Result<Vec<(String, JudgeEngine)>, String> {
    let env = process_env();
    let here = Here { models: router, home: mirage_home(&env), env };
    let mut out = Vec::new();
    for model in models {
        let engine = mirage_chat::subject::choose(with, model, &here).await.map_err(|e| format!("{model}: {e}"))?;
        out.push((model.clone(), engine));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_from_either_place_makes_the_client_on_the_environments_base_url() {
        let stored = openai_client(Some("sk-stored".into()), |_| None).unwrap();
        assert_eq!(stored.config().base_url, openai::API_URL);
        let elsewhere = openai_client(Some("sk-test".into()), |name| (name == "OPENAI_BASE_URL").then(|| "http://127.0.0.1:9/v1".to_owned())).unwrap();
        assert_eq!(elsewhere.config().base_url, "http://127.0.0.1:9/v1");
    }

    #[test]
    fn no_key_says_where_one_is_looked_for() {
        let missing = openai_client(None, |_| None).unwrap_err();
        assert!(missing.starts_with("no OpenAI credentials: set OPENAI_API_KEY, or keep the key in "), "{missing}");
        assert!(missing.ends_with("(service mirage, account openai-api-key)"), "{missing}");
    }
}
