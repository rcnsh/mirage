//! Which key a call to a model sends, the client that sends it, and where the key came from as a log records
//! it: one way for the command and the app, whose orders differ only in their [`Selection`] and whose clients
//! differ only in what makes them ([`Clients`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use mirage_core::keys::{self, Kind, Pick, Saved, Selection, Source};
use mirage_model::names::{self, API_URL, Provider};
use mirage_model::{Api, Auth, ClientConfig, Model, Router, openai};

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

/// [`client`], or with no key and none in the environment, why there is none and where to add one.
pub fn provider_client(provider: &Provider, key: Option<&str>, keys: &Selection, var: &dyn Fn(&str) -> Option<String>) -> Result<ProviderClient, String> {
    client(provider, key, var).map_err(|e| if key.is_none() && !in_environment(provider, var) { no_key(provider, keys) } else { e.to_string() })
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

/// [`Calls::source`] for each of `models`, each holder once, in the order first met: what a log's
/// `provenance.keys` holds for the models mirage calls itself. Never a key.
pub fn sources<'m>(calls: &dyn Calls, models: impl IntoIterator<Item = &'m str>) -> Vec<(String, Source)> {
    let mut used: Vec<(String, Source)> = Vec::new();
    for (holder, source) in models.into_iter().filter_map(|model| calls.source(model)) {
        if !used.iter().any(|(h, _)| *h == holder) {
            used.push((holder, source));
        }
    }
    used
}

/// Model calls on a front end's keys: what a run, a chat and a judge ask of them.
pub trait Calls: Send + Sync {
    /// Every model's calls, with each endpoint spoken to in `api`, or in its first API for None.
    fn model(&self, api: Option<Api>) -> Arc<dyn Model>;

    /// Why `model` can't be called on its API: its provider has no client, the keys file can't say which key it
    /// sends, or its endpoint isn't in the file.
    fn api(&self, model: &str) -> Result<(), String>;

    /// Why `model`'s endpoint can't be spoken to in `api` (None: its first). A provider's model is never refused.
    fn speaks(&self, model: &str, api: Option<Api>) -> Result<(), String>;

    /// Where the key `model`'s calls send comes from, under its holder ([`source`]); never a key.
    fn source(&self, model: &str) -> Option<(String, Source)>;
}

/// What a front end makes for a provider or an endpoint: its model, with anything it keeps beside it.
pub trait Made: Clone + Send + Sync + 'static {
    fn model(&self) -> Arc<dyn Model>;
}

impl Made for Arc<dyn Model> {
    fn model(&self) -> Arc<dyn Model> {
        self.clone()
    }
}

/// Makes a provider's client sending the key given, or with none the environment's credentials; the error says
/// which key to add.
pub type MakeProvider<M> = Arc<dyn Fn(&Provider, Option<&str>, &HashMap<String, String>) -> Result<M, String> + Send + Sync>;

/// Makes an endpoint's client sending the key given (none for an endpoint with no keys), in the API given, else
/// its first.
pub type MakeEndpoint<M> = Arc<dyn Fn(&keys::Endpoint, Option<&Saved>, Option<Api>) -> Result<M, String> + Send + Sync>;

/// One [`Selection`] and environment's clients: each provider's and endpoint's made the first time it is asked
/// for and kept, so a command needs only the credentials of what it calls, and one router per API an endpoint is
/// spoken to in. Nothing in it changes, so a copy held for a run is that run's calls throughout.
pub struct Clients<M> {
    inner: Arc<Inner<M>>,
    routers: Mutex<HashMap<Option<Api>, Arc<Router>>>,
}

/// What was made for each, or why nothing could be.
type Kept<K, M> = Mutex<HashMap<K, Result<M, String>>>;

struct Inner<M> {
    keys: Selection,
    env: HashMap<String, String>,
    provider: MakeProvider<M>,
    endpoint: MakeEndpoint<M>,
    providers: Kept<Provider, M>,
    /// By host and the API asked for.
    endpoints: Kept<(String, Option<Api>), M>,
}

impl<M: Made> Inner<M> {
    fn var(&self, name: &str) -> Option<String> {
        self.env.get(name).cloned()
    }

    fn provider(&self, provider: &Provider) -> Result<M, String> {
        let mut made = self.providers.lock().unwrap_or_else(|e| e.into_inner());
        made.entry(provider.clone())
            .or_insert_with(|| match pick(provider, &self.keys, &|name| self.var(name)) {
                Ok(Pick::File(saved)) => (self.provider)(provider, Some(&saved.key), &self.env),
                Ok(_) => (self.provider)(provider, None, &self.env),
                Err(unclear) => Err(unclear),
            })
            .clone()
    }

