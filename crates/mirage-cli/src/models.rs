//! The models `mirage run` and `mirage chat` call: one router over a client per provider and one per endpoint
//! in the keys file, each made the first time a command needs it, so a command needs only the credentials of
//! the providers and endpoints it calls.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use mirage_chat::choice::Machine;
use mirage_chat::judge as client_judge;
use mirage_chat::{Client, ClientJudge, SignIn};
use mirage_core::keys::{Holder, Pick, Picks, Selection};
use mirage_eval::Routed;
use mirage_eval::credentials;
use mirage_eval::judges::{JudgeChoice, JudgeEngine, Judging};
use mirage_gateway::home::{mirage_home, process_env};
use mirage_model::{Api, Model, ModelList, Provider, Router};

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
    credentials::provider_client(provider, keys, var).map(|client| client.model())
}

const CLIENT_WAIT: Duration = Duration::from_secs(30);

struct Here<'a> {
    models: &'a Router,
    keys: &'a Selection,
    home: PathBuf,
    env: HashMap<String, String>,
}

impl<'a> Here<'a> {
    fn new(models: &'a Router, keys: &'a Selection) -> Here<'a> {
        let env = process_env();
        Here { models, keys, home: mirage_home(&env), env }
    }

    /// Why the keys file can't say which key `model`'s calls send, when it can't.
    fn unclear(&self, model: &str) -> Option<String> {
        credentials::unclear(model, self.keys, &|name| self.env.get(name).cloned())
    }
}

#[async_trait]
impl Machine for Here<'_> {
    fn api(&self, model: &str) -> Result<(), String> {
        match self.unclear(model) {
            Some(why) => Err(why),
            None => self.models.check(model),
        }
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
    let unclear = here.unclear(&choice.api).is_some();
    let hint = if named.is_none() && !unclear { "; to judge through a client on its own sign-in, pass --judge @claude-code or --judge @codex" } else { "" };
    let (judging, note) = client_judge::choose(&choice, &here).await.map_err(|why| format!("{why}{hint}"))?;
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
        // A keys file that can't say is fixed in the file, so only a key that isn't there points to a client.
        let unclear = here.unclear(&subject.model).is_some();
        if let Err(why) = mirage_chat::subject::choose(subject.engine.into(), &subject.model, &here).await {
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
        assert_eq!(missing(Provider::OpenAi), format!("no OpenAI credentials: set OPENAI_API_KEY, or save an OpenAI API key in Mirage's Settings › Accounts ({})", file.display()));
        assert_eq!(
            missing(Provider::Anthropic),
            format!("no Anthropic credentials: set ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN, or save an Anthropic API key in Mirage's Settings › Accounts ({})", file.display())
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
