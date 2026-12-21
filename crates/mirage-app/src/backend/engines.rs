//! What the engine calls out to, swappable while the app runs: the model clients, the live web and
//! the engines whose turns run through the gateway. Each asks the engine's
//! [`Outside`](super::Outside) for the next one and builds no client itself.
//!
//! A run must not change clients halfway, so each can be pinned (`Model::pinned`,
//! [`SearchLive::pinned`]) and the run keeps it whatever Settings or the keys do.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use mirage_chat::{Client, Engine, OnMessage, Turn, TurnContext, TurnError};
use mirage_core::keys::Source;
use mirage_core::live::BoxFuture;
use mirage_core::{Live, LiveError, PageRecord, Search, SearchHit, SearchProvider, SearchRecord};
use mirage_gateway::GatewayHandle;
use mirage_model::{Api, Model, ModelList, ModelProvenance, Provider, Request, Response, Router};

use super::outside::{ClientEngine, EndpointModels, ModelCalls, Models, Web};
use crate::settings::Keys;
use mirage_core::keys::Pick;
use mirage_eval::credentials;

/// A router over one client per provider and one per endpoint in the keys file. A provider with no
/// credentials has no client: a call to one of its models fails saying which key to add, and the others' are
/// called all the same.
pub struct SettingsModel {
    models: Models,
    endpoints: EndpointModels,
    current: RwLock<Current>,
}

#[derive(Clone)]
struct Current {
    calls: Vec<(Provider, Result<ModelCalls, String>)>,
    /// By host, in host order, with the label or host a picker shows.
    endpoints: Vec<(String, String, Result<ModelCalls, String>)>,
    router: Router,
    /// As `router`, with every endpoint spoken to in that API.
    speaking: HashMap<Api, Router>,
    /// What the keys were picked from, for saying where a model's came from.
    picked_from: (mirage_core::keys::Selection, HashMap<String, String>),
}

impl Current {
    fn of(models: &Models, endpoints: &EndpointModels, keys: &Keys, env: &HashMap<String, String>) -> Current {
        let selection = keys.selection();
        let var = |name: &str| env.get(name).cloned();
        // A keys file that can't say which key is the reason a provider has no client, not a missing key.
        let made = |provider: &Provider| match credentials::pick(provider, &selection, &var) {
            Ok(Pick::File(saved)) => models(provider, Some(&saved.key), env),
            Ok(_) => models(provider, None, env),
            Err(unclear) => models(provider, None, env).map_err(|_| unclear),
        };
        let calls: Vec<(Provider, Result<ModelCalls, String>)> = Provider::ALL
            .into_iter()
            .map(|provider| {
                let calls = made(&provider);
                (provider, calls)
            })
            .collect();
        let router = calls.iter().fold(Router::new(), |router, (provider, calls)| match calls {
            Ok(calls) => router.with(provider.clone(), calls.model.clone()),
            // No client: every call for the provider fails this way, a pinned copy's too.
            Err(why) => {
                let why = why.clone();
                router.lazy(provider.clone(), move || Err(why.clone()))
            }
        });
        let made = |api: Option<Api>| -> Vec<(String, String, Result<ModelCalls, String>)> {
            keys.file
                .endpoints()
                .iter()
                .map(|endpoint| {
                    let calls = endpoint.in_use().and_then(|key| endpoints(endpoint, key, api));
                    (endpoint.host.clone(), endpoint.shown().to_owned(), calls)
                })
                .collect()
        };
        let routed = |router: Router, made: &[(String, String, Result<ModelCalls, String>)]| {
            let clients: HashMap<String, Result<Arc<dyn Model>, String>> = made.iter().map(|(host, _, calls)| (host.clone(), calls.as_ref().map(|c| c.model.clone()).map_err(Clone::clone))).collect();
            router.endpoints(move |host| clients.get(host).cloned().unwrap_or_else(|| Err(no_endpoint(host))))
        };
        let speaking = [Api::Messages, Api::Responses].into_iter().map(|api| (api, routed(router.clone(), &made(Some(api))))).collect();
        let endpoints = made(None);
        let router = routed(router, &endpoints);
        Current { calls, endpoints, router, speaking, picked_from: (selection, env.clone()) }
    }
}

