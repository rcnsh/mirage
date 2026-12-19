//! The models `mirage run` and `mirage chat` call: one router over a client per provider, each made the first
//! time a command needs it, so a command needs only the credentials of the providers it calls.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use mirage_chat::choice::Machine;
use mirage_chat::judge as client_judge;
use mirage_chat::{Client, ClientJudge, SignIn};
use mirage_core::keys::{Kind, Pick, Picks, Selection, Source};
use mirage_eval::judges::{JudgeChoice, JudgeEngine, JudgeWith, Judging};
use mirage_gateway::home::{mirage_home, process_env};
use mirage_model::names::API_URL;
use mirage_model::{Auth, ClientConfig, Model, ModelList, Provider, Router, openai};

use crate::util::{CliError, CliResult, fail};

pub fn key_pick(text: &str) -> Result<(Kind, String), String> {
    Picks::parse_one(text)
}

pub fn keys(picks: Vec<(Kind, String)>) -> CliResult<Arc<Selection>> {
    let picks = Picks::new(picks).map_err(|why| CliError::invalid_value("--key", why))?;
    Selection::open(&mirage_home(&process_env()), picks).map(Arc::new).map_err(fail)
}

pub fn default_keys() -> Selection {
    Selection::defaults(&mirage_home(&process_env()))
}

pub fn key_kind(provider: Provider) -> Kind {
    match provider {
        Provider::Anthropic => Kind::Anthropic,
        Provider::OpenAi => Kind::OpenAi,
    }
}

fn in_environment(provider: Provider, var: &dyn Fn(&str) -> Option<String>) -> bool {
    let set = |name: &str| var(name).is_some_and(|value| !value.trim().is_empty());
    match provider {
        Provider::Anthropic => set("ANTHROPIC_API_KEY") || set("ANTHROPIC_AUTH_TOKEN"),
        Provider::OpenAi => set("OPENAI_API_KEY"),
    }
}

/// `None` when it has none, or the keys file can't say.
pub fn key_source(provider: Provider, keys: &Selection) -> Option<Source> {
    let var = |name: &str| std::env::var(name).ok();
    keys.pick(key_kind(provider), in_environment(provider, &var)).ok()?.source()
}

pub fn router(keys: &Arc<Selection>) -> Router {
    Provider::ALL.into_iter().fold(Router::new(), |router, provider| {
        let keys = keys.clone();
        router.lazy(provider, move || client(provider, &keys, &|name| std::env::var(name).ok()))
    })
}

fn client(provider: Provider, keys: &Selection, var: &dyn Fn(&str) -> Option<String>) -> Result<Arc<dyn Model>, String> {
    let kind = key_kind(provider);
    let saved = match keys.pick(kind, in_environment(provider, var))? {
        Pick::File(saved) => Some(saved.key.clone()),
        Pick::Environment => None,
        Pick::Nothing => return Err(format!("{}, or save an {} in Mirage's Settings ({})", provider.no_credentials(), kind.title(), keys.path().display())),
    };
    let made = match provider {
        Provider::Anthropic => {
            let config = match saved {
                Some(key) => ClientConfig::new(API_URL, Auth::ApiKey(key)),
                None => ClientConfig::from_vars(var).map_err(|e| e.to_string())?,
            };
            mirage_model::Client::new(config).map(|client| Arc::new(client) as Arc<dyn Model>)
        }
        Provider::OpenAi => {
            let config = match saved {
                Some(key) => openai::ClientConfig::new(openai::API_URL, Auth::Bearer(key)),
                None => openai::ClientConfig::from_vars(var).map_err(|e| e.to_string())?,
            };
            openai::Client::new(config).map(|client| Arc::new(client) as Arc<dyn Model>)
        }
    };
    made.map_err(|e| e.to_string())
}

const CLIENT_WAIT: Duration = Duration::from_secs(30);

struct Here<'a> {
    models: &'a Router,
    keys: &'a Selection,
    unread: Mutex<Option<String>>,
    home: PathBuf,
    env: HashMap<String, String>,
}

impl<'a> Here<'a> {
    fn new(models: &'a Router, keys: &'a Selection) -> Here<'a> {
        let env = process_env();
        Here { models, keys, unread: Mutex::new(None), home: mirage_home(&env), env }
    }

    /// `chosen`, unless the keys file couldn't say whether the API has a key: then that, whatever was chosen.
    fn settled<T>(&self, chosen: Result<T, String>) -> Result<T, String> {
        match self.unread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            Some(why) => Err(why),
            None => chosen,
        }
    }
}

#[async_trait]
impl Machine for Here<'_> {
    fn api(&self, model: &str) -> Result<(), String> {
        if let Ok((provider, _)) = mirage_model::names::resolve(model)
            && let Err(why) = self.keys.pick(key_kind(provider), in_environment(provider, &|name| self.env.get(name).cloned()))
        {
            self.unread.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(why);
        }
        self.models.check(model)
    }

    async fn sign_in(&self, client: Client) -> Result<SignIn, String> {
        client.usable(&self.home, &self.env, client.ask_sign_in(&self.home, &self.env, CLIENT_WAIT).await)
    }

    async fn models(&self, client: Client) -> Result<ModelList, String> {
        client.ask_models(&self.home, &self.env, CLIENT_WAIT).await
    }
}

