//! The models `mirage run` and `mirage chat` call: one router over a client per provider and one per endpoint
//! in the keys file, each made the first time a command needs it, so a command needs only the credentials of
//! the providers and endpoints it calls.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use mirage_chat::choice::Machine;
use mirage_chat::judge as client_judge;
use mirage_chat::{Client, ClientJudge, SignIn};
use mirage_core::keys::{Holder, Kind, Pick, Picks, Selection, Source};
use mirage_eval::Routed;
use mirage_eval::judges::{JudgeChoice, JudgeEngine, Judging};
use mirage_gateway::home::{mirage_home, process_env};
use mirage_model::names::API_URL;
use mirage_model::{Api, Auth, ClientConfig, Model, ModelList, Provider, Router, openai};

use crate::util::{CliError, CliResult, fail};

pub fn key_pick(text: &str) -> Result<(Holder, String), String> {
    Picks::parse_one(text)
}

pub fn keys(picks: Vec<(Holder, String)>) -> CliResult<Arc<Selection>> {
    let picks = Picks::new(picks).map_err(|why| CliError::invalid_value("--key", why))?;
    Selection::open(&mirage_home(&process_env()), picks).map(Arc::new).map_err(fail)
}

pub fn default_keys() -> Selection {
    Selection::defaults(&mirage_home(&process_env()))
}

/// The keys file's kind for a provider's keys; an endpoint's are under its own table.
pub fn key_kind(provider: Provider) -> Option<Kind> {
    match provider {
        Provider::Anthropic => Some(Kind::Anthropic),
        Provider::OpenAi => Some(Kind::OpenAi),
        Provider::Endpoint => None,
    }
}

fn in_environment(provider: Provider, var: &dyn Fn(&str) -> Option<String>) -> bool {
    let set = |name: &str| var(name).is_some_and(|value| !value.trim().is_empty());
    match provider {
        Provider::Anthropic => set("ANTHROPIC_API_KEY") || set("ANTHROPIC_AUTH_TOKEN"),
        Provider::OpenAi => set("OPENAI_API_KEY"),
        Provider::Endpoint => false,
    }
}

/// Where the key for `model`'s calls comes from, and the name `provenance.keys` records it under: the
/// provider's, or the endpoint's host. `None` when it has none, or the keys file can't say.
pub fn key_source(model: &str, keys: &Selection) -> Option<(String, Source)> {
    if let Some((host, _)) = mirage_model::names::endpoint(model) {
        return Some((host.clone(), keys.endpoint_key(&host).ok()?.source()?));
    }
    let (provider, _) = mirage_model::names::resolve(model).ok()?;
    let kind = key_kind(provider)?;
    let var = |name: &str| std::env::var(name).ok();
    Some((kind.as_str().to_owned(), keys.pick(kind, in_environment(provider, &var)).ok()?.source()?))
}

/// `name` with an endpoint's short name (`vercel/zai/glm-5.3`) written as its host
/// (`ai-gateway.vercel.sh/zai/glm-5.3`), the form logs keep. Every other name is left as it is; a provider's
/// own name always wins.
pub fn canonical(name: &str, keys: &Selection) -> String {
    let trimmed = name.trim();
    let Some((first, id)) = trimmed.split_once('/') else { return trimmed.to_owned() };
    if mirage_model::names::is_host(first) || mirage_model::names::resolve(trimmed).is_ok() {
        return trimmed.to_owned();
    }
    match keys.endpoints().iter().find(|e| e.alias().is_some_and(|alias| alias.eq_ignore_ascii_case(first))) {
        Some(endpoint) => format!("{}/{}", endpoint.host, id.trim()),
        None => trimmed.to_owned(),
    }
}

/// `MODEL[@ROUTE]`, with an endpoint's short name written as its host before the route is checked.
pub fn routed(text: &str, keys: &Selection) -> Result<Routed, String> {
    let mut routed = Routed::read(text)?;
    routed.model = canonical(&routed.model, keys);
    routed.check()?;
    Ok(routed)
}

/// `--judge` as [`Routed::read_judge`] reads it: a client named alone keeps its default model.
pub fn judge_named(text: &str, keys: &Selection) -> Result<Routed, String> {
    let named = Routed::read_judge(text)?;
    if named.model.is_empty() { Ok(named) } else { routed(text, keys) }
}

/// `api`, where one is named, is spoken to every endpoint this router calls, and one that doesn't serve it is
/// refused.
pub fn router(keys: &Arc<Selection>, api: Option<Api>) -> Router {
    let made = Provider::ALL.into_iter().fold(Router::new(), |router, provider| {
        let keys = keys.clone();
        router.lazy(provider, move || client(provider, &keys, &|name| std::env::var(name).ok()))
    });
    let keys = keys.clone();
    made.endpoints(move |host| endpoint_client(host, &keys, api))
}

