//! Which key a call to a model sends, the client that sends it, and where the key came from as a log records
//! it: one way for the command and the app, whose orders differ only in their [`Selection`].

use std::sync::Arc;

use mirage_core::keys::{Kind, Pick, Selection, Source};
use mirage_model::names::{self, API_URL, Provider};
use mirage_model::{Auth, ClientConfig, Model, openai};

/// A provider's own API client.
#[derive(Clone)]
pub enum ProviderClient {
    Anthropic(mirage_model::Client),
    OpenAi(openai::Client),
}

impl ProviderClient {
    pub fn model(&self) -> Arc<dyn Model> {
        match self {
            ProviderClient::Anthropic(client) => Arc::new(client.clone()),
            ProviderClient::OpenAi(client) => Arc::new(client.clone()),
        }
    }
}

/// The keys file's kind for a provider's keys; an endpoint's are under its own table.
pub fn kind(provider: &Provider) -> Option<Kind> {
    match provider {
        Provider::Anthropic => Some(Kind::Anthropic),
        Provider::OpenAi => Some(Kind::OpenAi),
        Provider::Endpoint(_) => None,
    }
}

/// Whether `var` holds credentials the provider's client reads from the environment.
pub fn in_environment(provider: &Provider, var: &dyn Fn(&str) -> Option<String>) -> bool {
    let set = |name: &str| var(name).is_some_and(|value| !value.trim().is_empty());
    match provider {
        Provider::Anthropic => set("ANTHROPIC_API_KEY") || set("ANTHROPIC_AUTH_TOKEN"),
        Provider::OpenAi => set("OPENAI_API_KEY"),
        Provider::Endpoint(_) => false,
    }
}

/// The key `provider`'s calls send, in `keys`' order. `Err` when the keys file can't say.
pub fn pick<'k>(provider: &Provider, keys: &'k Selection, var: &dyn Fn(&str) -> Option<String>) -> Result<Pick<'k>, String> {
    let kind = kind(provider).ok_or("an endpoint's key is under its own table")?;
    keys.pick(kind, in_environment(provider, var))
}

/// `provider`'s client sending `key`, which goes to the provider's own API, never to the environment's base URL
/// (a proxy nobody chose for it); with none, the client the environment's variables describe.
pub fn client(provider: &Provider, key: Option<&str>, var: &dyn Fn(&str) -> Option<String>) -> Result<ProviderClient, mirage_model::Error> {
    let key = key.map(str::trim).filter(|k| !k.is_empty()).map(str::to_owned);
    match provider {
        Provider::Anthropic => {
            let config = match key {
                Some(key) => ClientConfig::new(API_URL, Auth::ApiKey(key)),
                None => ClientConfig::from_vars(var)?,
            };
            mirage_model::Client::new(config).map(ProviderClient::Anthropic)
        }
        Provider::OpenAi => {
            let config = match key {
                Some(key) => openai::ClientConfig::new(openai::API_URL, Auth::Bearer(key)),
                None => openai::ClientConfig::from_vars(var)?,
            };
            openai::Client::new(config).map(ProviderClient::OpenAi)
        }
        Provider::Endpoint(_) => Err(mirage_model::Error::Config("an endpoint's client is made from its table in the keys file".to_owned())),
    }
}

/// [`pick`] then [`client`]: `provider`'s client on the key `keys` gives it, or why there is none.
pub fn provider_client(provider: &Provider, keys: &Selection, var: &dyn Fn(&str) -> Option<String>) -> Result<ProviderClient, String> {
    let saved = match pick(provider, keys, var)? {
        Pick::File(saved) => Some(saved.key.as_str()),
        Pick::Environment => None,
        Pick::Nothing => return Err(no_key(provider, keys)),
    };
    client(provider, saved, var).map_err(|e| e.to_string())
}

/// Why `provider` has no credentials, saying where to add them.
pub fn no_key(provider: &Provider, keys: &Selection) -> String {
    let title = kind(provider).map_or("API key", Kind::title);
    format!("{}, or save an {title} in Mirage's Settings › Accounts ({})", provider.no_credentials(), keys.path().display())
}

/// Why the keys file can't say which key `model`'s calls send (several with none the default, or a file that
/// doesn't read), when it can't. A key named or in the environment needs nothing of the file.
pub fn unclear(model: &str, keys: &Selection, var: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    match names::resolve(model).ok()?.0 {
        Provider::Endpoint(host) => keys.endpoint_key(&host).err(),
        provider => pick(&provider, keys, var).err(),
    }
}

/// Where the key for `model`'s calls comes from, and the name `provenance.keys` records it under: the
/// provider's, or the endpoint's host. `None` when it has none, or the keys file can't say.
pub fn source(model: &str, keys: &Selection, var: &dyn Fn(&str) -> Option<String>) -> Option<(String, Source)> {
    match names::resolve(model).ok()?.0 {
        Provider::Endpoint(host) => {
            let source = keys.endpoint_key(&host).ok()?.source()?;
            Some((host, source))
        }
        provider => Some((kind(&provider)?.as_str().to_owned(), pick(&provider, keys, var).ok()?.source()?)),
    }
}

