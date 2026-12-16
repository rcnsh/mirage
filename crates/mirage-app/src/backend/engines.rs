//! What the engine calls out to, swappable while the app runs: the model client (keys and the
//! shell's credentials arrive after launch, and Settings can change them), the live web (the
//! search Settings picks, and its key), and the Claude Code engine (its gateway restarts when a port changes).

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use mirage_chat::{ClaudeCodeEngine, Engine, OnMessage, Turn, TurnContext, TurnError};
use mirage_core::live::BoxFuture;
use mirage_core::{Live, LiveError, PageRecord, Search, SearchHit, WebLive};
use mirage_model::{Auth, Client, ClientConfig, Model, ModelList, Request, Response};

/// The Anthropic API, where a key from Settings goes.
pub const API_URL: &str = "https://api.anthropic.com";

/// The client every model call goes through: the Anthropic key from Settings when there is one
/// (sent to the API), else the credentials in the shell's environment.
pub struct SettingsModel {
    client: RwLock<Result<Client, String>>,
}

impl SettingsModel {
    pub fn new(key: Option<&str>, env: &HashMap<String, String>) -> SettingsModel {
        SettingsModel { client: RwLock::new(client_for(key, env)) }
    }

    pub fn update(&self, key: Option<&str>, env: &HashMap<String, String>) {
        *self.client.write().unwrap_or_else(|e| e.into_inner()) = client_for(key, env);
    }

    fn current(&self) -> Result<Client, String> {
        self.client.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The models these credentials can use, and where the list came from, for the model picker.
    pub async fn list(&self) -> Result<(ModelList, String), String> {
        let client = self.current()?;
        let source = match &client.config().auth {
            Auth::ApiKey(_) if client.config().base_url == API_URL => "your Anthropic API key".to_owned(),
            _ if client.config().base_url == API_URL => "your Claude subscription".to_owned(),
            _ => client.config().base_url.trim_start_matches("https://").trim_start_matches("http://").to_owned(),
        };
        let list = client.list_models().await.map_err(|e| e.to_string())?;
        Ok((list, source))
    }
}

/// The client for `key`, else the one `env` describes.
pub fn client_for(key: Option<&str>, env: &HashMap<String, String>) -> Result<Client, String> {
    let config = match key.map(str::trim).filter(|k| !k.is_empty()) {
        Some(key) => ClientConfig::new(API_URL, Auth::ApiKey(key.to_owned())),
        None => ClientConfig::from_vars(|name| env.get(name).cloned()).map_err(|e| format!("{e} (or save an Anthropic API key in Settings)"))?,
    };
    Client::new(config).map_err(|e| e.to_string())
}

#[async_trait]
impl Model for SettingsModel {
    async fn generate(&self, request: &Request) -> Result<Response, mirage_model::Error> {
        match self.current() {
            Ok(client) => client.generate(request).await,
            Err(e) => Err(mirage_model::Error::Config(e)),
        }
    }
}

/// The live web on the search in use now ([`crate::settings::Settings::search`]).
pub struct SearchLive {
    inner: RwLock<(Search, Arc<WebLive>)>,
}

impl SearchLive {
    pub fn new(search: Search) -> SearchLive {
        SearchLive { inner: RwLock::new((search.clone(), Arc::new(WebLive::new(search)))) }
    }

    /// Searches with `search` from now on (a search already running finishes on the old one).
    pub fn set(&self, search: Search) {
        let mut inner = self.inner.write().unwrap_or_else(|e| e.into_inner());
        // The keyless client holds cookies an engine set; keep it while nothing changes.
        if inner.0 != search {
            *inner = (search.clone(), Arc::new(WebLive::new(search)));
        }
    }

    pub fn search(&self) -> Search {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).0.clone()
    }

    fn current(&self) -> Arc<WebLive> {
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
    engine: RwLock<Option<Arc<ClaudeCodeEngine>>>,
}

impl GatewayClaudeCode {
    pub fn set(&self, engine: Option<ClaudeCodeEngine>) {
        *self.engine.write().unwrap_or_else(|e| e.into_inner()) = engine.map(Arc::new);
    }
}

#[async_trait]
impl Engine for GatewayClaudeCode {
    fn check_model(&self, model: &str) -> Option<String> {
        (!model.starts_with("anthropic/")).then(|| format!("the Claude Code engine runs Claude models only, not '{model}'"))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_settings_key_goes_to_the_api_and_otherwise_the_shell_decides() {
        let env: HashMap<String, String> = [("ANTHROPIC_BASE_URL", "http://127.0.0.1:9999"), ("ANTHROPIC_AUTH_TOKEN", "tok")].into_iter().map(|(k, v)| (k.into(), v.into())).collect();
        let c = client_for(Some("sk-test"), &env).unwrap();
        assert_eq!(c.config().base_url, API_URL);
        assert!(matches!(c.config().auth, Auth::ApiKey(_)));
        let c = client_for(None, &env).unwrap();
        assert_eq!(c.config().base_url, "http://127.0.0.1:9999");
        assert!(matches!(c.config().auth, Auth::Bearer(_)));
        assert!(client_for(None, &HashMap::new()).unwrap_err().contains("Settings"));
    }
}