fn endpoint_client(host: &str, keys: &Selection, api: Option<Api>) -> Result<Arc<dyn Model>, String> {
    let endpoint = keys.endpoint(host)?;
    let key = match keys.endpoint_key(host)? {
        Pick::File(saved) => Some(saved),
        Pick::Environment | Pick::Nothing => None,
    };
    mirage_eval::endpoints::client(endpoint, key, api).map(|client| Arc::new(client) as Arc<dyn Model>)
}

fn client(provider: Provider, keys: &Selection, var: &dyn Fn(&str) -> Option<String>) -> Result<Arc<dyn Model>, String> {
    let Some(kind) = key_kind(provider) else { return Err("an endpoint's models go to its own client".to_owned()) };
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
        Provider::Endpoint => return Err("an endpoint's models go to its own client".to_owned()),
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
        let unclear = match mirage_model::names::endpoint(model) {
            Some((host, _)) => self.keys.endpoint_key(&host).err(),
            None => mirage_model::names::resolve(model)
                .ok()
                .and_then(|(provider, _)| Some((provider, key_kind(provider)?)))
                .and_then(|(provider, kind)| self.keys.pick(kind, in_environment(provider, &|name| self.env.get(name).cloned())).err()),
        };
        if let Some(why) = unclear {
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

/// The judge `named` gives, or with none named, the default judge on the API. A default the API can't run
/// says how to judge through a client instead.
pub async fn judge(named: Option<&Routed>, keys: &Arc<Selection>, say: impl Fn(String)) -> Result<(Judging, Arc<dyn Model>), String> {
    let choice = match named {
        None => JudgeChoice::default(),
        Some(routed) => JudgeChoice::naming(routed.engine.into(), Some(&routed.model))?,
    };
    let models = Arc::new(router(keys, named.and_then(|routed| routed.api)));
    let here = Here::new(&models, keys);
    let chose = client_judge::choose(&choice, &here).await;
    let unclear = here.unread.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    let hint = if named.is_none() && !unclear { "; to judge through a client on its own sign-in, pass --judge @claude-code or --judge @codex" } else { "" };
    let (judging, note) = here.settled(chose).map_err(|why| format!("{why}{hint}"))?;
    note.into_iter().for_each(say);
    let model: Arc<dyn Model> = match Client::of(judging.engine) {
        None => models.clone(),
        Some(client) => Arc::new(ClientJudge::new(client, &here.home, here.env)),
    };
    Ok((judging, model))
}

/// Why the first model that can't be reached on its route can't; one on its API with no key names the client
/// route its provider's models also run on.
pub async fn check_subjects(subjects: &[Routed], routers: &dyn Fn(Option<Api>) -> Arc<Router>, keys: &Selection) -> Result<(), String> {
    for subject in subjects {
        let router = routers(subject.api);
        let here = Here::new(&router, keys);
        let chose = mirage_chat::subject::choose(subject.engine.into(), &subject.model, &here).await;
        // A keys file that can't say is fixed in the file, so only a key that isn't there points to a client.
        let unclear = here.unread.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        if let Err(why) = here.settled(chose) {
            let client = mirage_model::names::resolve(&subject.model).ok().and_then(|(provider, _)| JudgeEngine::client_for(provider)).filter(|_| subject.engine == JudgeEngine::Api && !unclear);
            let hint = client.map(|engine| format!("; to run it in {} on its own sign-in, name it {}@{}", engine.label(), subject.model, engine.as_str())).unwrap_or_default();
            return Err(format!("{subject}: {why}{hint}"));
        }
    }
    Ok(())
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

    #[test]
    fn the_keys_file_and_model_names_read_a_host_alike() {
        for name in ["ai-gateway.vercel.sh", "localhost", "LOCALHOST", "localhost:8080", "127.0.0.1:4000", "a.b", "anthropic", "openai", "vercel", "brave", "x:1"] {
            assert_eq!(mirage_model::names::is_host(name), mirage_core::keys::endpoint::is_host(name), "{name}");
        }
    }

    #[test]
    fn a_short_name_is_written_as_its_endpoints_host() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("keys.toml"), "[\"ai-gateway.vercel.sh\"]\nlabel = \"Vercel\"\napi = \"messages\"\n").unwrap();
        let keys = Selection::defaults(dir.path());
        assert_eq!(canonical(" vercel/zai/glm-5.3 ", &keys), "ai-gateway.vercel.sh/zai/glm-5.3");
        assert_eq!(canonical("Vercel/zai/glm-5.3", &keys), "ai-gateway.vercel.sh/zai/glm-5.3", "a short name in any case, as --key takes it");
        for kept in ["ai-gateway.vercel.sh/zai/glm-5.3", "openai/gpt-6-luna", "anthropic/claude-x", "haiku-5-5", "google/gemini-3"] {
            assert_eq!(canonical(kept, &keys), kept, "{kept}");
        }
    }
}