/// [`source`] for each of `models`, each holder once, in the order first met: what a log's `provenance.keys`
/// holds for the models mirage calls itself. Never a key.
pub fn sources<'m>(models: impl IntoIterator<Item = &'m str>, keys: &Selection, var: &dyn Fn(&str) -> Option<String>) -> Vec<(String, Source)> {
    let mut used: Vec<(String, Source)> = Vec::new();
    for (holder, source) in models.into_iter().filter_map(|model| self::source(model, keys, var)) {
        if !used.iter().any(|(h, _)| *h == holder) {
            used.push((holder, source));
        }
    }
    used
}

#[cfg(test)]
mod tests {
    use super::*;
    use mirage_core::keys::{Keys, Picks};

    const FILE: &str = "[anthropic.work]\nkey = \"sk-ant-work\"\ndefault = true\n[anthropic.personal]\nkey = \"sk-ant-personal\"\n[openai.main]\nkey = \"sk-saved\"\n[\"localhost:8080\"]\napi = \"messages\"\n[\"localhost:8080\".keys.local]\nkey = \"lk\"\n";

    fn vars(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned())
    }

    fn command(home: &std::path::Path, picks: &[&str]) -> Selection {
        Selection::open(home, Picks::new(picks.iter().map(|p| Picks::parse_one(p).unwrap()).collect()).unwrap()).unwrap()
    }

    fn sent(client: ProviderClient) -> (String, Auth) {
        match client {
            ProviderClient::Anthropic(c) => (c.config().base_url.clone(), c.config().auth.clone()),
            ProviderClient::OpenAi(c) => (c.config().base_url.clone(), c.config().auth.clone()),
        }
    }

    #[test]
    fn a_saved_key_goes_to_the_providers_own_api_and_the_environments_where_it_says() {
        let proxy = vars(&[("ANTHROPIC_BASE_URL", "http://127.0.0.1:9"), ("ANTHROPIC_AUTH_TOKEN", "tok")]);
        assert_eq!(sent(client(&Provider::Anthropic, Some(" sk-ant "), &proxy).unwrap()), (API_URL.to_owned(), Auth::ApiKey("sk-ant".into())));
        assert_eq!(sent(client(&Provider::Anthropic, None, &proxy).unwrap()).0, "http://127.0.0.1:9");
        assert_eq!(sent(client(&Provider::OpenAi, Some("sk-o"), &vars(&[])).unwrap()), (openai::API_URL.to_owned(), Auth::Bearer("sk-o".into())));
        assert!(client(&Provider::Endpoint("localhost:8080".into()), Some("k"), &vars(&[])).is_err());
    }

    #[test]
    fn the_command_and_the_app_differ_only_in_their_order() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(mirage_core::keys::path(dir.path()), FILE).unwrap();
        let env = vars(&[("ANTHROPIC_API_KEY", "sk-env")]);
        let cli = command(dir.path(), &[]);
        let app = Selection::saved_first(dir.path(), Ok(Keys::parse(FILE).unwrap()));
        assert_eq!(source("haiku-5-5", &cli, &env), Some(("anthropic".into(), Source::Environment)));
        assert_eq!(source("haiku-5-5", &app, &env), Some(("anthropic".into(), Source::File("work".into()))));
        assert_eq!(sent(provider_client(&Provider::Anthropic, &cli, &env).unwrap()).1, Auth::ApiKey("sk-env".into()));
        assert_eq!(sent(provider_client(&Provider::Anthropic, &app, &env).unwrap()).1, Auth::ApiKey("sk-ant-work".into()));
        let named = command(dir.path(), &["anthropic=personal"]);
        assert_eq!(source("haiku-5-5", &named, &env), Some(("anthropic".into(), Source::File("personal".into()))), "--key beats the environment");
        assert_eq!(
            sources(["haiku-5-5", "sonnet-5-5", "gpt-6-luna", "localhost:8080/qwen3"], &cli, &vars(&[])),
            [("anthropic".to_owned(), Source::File("work".into())), ("openai".to_owned(), Source::File("main".into())), ("localhost:8080".to_owned(), Source::File("local".into()))]
        );
    }

    #[test]
    fn no_key_says_where_to_add_one_and_an_unclear_file_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let none = command(dir.path(), &[]);
        let why = provider_client(&Provider::OpenAi, &none, &vars(&[])).err().unwrap();
        assert!(why.contains("or save an OpenAI API key in Mirage's Settings › Accounts ("), "{why}");
        assert_eq!(source("gpt-6-luna", &none, &vars(&[])), None, "nothing to record");
        std::fs::write(mirage_core::keys::path(dir.path()), "[openai.a]\nkey = \"1\"\n[openai.b]\nkey = \"2\"\n").unwrap();
        let unclear_file = command(dir.path(), &[]);
        assert!(unclear("gpt-6-luna", &unclear_file, &vars(&[])).unwrap().contains("none is the default"));
        assert_eq!(unclear("gpt-6-luna", &unclear_file, &vars(&[("OPENAI_API_KEY", "sk")])), None, "the environment's key needs nothing of the file");
        assert_eq!(unclear("haiku-5-5", &unclear_file, &vars(&[])), None);
    }
}