    fn endpoint(&self, host: &str, api: Option<Api>) -> Result<M, String> {
        let host = host.to_ascii_lowercase();
        let mut made = self.endpoints.lock().unwrap_or_else(|e| e.into_inner());
        made.entry((host.clone(), api))
            .or_insert_with(|| {
                let endpoint = self.keys.endpoint(&host)?;
                let key = match self.keys.endpoint_key(&host)? {
                    Pick::File(saved) => Some(saved),
                    Pick::Environment | Pick::Nothing => None,
                };
                (self.endpoint)(endpoint, key, api)
            })
            .clone()
    }
}

impl<M: Made> Clients<M> {
    pub fn new(keys: Selection, env: HashMap<String, String>, provider: MakeProvider<M>, endpoint: MakeEndpoint<M>) -> Clients<M> {
        let inner = Inner { keys, env, provider, endpoint, providers: Mutex::default(), endpoints: Mutex::default() };
        Clients { inner: Arc::new(inner), routers: Mutex::default() }
    }

    pub fn keys(&self) -> &Selection {
        &self.inner.keys
    }

    pub fn provider(&self, provider: &Provider) -> Result<M, String> {
        self.inner.provider(provider)
    }

    /// The endpoint at `host`'s client in `api`, else its first.
    pub fn endpoint(&self, host: &str, api: Option<Api>) -> Result<M, String> {
        self.inner.endpoint(host, api)
    }

    /// Why the keys file can't say which key `model`'s calls send, when it can't ([`unclear`]).
    pub fn unclear(&self, model: &str) -> Option<String> {
        unclear(model, &self.inner.keys, &|name| self.inner.var(name))
    }

    fn router(&self, api: Option<Api>) -> Arc<Router> {
        let mut routers = self.routers.lock().unwrap_or_else(|e| e.into_inner());
        routers
            .entry(api)
            .or_insert_with(|| {
                let router = Provider::ALL.into_iter().fold(Router::new(), |router, provider| {
                    let inner = self.inner.clone();
                    router.lazy(provider.clone(), move || inner.provider(&provider).map(|made| made.model()))
                });
                let inner = self.inner.clone();
                Arc::new(router.endpoints(move |host| inner.endpoint(host, api).map(|made| made.model())))
            })
            .clone()
    }
}

impl Clients<Arc<dyn Model>> {
    /// Each provider's own API client and each endpoint's, on the key `keys` gives it.
    pub fn api(keys: Selection, env: HashMap<String, String>) -> Clients<Arc<dyn Model>> {
        let selection = keys.clone();
        let provider: MakeProvider<Arc<dyn Model>> = Arc::new(move |provider, key, env| provider_client(provider, key, &selection, &|name| env.get(name).cloned()).map(|client| client.model()));
        let endpoint: MakeEndpoint<Arc<dyn Model>> = Arc::new(|endpoint, key, api| crate::endpoints::client(endpoint, key, api).map(|client| Arc::new(client) as Arc<dyn Model>));
        Clients::new(keys, env, provider, endpoint)
    }
}

impl<M: Made> Calls for Clients<M> {
    fn model(&self, api: Option<Api>) -> Arc<dyn Model> {
        self.router(api)
    }

    fn api(&self, model: &str) -> Result<(), String> {
        match names::resolve(model).map_err(|e| e.to_string())?.0 {
            Provider::Endpoint(host) => self.endpoint(&host, None).map(drop),
            provider => self.provider(&provider).map(drop),
        }
    }

    fn speaks(&self, model: &str, api: Option<Api>) -> Result<(), String> {
        match names::endpoint(model) {
            Some((host, _)) => self.endpoint(&host, api).map(drop),
            None => Ok(()),
        }
    }