fn fixed(router: Router) -> Arc<dyn Model> {
    router.pinned().unwrap_or_else(|| Arc::new(router))
}

/// [`SettingsModel`] as it was at one moment: a run's clients and the sources of the keys it
/// records come from the same Settings, whatever changes after.
pub struct Pinned {
    model: Arc<dyn Model>,
    speaking: HashMap<Api, Arc<dyn Model>>,
    picked_from: (mirage_core::keys::Selection, HashMap<String, String>),
}

impl Pinned {
    /// Endpoints spoken to in `api`, or in their first API for None.
    pub fn model(&self, api: Option<Api>) -> Arc<dyn Model> {
        match api {
            None => self.model.clone(),
            Some(api) => self.speaking.get(&api).cloned().unwrap_or_else(|| fixed(Router::new())),
        }
    }

    /// Where the key each of `models` sends comes from, by holder; never a key.
    pub fn sources<'m>(&self, models: impl IntoIterator<Item = &'m str>) -> Vec<(String, mirage_core::keys::Source)> {
        let (selection, env) = &self.picked_from;
        credentials::sources(models, selection, &|name| env.get(name).cloned())
    }
}

fn no_endpoint(host: &str) -> String {
    format!("the keys file has no endpoint for {host}: add it in Settings › Accounts")
}

/// One provider's models for the model picker: an API's list, an endpoint's, or a client's own
/// ([`ProviderModels::of`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderModels {
    pub provider: Provider,
    /// Whose credentials listed them; empty when there are none. An endpoint's label or host.
    pub source: String,
    pub list: Result<ModelList, NoList>,
}

impl ProviderModels {
    pub fn of(client: Client, list: Result<ModelList, NoList>) -> ProviderModels {
        ProviderModels { provider: client.provider(), source: client.label().to_owned(), list }
    }

    /// What a picker calls whose models these are: the provider, or the endpoint by its label.
    pub fn name(&self) -> &str {
        match self.provider {
            Provider::Endpoint(_) => &self.source,
            _ => self.provider.label(),
        }
    }

    /// Unique among a picker's lists.
    pub fn key(&self) -> &str {
        self.provider.host().unwrap_or(self.provider.as_str())
    }

