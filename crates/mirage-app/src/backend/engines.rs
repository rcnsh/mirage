//! What the engine calls out to, swappable while the app runs: the model clients (keys and the
//! shell's credentials arrive after launch, and Settings can change them), the live web (the
//! search Settings picks, and its key), and the engines whose turns run through the gateway
//! (which restarts when a port changes).
//!
//! Each holds what is in use now and asks the engine's [`Outside`](super::Outside) for the next
//! one: a provider's model for its key and an environment, a web for a search, an engine for a
//! gateway that started. None of them builds a client itself.
//!
//! A run must not change clients halfway, so each can be pinned: [`SettingsModel`]'s
//! `Model::pinned` is every provider's client as it would be called now, and
//! [`SearchLive::pinned`] the search in use now, which a run keeps whatever Settings or the keys
//! do while it runs.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use mirage_chat::{ClaudeCodeEngine, CodexEngine, Engine, Harness, JudgeClient, OnMessage, Turn, TurnContext, TurnError};
use mirage_core::live::BoxFuture;
use mirage_core::{Live, LiveError, PageRecord, Search, SearchHit};
use mirage_gateway::GatewayHandle;
use mirage_model::{Model, ModelList, ModelProvenance, Provider, Request, Response, Router};

use super::outside::{ClientEngine, ModelCalls, Models, Web};
use crate::settings::{KeyKind, Keys};

/// The model every model call goes through, whichever provider's model it names: a router over
/// one client per provider ([`Provider::ALL`]), each the one [`Models`] gives for that provider's
/// key from Settings when there is one (sent to the provider's own API), else for its credentials
/// in the shell's environment. A provider with neither has no client, and a call to one of its
/// models fails saying which key to add; the other providers' models are called all the same.
pub struct SettingsModel {
    models: Models,
    /// Where each provider's calls go now, or why they can't.
    current: RwLock<Current>,
}

#[derive(Clone)]
struct Current {
    calls: Vec<(Provider, Result<ModelCalls, String>)>,
    /// The same as one model: each provider's calls to its model, or to its failure.
    router: Router,
}

impl Current {
    fn of(models: &Models, keys: &Keys, env: &HashMap<String, String>) -> Current {
        let calls: Vec<(Provider, Result<ModelCalls, String>)> = Provider::ALL.into_iter().map(|provider| (provider, models(provider, keys.get(KeyKind::for_provider(provider)), env))).collect();
        let router = calls.iter().fold(Router::new(), |router, (provider, calls)| match calls {
            Ok(calls) => router.with(*provider, calls.model.clone()),
            // No client: every call for the provider fails this way, a pinned copy's too.
            Err(why) => {
                let why = why.clone();
                router.lazy(*provider, move || Err(why.clone()))
            }
        });
        Current { calls, router }
    }
}

/// A client whose chat turns mirage runs (`mirage_chat`'s Claude Code and Codex engines). Each
/// signs in for itself and runs its own provider's models, so a chat on one is picked from the
/// models that client says it offers, never from an API's list asked with mirage's credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatClient {
    ClaudeCode,
    Codex,
}

impl ChatClient {
    pub const ALL: [ChatClient; 2] = [ChatClient::ClaudeCode, ChatClient::Codex];

    /// The client's name, which is also where its list is said to come from.
    pub fn label(self) -> &'static str {
        match self {
            ChatClient::ClaudeCode => "Claude Code",
            ChatClient::Codex => "Codex",
        }
    }

    /// The one provider whose models it runs.
    pub fn provider(self) -> Provider {
        match self {
            ChatClient::ClaudeCode => Provider::Anthropic,
            ChatClient::Codex => Provider::OpenAi,
        }
    }

    /// The client as a judge (`mirage_chat::judge`).
    pub fn judge(self) -> JudgeClient {
        match self {
            ChatClient::ClaudeCode => JudgeClient::ClaudeCode,
            ChatClient::Codex => JudgeClient::Codex,
        }
    }

    /// The client `judge` is.
    pub fn of_judge(judge: JudgeClient) -> ChatClient {
        match judge {
            JudgeClient::ClaudeCode => ChatClient::ClaudeCode,
            JudgeClient::Codex => ChatClient::Codex,
        }
    }

    /// The client behind a judging `engine`, or none for the API.
    pub fn of_engine(engine: mirage_eval::judges::JudgeEngine) -> Option<ChatClient> {
        JudgeClient::of(engine).map(ChatClient::of_judge)
    }
}

/// One provider's models for the model picker: where the list came from, and the list or why
/// there is none. A client's own list of the models it runs is one too ([`ProviderModels::of`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderModels {
    pub provider: Provider,
    /// Whose credentials listed them ("your OpenAI API key", a proxy's address); empty when
    /// there are none.
    pub source: String,
    pub list: Result<ModelList, NoList>,
}

impl ProviderModels {
    /// The models `client` offers, or why it listed none: its provider's, from the client itself.
    pub fn of(client: ChatClient, list: Result<ModelList, NoList>) -> ProviderModels {
        ProviderModels { provider: client.provider(), source: client.label().to_owned(), list }
    }

    /// The client whose own list this is, when it is one's and not an API's.
    pub fn client(&self) -> Option<ChatClient> {
        ChatClient::ALL.into_iter().find(|client| client.label() == self.source && client.provider() == self.provider)
    }
}

