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
use mirage_core::{Fetcher, Live, LiveError, PageRecord, Search, SearchHit, SearchProvider, SearchRecord};
use mirage_gateway::GatewayHandle;
use mirage_model::{Api, Model, ModelList, ModelProvenance, Provider, Request, Response};

use mirage_chat::start::LiveWeb;
use mirage_eval::credentials::{Calls, Clients, Made};

use super::outside::{ClientEngine, EndpointModels, ModelCalls, Models, Web};
use crate::settings::Keys;

/// The clients the keys in Settings give now ([`Clients`]), replaced whenever a key or the environment changes. A
/// provider with no credentials has no client: a call to one of its models fails saying which key to add, and the
/// others' are called all the same.
pub struct SettingsModel {
    models: Models,
    endpoints: EndpointModels,
    current: RwLock<Arc<Clients<ModelCalls>>>,
}

/// Each provider's client is made as the keys change, so the first call of a run or chat doesn't make one.
fn made(models: &Models, endpoints: &EndpointModels, keys: &Keys, env: &HashMap<String, String>) -> Arc<Clients<ModelCalls>> {
    let clients = Clients::new(keys.selection(), env.clone(), models.clone(), endpoints.clone());
    for provider in Provider::ALL {
        let _ = clients.provider(&provider);
    }
    Arc::new(clients)
}

impl Made for ModelCalls {
    fn model(&self) -> Arc<dyn Model> {
        self.model.clone()
    }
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
        let current = RwLock::new(made(&models, &endpoints, keys, env));
        SettingsModel { models, endpoints, current }
    }

    /// A call in flight finishes where it started.
    pub fn update(&self, keys: &Keys, env: &HashMap<String, String>) {
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = made(&self.models, &self.endpoints, keys, env);
    }

    /// Every client as calls go to them now, in each API, with the keys they were made from: a run's calls and
    /// the sources of the keys it records come from the same Settings, whatever changes after.
    pub fn pin(&self) -> Arc<Clients<ModelCalls>> {
        self.current.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn unavailable(&self, provider: &Provider) -> Option<String> {
        self.pin().provider(provider).err()
    }

    /// Each provider and endpoint asked at once: one's failure (or missing key) leaves the others' lists as they
    /// are. The providers come first, then the endpoints in host order.
    pub async fn list(&self) -> Vec<ProviderModels> {
        let current = self.pin();
        let providers = Provider::ALL.into_iter().map(|provider| (provider.clone(), String::new(), current.provider(&provider)));
        let endpoints = current.keys().endpoints().iter().map(|endpoint| (Provider::Endpoint(endpoint.host.clone()), endpoint.shown().to_owned(), current.endpoint(&endpoint.host, None)));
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

impl Calls for SettingsModel {
    fn model(&self, api: Option<Api>) -> Arc<dyn Model> {
        self.pin().model(api)
    }

    fn api(&self, model: &str) -> Result<(), String> {
        self.pin().api(model)
    }

    fn speaks(&self, model: &str, api: Option<Api>) -> Result<(), String> {
        self.pin().speaks(model, api)
    }

    fn source(&self, model: &str) -> Option<(String, Source)> {
        self.pin().source(model)
    }
}

#[async_trait]
impl Model for SettingsModel {
    async fn generate(&self, request: &Request) -> Result<Response, mirage_model::Error> {
        Calls::model(self, None).generate(request).await
    }

    /// Every provider's client as calls go to it now, fixed: a run with a GPT subject and a
    /// Claude judge keeps both when a key or the shell's credentials change. A provider with no
    /// credentials stays one whose calls fail the same way, so a key arriving mid-run doesn't
    /// start answering half of it.
    fn pinned(&self) -> Option<Arc<dyn Model>> {
        Calls::model(self, None).pinned()
    }

    fn provenance_for(&self, model: &str) -> ModelProvenance {
        Calls::model(self, None).provenance_for(model)
    }

    async fn levels(&self, model: &str) -> Option<mirage_model::Levels> {
        Calls::model(self, None).levels(model).await
    }

    async fn route(&self, model: &str) -> Option<mirage_model::Route> {
        Calls::model(self, None).route(model).await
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

    /// As a run answers its misses from it.
    pub fn live(&self) -> LiveWeb {
        LiveWeb { live: self.web.clone(), search: self.search.provider(), key: self.source.clone() }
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

    fn fetch_by<'a>(&'a self, url: &'a str, fetcher: Fetcher) -> BoxFuture<'a, PageRecord> {
        let live = self.current();
        Box::pin(async move { live.fetch_by(url, fetcher).await })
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

    fn held(&self) -> Option<Arc<dyn Engine>> {
        self.engine.read().unwrap_or_else(|e| e.into_inner()).clone()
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
        let ready = holder.held().is_some();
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
        if let Some(engine) = self.held() {
            engine.forget(turns);
        }
    }

    async fn levels(&self, model: &str) -> Option<mirage_model::Levels> {
        self.held()?.levels(model).await
    }

    async fn turn(&self, ctx: TurnContext, on_message: OnMessage<'_>) -> Result<Turn, TurnError> {
        match self.held() {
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

            async fn levels(&self, _model: &str) -> Option<mirage_model::Levels> {
                None
            }
        }
        let (holder, inner) = (GatewayEngine::of(Client::ClaudeCode), Arc::new(Counting(Default::default())));
        holder.forget(&[Default::default()]);
        holder.set(Some(inner.clone()));
        holder.forget(&[Default::default(), Default::default()]);
        assert_eq!(inner.0.load(std::sync::atomic::Ordering::Relaxed), 2, "while the gateway runs");
    }

    #[tokio::test]
    async fn a_client_runs_and_chats_with_the_levels_its_own_list_gives() {
        struct Listing;
        #[async_trait::async_trait]
        impl Engine for Listing {
            async fn levels(&self, _: &str) -> Option<mirage_model::Levels> {
                Some(mirage_model::Levels::new(&["low", "turbo"], Some("low"), "Codex's model list"))
            }

            async fn turn(&self, _: TurnContext, _: OnMessage<'_>) -> Result<Turn, TurnError> {
                unreachable!("no turn runs")
            }
        }
        let model = "openai/gpt-6-luna";
        let holder = Arc::new(GatewayEngine::of(Client::Codex));
        assert_eq!(holder.levels(model).await, None, "nobody to ask while the gateway is stopped");
        holder.set(Some(Arc::new(Listing)));
        let subject = mirage_chat::EngineSubject::new(holder, Client::Codex);
        let level = async |asked: &str| mirage_model::reasoning::level(model, &asked.parse().unwrap(), mirage_model::Origin::Codex, mirage_eval::ClientSubject::levels(&subject, model)).await;
        assert_eq!((level("default").await, level("turbo").await), (Ok(Some("low".to_owned())), Ok(Some("turbo".to_owned()))));
        assert!(level("max").await.is_err_and(|why| why.contains("its levels are low, turbo")), "mirage's table has it, but this Codex doesn't");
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