    pub fn client(&self) -> Option<Client> {
        Client::ALL.into_iter().find(|client| client.label() == self.source && client.provider() == self.provider)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoList {
    /// The provider has no credentials, so its models can't be called either; the reason names
    /// the key to add. Asking again changes nothing until a key or the environment does.
    NoCredentials(String),
    /// Its model has no list to give (a test's stand-in); its models are called all the same.
    NotListed,
    /// The request for the list failed, which asking again may fix.
    Failed(String),
}

impl NoList {
    pub fn why(&self) -> &str {
        match self {
            NoList::NoCredentials(why) | NoList::Failed(why) => why,
            NoList::NotListed => "this model has no list of models",
        }
    }
}

impl SettingsModel {
    pub fn new(models: Models, endpoints: EndpointModels, keys: &Keys, env: &HashMap<String, String>) -> SettingsModel {
        let current = RwLock::new(Current::of(&models, &endpoints, keys, env));
        SettingsModel { models, endpoints, current }
    }

    /// Where the key `model`'s calls send comes from, under its holder; never a key.
    pub fn key_source(&self, model: &str) -> Option<(String, mirage_core::keys::Source)> {
        let (selection, env) = self.current().picked_from;
        credentials::source(model, &selection, &|name| env.get(name).cloned())
    }

    /// A call in flight finishes where it started.
    pub fn update(&self, keys: &Keys, env: &HashMap<String, String>) {
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = Current::of(&self.models, &self.endpoints, keys, env);
    }

    fn current(&self) -> Current {
        self.current.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Every call as [`SettingsModel::pinned`] fixes it, with endpoints spoken to in `api`.
    pub fn speaking(&self, api: Api) -> Arc<dyn Model> {
        let router = self.current().speaking.remove(&api).unwrap_or_default();
        fixed(router)
    }

    /// Every client as calls go to them now, in each API, with the keys they were made from.
    pub fn pin(&self) -> Pinned {
        let current = self.current();
        let speaking = current.speaking.into_iter().map(|(api, router)| (api, fixed(router))).collect();
        Pinned { model: fixed(current.router), speaking, picked_from: current.picked_from }
    }

    /// Why the endpoint at `host` can't be spoken to in `api`: one it doesn't serve, or no client for it.
    pub fn endpoint_speaks(&self, host: &str, api: Api) -> Option<String> {
        self.current().speaking.get(&api).and_then(|router| router.endpoint(host).err())
    }

    pub fn unavailable(&self, provider: &Provider) -> Option<String> {
        self.current().calls.into_iter().find(|(p, _)| p == provider).and_then(|(_, calls)| calls.err())
    }

    /// Why the endpoint at `host` can't be called: not in the keys file, or its keys name no default.
    pub fn endpoint_unavailable(&self, host: &str) -> Option<String> {
        match self.current().endpoints.into_iter().find(|(h, _, _)| h == host) {
            Some((_, _, calls)) => calls.err(),
            None => Some(no_endpoint(host)),
        }
    }

    /// Each provider and endpoint asked at once: one's failure (or missing key) leaves the others' lists as they
    /// are. The providers come first, then the endpoints in host order.
    pub async fn list(&self) -> Vec<ProviderModels> {
        let current = self.current();
        let providers = current.calls.into_iter().map(|(provider, calls)| (provider, String::new(), calls));
        let endpoints = current.endpoints.into_iter().map(|(host, shown, calls)| (Provider::Endpoint(host), shown, calls));
        let asked: Vec<_> = providers
            .chain(endpoints)
            .map(|(provider, shown, calls)| {
                let task = tokio::spawn(async move {
                    match calls {
                        Err(why) => (shown, Err(NoList::NoCredentials(why))),
                        Ok(ModelCalls { client: None, .. }) => (shown, Err(NoList::NotListed)),
                        Ok(ModelCalls { client: Some(client), .. }) => (client.source(), client.list_models().await.map_err(|e| NoList::Failed(e.to_string()))),
                    }
                });
                (provider, task)
            })
            .collect();
        let mut lists = Vec::with_capacity(asked.len());
        for (provider, task) in asked {
            let (source, list) = task.await.unwrap_or_else(|e| (String::new(), Err(NoList::Failed(format!("listing stopped: {e}")))));
            lists.push(ProviderModels { provider, source, list });
        }
        lists
    }
}

#[async_trait]
impl Model for SettingsModel {
    async fn generate(&self, request: &Request) -> Result<Response, mirage_model::Error> {
        let router = self.current().router;
        router.generate(request).await
    }

    /// Every provider's client as calls go to it now, fixed: a run with a GPT subject and a
    /// Claude judge keeps both when a key or the shell's credentials change. A provider with no
    /// credentials stays one whose calls fail the same way, so a key arriving mid-run doesn't
    /// start answering half of it.
    fn pinned(&self) -> Option<Arc<dyn Model>> {
        self.current().router.pinned()
    }

    fn provenance_for(&self, model: &str) -> ModelProvenance {
        self.current().router.provenance_for(model)
    }

    async fn levels(&self, model: &str) -> Option<mirage_model::Levels> {
        let router = self.current().router;
        router.levels(model).await
    }

    async fn route(&self, model: &str) -> Option<mirage_model::Route> {
        let router = self.current().router;
        router.route(model).await
    }
}

pub struct SearchLive {
    web: Web,
    inner: RwLock<PinnedSearch>,
}

#[derive(Clone)]
pub(super) struct PinnedSearch {
    pub search: Search,
    pub web: Arc<dyn Live>,
    source: Option<Source>,
}

impl PinnedSearch {
    pub fn key(&self) -> Option<(String, Source)> {
        Some((self.search.provider().key()?.as_str().to_owned(), self.source.clone()?))
    }
}

impl SearchLive {
    pub(super) fn new(web: Web, (search, source): (Search, Option<Source>)) -> SearchLive {
        let inner = RwLock::new(PinnedSearch { web: web(search.clone()), search, source });
        SearchLive { web, inner }
    }

    pub(super) fn set(&self, (search, source): (Search, Option<Source>)) {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        // Keep the client's cookies when only the name of the key changes.
        if inner.search != search {
            inner.web = (self.web)(search.clone());
            inner.search = search;
        }
        inner.source = source;
    }

    pub fn search(&self) -> Search {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).search.clone()
    }

    pub(super) fn pinned(&self) -> PinnedSearch {
        super::read(&self.inner)
    }

    fn current(&self) -> Arc<dyn Live> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).web.clone()
    }
}