pub async fn judge(with: JudgeWith, named: Option<&str>, models: &Arc<Router>, keys: &Selection, say: impl Fn(String)) -> Result<(Judging, Arc<dyn Model>), String> {
    let choice = JudgeChoice::naming(with, named)?;
    let here = Here::new(models, keys);
    let (judging, note) = here.settled(client_judge::choose(&choice, &here).await)?;
    note.into_iter().for_each(say);
    let model: Arc<dyn Model> = match Client::of(judging.engine) {
        None => models.clone(),
        Some(client) => Arc::new(ClientJudge::new(client, &here.home, here.env)),
    };
    Ok((judging, model))
}

pub async fn subjects(with: JudgeWith, models: &[String], router: &Router, keys: &Selection) -> Result<Vec<(String, JudgeEngine)>, String> {
    let here = Here::new(router, keys);
    let mut out = Vec::new();
    for model in models {
        let engine = here.settled(mirage_chat::subject::choose(with, model, &here).await).map_err(|e| format!("{model}: {e}"))?;
        out.push((model.clone(), engine));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mirage_model::{ModelProvenance, Origin};

    const FILE: &str = "[anthropic.work]\nkey = \"sk-ant-work\"\ndefault = true\n[anthropic.personal]\nkey = \"sk-ant-personal\"\n[openai.main]\nkey = \"sk-saved\"\n";

    fn selection(home: &std::path::Path, picks: &[&str]) -> Selection {
        Selection::open(home, Picks::new(picks.iter().map(|p| key_pick(p).unwrap()).collect()).unwrap()).unwrap()
    }

    fn vars(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name| pairs.iter().find(|(n, _)| *n == name).map(|(_, v)| (*v).to_owned())
    }

    #[test]
    fn a_providers_client_is_the_named_key_then_the_environment_then_the_files_default() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(mirage_core::keys::path(dir.path()), FILE).unwrap();
        let proxied = vars(&[("ANTHROPIC_AUTH_TOKEN", "t"), ("ANTHROPIC_BASE_URL", "http://127.0.0.1:9"), ("OPENAI_BASE_URL", "http://127.0.0.1:9/v1")]);
        let went = |provider, picks: &[&str], var: &dyn Fn(&str) -> Option<String>| client(provider, &selection(dir.path(), picks), var).unwrap().provenance();
        let custom = |origin: ModelProvenance| origin.origin == Origin::Custom;
        assert!(custom(went(Provider::Anthropic, &[], &proxied)), "the shell's token, at the shell's base URL");
        assert_eq!(went(Provider::Anthropic, &["anthropic=personal"], &proxied), ModelProvenance::api(), "the named key, at the API");
        assert_eq!(went(Provider::Anthropic, &[], &vars(&[("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")])), ModelProvenance::api(), "a base URL alone is no credentials: the file's default");
        assert_eq!(went(Provider::OpenAi, &[], &proxied), ModelProvenance::openai_api(), "a saved key never goes to the shell's base URL");
        assert!(custom(went(Provider::OpenAi, &[], &vars(&[("OPENAI_API_KEY", "sk-shell"), ("OPENAI_BASE_URL", "http://127.0.0.1:9/v1")]))));
        assert_eq!(went(Provider::OpenAi, &["openai=main"], &vars(&[("OPENAI_API_KEY", "sk-shell"), ("OPENAI_BASE_URL", "http://127.0.0.1:9/v1")])), ModelProvenance::openai_api());
    }

    #[test]
    fn no_key_says_every_place_one_is_looked_for() {
        let dir = tempfile::tempdir().unwrap();
        let keys = selection(dir.path(), &[]);
        let file = mirage_core::keys::path(dir.path());
        let missing = |provider| client(provider, &keys, &|_| None).err().unwrap();
        assert_eq!(missing(Provider::OpenAi), format!("no OpenAI credentials: set OPENAI_API_KEY, or save an OpenAI API key in Mirage's Settings ({})", file.display()));
        assert_eq!(
            missing(Provider::Anthropic),
            format!("no Anthropic credentials: set ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN, or save an Anthropic API key in Mirage's Settings ({})", file.display())
        );
        // A file that can't say which key is the default fails the provider that needs it, and no other.
        std::fs::write(&file, "[openai.a]\nkey = \"1\"\n[openai.b]\nkey = \"2\"\n[anthropic.main]\nkey = \"k\"\n").unwrap();
        let unclear = selection(dir.path(), &[]);
        assert!(client(Provider::OpenAi, &unclear, &|_| None).err().unwrap().starts_with("2 OpenAI API keys are saved (a, b) and none is the default"));
        assert!(client(Provider::Anthropic, &unclear, &|_| None).is_ok());
    }
}
