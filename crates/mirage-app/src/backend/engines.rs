//! What the engine calls out to, swappable while the app runs: the model client (keys and the
//! shell's credentials arrive after launch, and Settings can change them), the live web (the
//! search Settings picks, and its key), and the Claude Code engine (its gateway restarts when a port changes).
//!
//! Each holds what is in use now and asks the engine's [`Outside`](super::Outside) for the next
//! one: a model for a key and an environment, a web for a search, an engine for a gateway that
//! started. None of them builds a client itself.
//!
//! A run must not change clients halfway, so each can be pinned: [`SettingsModel`]'s
//! `Model::pinned` is the client it would call now, and [`SearchLive::pinned`] the search in use
//! now, which a run keeps whatever Settings or the keys do while it runs.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use mirage_chat::{Engine, OnMessage, Turn, TurnContext, TurnError};
use mirage_core::live::BoxFuture;
use mirage_core::{Live, LiveError, PageRecord, Search, SearchHit};
use mirage_model::names::API_URL;
use mirage_model::{Auth, Model, ModelList, ModelProvenance, Request, Response};

use super::outside::{ModelCalls, Models, Web};

/// The client every model call goes through: the one [`Models`] gives for the Anthropic key from
/// Settings when there is one (sent to the API), else for the credentials in the shell's
/// environment.
pub struct SettingsModel {
    models: Models,
    /// Where calls go now, or why they can't.
    current: RwLock<Result<ModelCalls, String>>,
}

impl SettingsModel {
    pub fn new(models: Models, key: Option<&str>, env: &HashMap<String, String>) -> SettingsModel {
        let current = RwLock::new(models(key, env));
        SettingsModel { models, current }
    }

    /// Calls go where `key` and `env` say from now on (a call in flight finishes where it started).
    pub fn update(&self, key: Option<&str>, env: &HashMap<String, String>) {
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = (self.models)(key, env);
    }

    fn current(&self) -> Result<ModelCalls, String> {
        self.current.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The models these credentials can use, and where the list came from, for the model picker.
    pub async fn list(&self) -> Result<(ModelList, String), String> {
        let Some(client) = self.current()?.client else { return Err("this model has no list of models".into()) };
        let source = match &client.config().auth {
            Auth::ApiKey(_) if client.config().base_url == API_URL => "your Anthropic API key".to_owned(),
            _ if client.config().base_url == API_URL => "your Claude subscription".to_owned(),
            _ => client.config().base_url.trim_start_matches("https://").trim_start_matches("http://").to_owned(),
        };
        let list = client.list_models().await.map_err(|e| e.to_string())?;
        Ok((list, source))
    }
}

#[async_trait]
impl Model for SettingsModel {
    async fn generate(&self, request: &Request) -> Result<Response, mirage_model::Error> {
        match self.current() {
            Ok(calls) => calls.model.generate(request).await,
            Err(e) => Err(mirage_model::Error::Config(e)),
        }
    }

    /// The client calls go to now, fixed: a run keeps it when the key or the shell's credentials
    /// change. With no credentials, a model that fails every call the same way, so keys arriving
    /// mid-run don't start answering half of it.
    fn pinned(&self) -> Option<Arc<dyn Model>> {
        Some(match self.current() {
            Ok(calls) => calls.model.pinned().unwrap_or(calls.model),
            Err(e) => Arc::new(Unconfigured(e)),
        })
    }

    fn provenance(&self) -> ModelProvenance {
        self.current().map_or_else(|_| ModelProvenance::unknown(), |calls| calls.model.provenance())
    }

    fn provenance_for(&self, model: &str) -> ModelProvenance {
        self.current().map_or_else(|_| ModelProvenance::unknown(), |calls| calls.model.provenance_for(model))
    }
}

/// A model with no credentials: every call fails saying why.
struct Unconfigured(String);

#[async_trait]
impl Model for Unconfigured {
    async fn generate(&self, _request: &Request) -> Result<Response, mirage_model::Error> {
        Err(mirage_model::Error::Config(self.0.clone()))
    }
}

/// The live web on the search in use now ([`crate::settings::Settings::search`]), made by [`Web`].
pub struct SearchLive {
    web: Web,
    inner: RwLock<(Search, Arc<dyn Live>)>,
}

impl SearchLive {
    pub fn new(web: Web, search: Search) -> SearchLive {
        let inner = RwLock::new((search.clone(), web(search)));
        SearchLive { web, inner }
    }

    /// Searches with `search` from now on (a search already running finishes on the old one).
    pub fn set(&self, search: Search) {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        // The keyless client holds cookies an engine set; keep it while nothing changes.
        if inner.0 != search {
            *inner = (search.clone(), (self.web)(search));
        }
    }

    pub fn search(&self) -> Search {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).0.clone()
    }

    /// The search in use now and its web, fixed: what a run searches with from start to end,
    /// whatever Settings or the keys change while it runs.
    pub fn pinned(&self) -> (Search, Arc<dyn Live>) {
        let inner = self.inner.read().unwrap_or_else(|e| e.into_inner());
        (inner.0.clone(), inner.1.clone())
    }

    fn current(&self) -> Arc<dyn Live> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).1.clone()
    }
}

impl Live for SearchLive {
    fn search<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<Vec<SearchHit>, LiveError>> {
        let live = self.current();
        Box::pin(async move { live.search(query).await })
    }

    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, PageRecord> {
        let live = self.current();
        Box::pin(async move { live.fetch(url).await })
    }
}

/// The Claude Code engine on whichever gateway runs now; a turn while none does fails and says why.
#[derive(Default)]
pub struct GatewayClaudeCode {
    engine: RwLock<Option<Arc<dyn Engine>>>,
}

impl GatewayClaudeCode {
    pub fn set(&self, engine: Option<Arc<dyn Engine>>) {
        *self.engine.write().unwrap_or_else(|e| e.into_inner()) = engine;
    }
}

#[async_trait]
impl Engine for GatewayClaudeCode {
    fn check_model(&self, model: &str) -> Option<String> {
        mirage_chat::claude_code::check_model(model)
    }

    async fn turn(&self, ctx: TurnContext, on_message: OnMessage<'_>) -> Result<Turn, TurnError> {
        let engine = self.engine.read().unwrap_or_else(|e| e.into_inner()).clone();
        match engine {
            Some(engine) => engine.turn(ctx, on_message).await,
            None => {
                Err(TurnError::new("ClaudeCodeError", format!("the gateway isn't running, and Claude Code turns go through it: resume it from {}, or fix its ports in Settings", crate::tray::TRAY)))
            }
        }
    }
}