impl Live for SearchLive {
    fn search<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<Vec<SearchHit>, LiveError>> {
        let live = self.current();
        Box::pin(async move { live.search(query).await })
    }

    fn search_record<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<SearchRecord, LiveError>> {
        let live = self.current();
        Box::pin(async move { live.search_record(query).await })
    }

    fn provider(&self) -> Option<SearchProvider> {
        self.current().provider()
    }

    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, PageRecord> {
        let live = self.current();
        Box::pin(async move { live.fetch(url).await })
    }
}

pub struct GatewayEngine {
    client: Client,
    engine: RwLock<Option<Arc<dyn Engine>>>,
}

impl GatewayEngine {
    pub fn of(client: Client) -> GatewayEngine {
        GatewayEngine { client, engine: RwLock::new(None) }
    }

    pub fn set(&self, engine: Option<Arc<dyn Engine>>) {
        *self.engine.write().unwrap_or_else(|e| e.into_inner()) = engine;
    }
}

/// Set together when a gateway starts and let go together when it stops, so no turn of either
/// client runs on a gateway that is gone.
pub struct ClientEngines(Vec<(Arc<GatewayEngine>, ClientEngine)>);

impl ClientEngines {
    pub fn new(claude_code: ClientEngine, codex: ClientEngine) -> ClientEngines {
        ClientEngines(vec![(Arc::new(GatewayEngine::of(Client::ClaudeCode)), claude_code), (Arc::new(GatewayEngine::of(Client::Codex)), codex)])
    }

    pub fn named(&self) -> impl Iterator<Item = (String, Arc<dyn Engine>)> + '_ {
        self.0.iter().map(|(holder, _)| (holder.client.name().to_owned(), holder.clone() as Arc<dyn Engine>))
    }

    /// Whether it has one now is the `bool`. A run's samples go through it as a chat's turns do.
    pub fn engine(&self, client: Client) -> (Arc<dyn Engine>, bool) {
        let holder = self.0.iter().map(|(holder, _)| holder).find(|holder| holder.client == client).expect("every client has an engine");
        let ready = holder.engine.read().unwrap_or_else(|e| e.into_inner()).is_some();
        (holder.clone() as Arc<dyn Engine>, ready)
    }

    pub fn clear(&self) {
        for (holder, _) in &self.0 {
            holder.set(None);
        }
    }

    pub fn start(&self, handle: &GatewayHandle, home: &Path, env: &HashMap<String, String>) {
        for (holder, make) in &self.0 {
            holder.set(Some(make(handle, home, env)));
        }
    }
}