    fn source(&self, model: &str) -> Option<(String, Source)> {
        source(model, &self.inner.keys, &|name| self.inner.var(name))
    }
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
        let env = HashMap::from([("ANTHROPIC_API_KEY".to_owned(), "sk-env".to_owned())]);
        let made = |keys: &Selection| sent_by(&Clients::new(keys.clone(), env.clone(), saying_key(), saying_endpoint()), "haiku-5-5");
        assert_eq!(made(&cli), "environment");
        assert_eq!(made(&app), "sk-ant-work");
        let named = command(dir.path(), &["anthropic=personal"]);
        assert_eq!(made(&named), "sk-ant-personal", "--key beats the environment");
        assert_eq!(Clients::api(named.clone(), env.clone()).source("haiku-5-5"), Some(("anthropic".into(), Source::File("personal".into()))));
        assert_eq!(
            sources(&Clients::api(cli, HashMap::new()), ["haiku-5-5", "sonnet-5-5", "gpt-6-luna", "localhost:8080/qwen3"]),
            [("anthropic".to_owned(), Source::File("work".into())), ("openai".to_owned(), Source::File("main".into())), ("localhost:8080".to_owned(), Source::File("local".into()))]
        );
    }

    /// A stand-in client per key, whose provenance names the key it was made with.
    #[derive(Clone)]
    struct Saying(String);

    #[async_trait::async_trait]
    impl Model for Saying {
        async fn generate(&self, _: &mirage_model::Request) -> Result<mirage_model::Response, mirage_model::Error> {
            Err(mirage_model::Error::Config(self.0.clone()))
        }
    }

    impl Made for Saying {
        fn model(&self) -> Arc<dyn Model> {
            Arc::new(self.clone())
        }
    }

    fn saying_key() -> MakeProvider<Saying> {
        Arc::new(|_, key, _| Ok(Saying(key.unwrap_or("environment").to_owned())))
    }

    fn saying_endpoint() -> MakeEndpoint<Saying> {
        Arc::new(|endpoint, key, api| Ok(Saying(format!("{} {} {}", endpoint.host, key.map_or("none", |k| k.name.as_str()), api.map_or("first", Api::as_str)))))
    }

    fn sent_by(clients: &Clients<Saying>, model: &str) -> String {
        match names::resolve(model).unwrap().0 {
            Provider::Endpoint(host) => clients.endpoint(&host, None).unwrap().0,
            provider => clients.provider(&provider).unwrap().0,
        }
    }

    #[test]
    fn each_client_is_made_once_and_an_endpoint_once_per_api() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(mirage_core::keys::path(dir.path()), FILE).unwrap();
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = count.clone();
        let provider: MakeProvider<Saying> = Arc::new(move |_, key, _| {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Saying(key.unwrap_or_default().to_owned()))
        });
        let clients = Clients::new(command(dir.path(), &[]), HashMap::new(), provider, saying_endpoint());
        for _ in 0..2 {
            assert_eq!(sent_by(&clients, "haiku-5-5"), "sk-ant-work");
        }
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(clients.endpoint("LOCALHOST:8080", Some(Api::Responses)).unwrap().0, "localhost:8080 local responses");
        assert_eq!(clients.endpoint("localhost:8080", None).unwrap().0, "localhost:8080 local first");
        assert_eq!(clients.speaks("localhost:8080/qwen3", Some(Api::Messages)), Ok(()));
        assert_eq!(clients.speaks("haiku-5-5", Some(Api::Responses)), Ok(()), "a provider's model names no API");
        assert!(clients.api("elsewhere.example/m").unwrap_err().contains("has no endpoint for elsewhere.example"));
    }

    #[test]
    fn no_key_says_where_to_add_one_and_an_unclear_file_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let file = mirage_core::keys::path(dir.path());
        let none = command(dir.path(), &[]);
        let missing = |model| Clients::api(none.clone(), HashMap::new()).api(model).unwrap_err();
        assert_eq!(missing("gpt-6-luna"), format!("no OpenAI credentials: set OPENAI_API_KEY, or save an OpenAI API key in Mirage's Settings › Accounts ({})", file.display()));
        assert_eq!(
            missing("haiku-5-5"),
            format!("no Anthropic credentials: set ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN, or save an Anthropic API key in Mirage's Settings › Accounts ({})", file.display())
        );
        assert_eq!(source("gpt-6-luna", &none, &vars(&[])), None, "nothing to record");
        std::fs::write(&file, "[openai.a]\nkey = \"1\"\n[openai.b]\nkey = \"2\"\n[anthropic.main]\nkey = \"k\"\n").unwrap();
        let unclear_file = command(dir.path(), &[]);
        assert!(unclear("gpt-6-luna", &unclear_file, &vars(&[])).unwrap().contains("none is the default"));
        let clients = Clients::api(unclear_file.clone(), HashMap::new());
        assert!(clients.api("gpt-6-luna").unwrap_err().starts_with("2 OpenAI API keys are saved (a, b) and none is the default"), "the file's reason, not a missing key");
        assert_eq!(clients.api("haiku-5-5"), Ok(()), "a provider whose key is clear still answers");
        assert_eq!(unclear("gpt-6-luna", &unclear_file, &vars(&[("OPENAI_API_KEY", "sk")])), None, "the environment's key needs nothing of the file");
        assert_eq!(unclear("haiku-5-5", &unclear_file, &vars(&[])), None);
    }
}