/// Why a provider's models couldn't be listed.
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
    pub fn new(models: Models, keys: &Keys, env: &HashMap<String, String>) -> SettingsModel {
        let current = RwLock::new(Current::of(&models, keys, env));
        SettingsModel { models, current }
    }

    /// Each provider's calls go where its key in `keys` and `env` say from now on (a call in
    /// flight finishes where it started).
    pub fn update(&self, keys: &Keys, env: &HashMap<String, String>) {
        *self.current.write().unwrap_or_else(|e| e.into_inner()) = Current::of(&self.models, keys, env);
    }

    fn current(&self) -> Current {
        self.current.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Why `provider`'s models can't be called now (no key saved and no credentials in the
    /// shell: the reason names both); `None` when they can.
    pub fn unavailable(&self, provider: Provider) -> Option<String> {
        self.current().calls.into_iter().find(|(p, _)| *p == provider).and_then(|(_, calls)| calls.err())
    }

    /// Every provider's models, for the model picker, each asked of its own client at once: one
    /// provider's failure (or its missing key) leaves the others' lists as they are.
    pub async fn list(&self) -> Vec<ProviderModels> {
        let asked: Vec<_> = self
            .current()
            .calls
            .into_iter()
            .map(|(provider, calls)| {
                tokio::spawn(async move {
                    let (source, list) = match calls {
                        Err(why) => (String::new(), Err(NoList::NoCredentials(why))),
                        Ok(ModelCalls { client: None, .. }) => (String::new(), Err(NoList::NotListed)),
                        Ok(ModelCalls { client: Some(client), .. }) => (client.source(), client.list_models().await.map_err(|e| NoList::Failed(e.to_string()))),
                    };
                    ProviderModels { provider, source, list }
                })
            })
            .collect();
        let mut lists = Vec::with_capacity(asked.len());
        for (provider, task) in Provider::ALL.into_iter().zip(asked) {
            lists.push(task.await.unwrap_or_else(|e| ProviderModels { provider, source: String::new(), list: Err(NoList::Failed(format!("listing stopped: {e}"))) }));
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

/// An engine whose turns run through the gateway (Claude Code's or Codex's, a real client that
/// calls its API on a connection the gateway lends the turn), on whichever gateway runs now. The
/// engine's [`Outside`](super::Outside) makes a new one for each gateway that starts; a turn
/// while none runs fails and says why.
pub struct GatewayEngine {
    /// The engine's name, as chats record it.
    name: &'static str,
    /// The client whose turns these are, as the failure names it.
    client: &'static str,
    /// The error type a turn fails with while no gateway runs: the engine's own.
    error: &'static str,
    /// Why the engine can't run a model, if it can't.
    check: fn(&str) -> Option<String>,
    engine: RwLock<Option<Arc<dyn Engine>>>,
}

impl GatewayEngine {
    /// The holder for `E`'s engine, whose client a failure calls `client`.
    pub fn of<E: Harness>(client: &'static str) -> GatewayEngine {
        GatewayEngine { name: E::NAME, client, error: E::ERROR, check: E::model_problem, engine: RwLock::new(None) }
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    pub fn set(&self, engine: Option<Arc<dyn Engine>>) {
        *self.engine.write().unwrap_or_else(|e| e.into_inner()) = engine;
    }
}

/// The chat engines whose turns run through the gateway, each with the function that makes its
/// engine for a gateway that starts: Claude Code's and Codex's. They are set together when a
/// gateway starts and let go together when it stops, so no turn of either runs on a gateway that
/// is gone. Another client's engine is one more entry in [`ClientEngines::new`].
pub struct ClientEngines(Vec<(Arc<GatewayEngine>, ClientEngine)>);

impl ClientEngines {
    pub fn new(claude_code: ClientEngine, codex: ClientEngine) -> ClientEngines {
        ClientEngines(vec![(Arc::new(GatewayEngine::of::<ClaudeCodeEngine>("Claude Code")), claude_code), (Arc::new(GatewayEngine::of::<CodexEngine>("Codex")), codex)])
    }

    /// Each engine under the name chats record, for the chat service.
    pub fn named(&self) -> impl Iterator<Item = (String, Arc<dyn Engine>)> + '_ {
        self.0.iter().map(|(holder, _)| (holder.name().to_owned(), holder.clone() as Arc<dyn Engine>))
    }

    /// The engine named `name` (as chats record it), whatever gateway it runs on now, and whether it has one:
    /// a run's samples go through it as a chat's turns do.
    pub fn engine(&self, name: &str) -> Option<(Arc<dyn Engine>, bool)> {
        self.0.iter().find(|(holder, _)| holder.name() == name).map(|(holder, _)| {
            let ready = holder.engine.read().unwrap_or_else(|e| e.into_inner()).is_some();
            (holder.clone() as Arc<dyn Engine>, ready)
        })
    }

    /// Lets every engine go: a turn started from here on fails saying the gateway isn't running.
    pub fn clear(&self) {
        for (holder, _) in &self.0 {
            holder.set(None);
        }
    }

    /// Makes every engine for the gateway behind `handle`.
    pub fn start(&self, handle: &GatewayHandle, home: &Path, env: &HashMap<String, String>) {
        for (holder, make) in &self.0 {
            holder.set(Some(make(handle, home, env)));
        }
    }
}

#[async_trait]
impl Engine for GatewayEngine {
    fn check_model(&self, model: &str) -> Option<String> {
        (self.check)(model)
    }

    async fn turn(&self, ctx: TurnContext, on_message: OnMessage<'_>) -> Result<Turn, TurnError> {
        let engine = self.engine.read().unwrap_or_else(|e| e.into_inner()).clone();
        match engine {
            Some(engine) => engine.turn(ctx, on_message).await,
            None => Err(TurnError::new(self.error, format!("the gateway isn't running, and {} turns go through it: resume it from {}, or fix its ports in Settings", self.client, crate::tray::TRAY))),
        }
    }
}
