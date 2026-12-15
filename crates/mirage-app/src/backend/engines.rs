//! What the engine calls out to, swappable while the app runs: the model client (keys and the
//! shell's credentials arrive after launch, and Settings can change them), the live web (the
//! Brave key), and the Claude Code engine (its gateway restarts when a port changes).

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use mirage_chat::{ClaudeCodeEngine, Engine, OnMessage, Turn, TurnContext, TurnError};
use mirage_core::live::BoxFuture;
use mirage_core::{Live, LiveError, PageRecord, SearchHit, WebLive};
use mirage_model::{Auth, Client, ClientConfig, Model, Request, Response};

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

    /// Where calls go and how they authenticate, for Settings.
    pub fn describe(&self) -> String {
        match &*self.client.read().unwrap_or_else(|e| e.into_inner()) {
            Ok(c) => {
                let how = match c.config().auth {
                    Auth::ApiKey(_) => "an API key",
                    Auth::Bearer(_) => "a bearer token",
                    Auth::None => "no credentials",
                };
                format!("{} with {how}", c.config().base_url)
            }
            Err(e) => e.clone(),
        }
    }

    fn current(&self) -> Result<Client, String> {
        self.client.read().unwrap_or_else(|e| e.into_inner()).clone()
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

/// The live web with the current Brave key.
pub struct KeyedLive {
    inner: RwLock<Arc<WebLive>>,
}

impl KeyedLive {
    pub fn new(key: Option<String>) -> KeyedLive {
        KeyedLive { inner: RwLock::new(Arc::new(WebLive::new(key))) }
    }

    pub fn set_key(&self, key: Option<String>) {
        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(WebLive::new(key));
    }

    fn current(&self) -> Arc<WebLive> {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Live for KeyedLive {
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
            None => Err(TurnError::new("ClaudeCodeError", "the gateway isn't running, and Claude Code turns go through it: resume it from the menu bar, or fix its ports in Settings")),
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