#[async_trait]
impl Engine for GatewayEngine {
    fn check_model(&self, model: &str) -> Option<String> {
        self.client.check_model(model)
    }

    /// Only while the gateway runs: the engine that knows the client's environment is made with it.
    fn forget(&self, turns: &[serde_json::Map<String, serde_json::Value>]) {
        if let Some(engine) = self.engine.read().unwrap_or_else(|e| e.into_inner()).clone() {
            engine.forget(turns);
        }
    }

    async fn turn(&self, ctx: TurnContext, on_message: OnMessage<'_>) -> Result<Turn, TurnError> {
        let engine = self.engine.read().unwrap_or_else(|e| e.into_inner()).clone();
        match engine {
            Some(engine) => engine.turn(ctx, on_message).await,
            None => Err(TurnError::new(
                self.client.error_kind(),
                format!("the gateway isn't running, and {} turns go through it: resume it from {}, or fix its ports in Settings", self.client.label(), crate::tray::TRAY),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use mirage_core::store::BraveResult;

    use super::*;

    #[test]
    fn what_a_deleted_chat_left_is_forgotten_by_the_engine_behind_the_gateway() {
        struct Counting(std::sync::atomic::AtomicUsize);
        #[async_trait::async_trait]
        impl Engine for Counting {
            fn forget(&self, turns: &[serde_json::Map<String, serde_json::Value>]) {
                self.0.fetch_add(turns.len(), std::sync::atomic::Ordering::Relaxed);
            }

            async fn turn(&self, _: TurnContext, _: OnMessage<'_>) -> Result<Turn, TurnError> {
                unreachable!("no turn runs")
            }
        }
        let (holder, inner) = (GatewayEngine::of(Client::ClaudeCode), Arc::new(Counting(Default::default())));
        holder.forget(&[Default::default()]);
        holder.set(Some(inner.clone()));
        holder.forget(&[Default::default(), Default::default()]);
        assert_eq!(inner.0.load(std::sync::atomic::Ordering::Relaxed), 2, "while the gateway runs");
    }

    /// Brave's own results, which only a search's record carries.
    struct Brave;

    impl Live for Brave {
        fn search<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Vec<SearchHit>, LiveError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn search_record<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<SearchRecord, LiveError>> {
            let brave = BraveResult { title: Some("t".into()), url: Some("https://e.com".into()), description: None, extra_snippets: Vec::new(), page_age: None };
            Box::pin(async move { Ok(SearchRecord { brave: Some(vec![brave]), ..SearchRecord::new(query, Vec::new()) }) })
        }
        fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, PageRecord> {
            Box::pin(async move { PageRecord::status(url, 404) })
        }
        fn provider(&self) -> Option<SearchProvider> {
            Some(SearchProvider::Brave)
        }
    }

    #[test]
    fn two_names_for_the_same_search_key_keep_their_own_sources() {
        let pick = |name: &str| (Search::Brave(Some("same".into())), Some(Source::File(name.into())));
        let live = SearchLive::new(Arc::new(|_| Arc::new(Brave)), pick("first"));
        let first = live.pinned();
        live.set(pick("second"));
        let second = live.pinned();
        assert!(Arc::ptr_eq(&first.web, &second.web));
        assert_eq!(first.key(), Some(("brave".into(), Source::File("first".into()))));
        assert_eq!(second.key(), Some(("brave".into(), Source::File("second".into()))));
    }

    #[tokio::test]
    async fn the_settings_search_passes_on_braves_own_results_and_says_whose_it_is() {
        let live = SearchLive::new(Arc::new(|_| Arc::new(Brave) as Arc<dyn Live>), (Search::Brave(None), None));
        let record = live.search_record("q").await.unwrap();
        assert_eq!(record.brave.map(|b| b.len()), Some(1), "the neutral profile's search shows these");
        assert_eq!(live.provider(), Some(SearchProvider::Brave));
    }
}
