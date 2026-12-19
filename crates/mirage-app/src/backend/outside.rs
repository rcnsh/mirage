//! Everything the engine reaches beyond its own process and folders, handed to
//! [`Backend::start`](super::Backend::start) as one [`Outside`].
//!
//! [`Outside`] has no `Default`, and [`Outside::system`] is the only way this crate hands out the
//! real ones, so an engine started without it cannot reach the network or the login item. Only
//! the app's `main` and `tests/live.rs` call it, which a test here checks.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mirage_chat::{Client, ClientJudge, Engine, SignIn};
use mirage_core::live::BoxFuture;
use mirage_core::{Live, Search, WebLive};
use mirage_gateway::GatewayHandle;
use mirage_gateway::home::process_env;
use mirage_model::names::API_URL;
use mirage_model::{Auth, ClientConfig, Model, ModelList, Provider, openai};
use rune::LoginItemStatus;

use crate::settings::model_key;
use crate::shellenv;

#[derive(Clone)]
pub enum ApiClient {
    Anthropic(mirage_model::Client),
    OpenAi(openai::Client),
    /// A custom endpoint from the keys file, and its label or host.
    Endpoint(Arc<mirage_model::Endpoint>, String),
}

impl ApiClient {
    pub fn model(&self) -> Arc<dyn Model> {
        match self {
            ApiClient::Anthropic(client) => Arc::new(client.clone()),
            ApiClient::OpenAi(client) => Arc::new(client.clone()),
            ApiClient::Endpoint(client, _) => client.clone(),
        }
    }

    pub fn source(&self) -> String {
        let elsewhere = |base_url: &str| base_url.trim_start_matches("https://").trim_start_matches("http://").to_owned();
        match self {
            ApiClient::Anthropic(client) => match &client.config().auth {
                Auth::ApiKey(_) if client.config().base_url == API_URL => "your Anthropic API key".to_owned(),
                _ if client.config().base_url == API_URL => "your Claude subscription".to_owned(),
                _ => elsewhere(&client.config().base_url),
            },
            ApiClient::OpenAi(client) if client.config().base_url == openai::API_URL => "your OpenAI API key".to_owned(),
            ApiClient::OpenAi(client) => elsewhere(&client.config().base_url),
            ApiClient::Endpoint(_, shown) => shown.clone(),
        }
    }

    pub async fn list_models(&self) -> Result<ModelList, mirage_model::Error> {
        match self {
            ApiClient::Anthropic(client) => client.list_models().await,
            ApiClient::OpenAi(client) => client.list_models().await,
            ApiClient::Endpoint(client, _) => client.list_models().await,
        }
    }
}

#[derive(Clone)]
pub struct ModelCalls {
    pub model: Arc<dyn Model>,
    pub client: Option<ApiClient>,
}

impl ModelCalls {
    /// A test's model, with no API client behind it.
    pub fn to(model: Arc<dyn Model>) -> ModelCalls {
        ModelCalls { model, client: None }
    }

    pub fn through(client: ApiClient) -> ModelCalls {
        ModelCalls { model: client.model(), client: Some(client) }
    }
}

/// The error names the key to add. Asked again each time a key or the environment changes.
pub type Models = Arc<dyn Fn(Provider, Option<&str>, &HashMap<String, String>) -> Result<ModelCalls, String> + Send + Sync>;

/// A custom endpoint's calls, with the key it sends: its default, or none where it has no keys. Asked again
/// each time the keys file changes.
/// The endpoint's client in the API given, else its first.
pub type EndpointModels = Arc<dyn Fn(&mirage_core::keys::Endpoint, Option<&mirage_core::keys::Saved>, Option<mirage_model::Api>) -> Result<ModelCalls, String> + Send + Sync>;

pub type Web = Arc<dyn Fn(Search) -> Arc<dyn Live> + Send + Sync>;

/// For a gateway whose servers started; the `Path` is mirage's home.
pub type ClientEngine = Arc<dyn Fn(&GatewayHandle, &Path, &HashMap<String, String>) -> Arc<dyn Engine> + Send + Sync>;

/// The client's own list, never an API key's, asked in its folder of mirage's home (the `Path`).
pub type ClientModels = Arc<dyn Fn(Client, &Path, HashMap<String, String>) -> BoxFuture<'static, Result<ModelList, String>> + Send + Sync>;

/// The client answers for itself, so no credential of its is read.
pub type ClientSignIn = Arc<dyn Fn(Client, &Path, HashMap<String, String>) -> BoxFuture<'static, Result<SignIn, String>> + Send + Sync>;

/// One run of the client per verdict, in its folder of mirage's home (the `Path`).
pub type ClientJudges = Arc<dyn Fn(Client, &Path, &HashMap<String, String>) -> Arc<dyn Model> + Send + Sync>;

const CLIENT_WAIT: Duration = Duration::from_secs(15);

/// Slow: it runs the login shell. `None` where there is none to read.
pub type ShellEnv = Arc<dyn Fn() -> Option<HashMap<String, String>> + Send + Sync>;

/// Links not resolved. Asked each time it's needed, so an app moved while it runs is refused a
/// `mirage` link to where it was.
pub type Executable = Arc<dyn Fn() -> std::io::Result<PathBuf> + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listen {
    /// 0 lets the OS pick.
    Ports,
    /// For a test that needs no HTTP: no client can reach the gateway, so there is no Claude Code
    /// or Codex engine.
    InProcess,
}

pub trait LoginItem: Send + Sync {
    /// Blocking: what the OS reports then, or why it couldn't.
    fn set_enabled(&self, on: bool) -> Result<LoginItemStatus, String>;

    /// Blocking.
    fn status(&self) -> LoginItemStatus;
}

struct SystemLoginItem;

impl LoginItem for SystemLoginItem {
    fn set_enabled(&self, on: bool) -> Result<LoginItemStatus, String> {
        rune::login_item::set_enabled(on).map_err(|e| e.to_string())
    }

    fn status(&self) -> LoginItemStatus {
        rune::login_item::status()
    }
}

pub struct MemoryLoginItem {
    status: Mutex<LoginItemStatus>,
    /// What turning it on is answered with.
    on: Result<LoginItemStatus, String>,
}

impl Default for MemoryLoginItem {
    fn default() -> Self {
        MemoryLoginItem { status: Mutex::new(LoginItemStatus::Disabled), on: Ok(LoginItemStatus::Enabled) }
    }
}

impl MemoryLoginItem {
    pub fn needing_approval() -> MemoryLoginItem {
        MemoryLoginItem { on: Ok(LoginItemStatus::RequiresApproval), ..Default::default() }
    }

    pub fn refusing(why: &str) -> MemoryLoginItem {
        MemoryLoginItem { on: Err(why.to_owned()), ..Default::default() }
    }
}

impl LoginItem for MemoryLoginItem {
    fn set_enabled(&self, on: bool) -> Result<LoginItemStatus, String> {
        let status = if on { self.on.clone()? } else { LoginItemStatus::Disabled };
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = status;
        Ok(status)
    }

    fn status(&self) -> LoginItemStatus {
        *self.status.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[derive(Clone)]
pub struct Outside {
    pub models: Models,
    pub endpoints: EndpointModels,
    pub web: Web,
    pub claude_code: ClientEngine,
    pub codex: ClientEngine,
    pub client_models: ClientModels,
    pub client_sign_in: ClientSignIn,
    pub client_judge: ClientJudges,
    pub listen: Listen,
    pub login_item: Arc<dyn LoginItem>,
    /// Less other tools' variables where a login shell is read ([`shellenv::launch_env`]): those
    /// are the shell's alone. Mirage's own (`MIRAGE_*`) and the rest win over the shell's.
    pub env: HashMap<String, String>,
    /// Read once while starting and merged with `env` ([`shellenv::merge`]).
    pub shell_env: ShellEnv,
    pub executable: Executable,
}

impl Outside {
    pub fn system() -> Outside {
        Outside {
            models: Arc::new(|provider, key, env| client_for(provider, key, env).map(ModelCalls::through)),
            endpoints: Arc::new(|endpoint, key, api| {
                let client = mirage_eval::endpoints::client(endpoint, key, api)?;
                Ok(ModelCalls::through(ApiClient::Endpoint(Arc::new(client), endpoint.shown().to_owned())))
            }),
            web: Arc::new(|search| Arc::new(WebLive::new(search))),
            claude_code: Arc::new(|gateway, home, env| Client::ClaudeCode.engine_on(gateway, home, Some(env.clone()))),
            codex: Arc::new(|gateway, home, env| Client::Codex.engine_on(gateway, home, Some(env.clone()))),
            client_models: Arc::new(|client, home, env| {
                let home = home.to_path_buf();
                Box::pin(async move { client.ask_models(&home, &env, CLIENT_WAIT).await })
            }),
            client_sign_in: Arc::new(|client, home, env| {
                let home = home.to_path_buf();
                Box::pin(async move { client.ask_sign_in(&home, &env, CLIENT_WAIT).await })
            }),
            client_judge: Arc::new(|client, home, env| Arc::new(ClientJudge::new(client, home, env.clone()))),
            listen: Listen::Ports,
            login_item: Arc::new(SystemLoginItem),
            env: shellenv::launch_env(process_env()),
            shell_env: Arc::new(|| shellenv::login_shell_env(Duration::from_secs(10))),
            executable: Arc::new(std::env::current_exe),
        }
    }
}

fn client_for(provider: Provider, key: Option<&str>, env: &HashMap<String, String>) -> Result<ApiClient, String> {
    let key = key.map(str::trim).filter(|k| !k.is_empty());
    let var = |name: &str| env.get(name).cloned();
    let or_save = |e: mirage_model::Error| format!("{e}, or save an {} in Settings › Accounts", model_key(provider).kind.title());
    match provider {
        Provider::Anthropic => {
            let config = match key {
                Some(key) => ClientConfig::new(API_URL, Auth::ApiKey(key.to_owned())),
                None => ClientConfig::from_vars(var).map_err(or_save)?,
            };
            mirage_model::Client::new(config).map(ApiClient::Anthropic).map_err(|e| e.to_string())
        }
        Provider::OpenAi => {
            let config = match key {
                Some(key) => openai::ClientConfig::new(openai::API_URL, Auth::Bearer(key.to_owned())),
                None => openai::ClientConfig::from_vars(var).map_err(or_save)?,
            };
            openai::Client::new(config).map(ApiClient::OpenAi).map_err(|e| e.to_string())
        }
        Provider::Endpoint => Err("an endpoint's client is made from its table in the keys file".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    fn made(client: Result<ApiClient, String>) -> (String, Auth, String) {
        let client = client.unwrap_or_else(|e| panic!("no client: {e}"));
        let source = client.source();
        match client {
            ApiClient::Anthropic(c) => (c.config().base_url.clone(), c.config().auth.clone(), source),
            ApiClient::OpenAi(c) => (c.config().base_url.clone(), c.config().auth.clone(), source),
            ApiClient::Endpoint(..) => panic!("a provider's client, not an endpoint's"),
        }
    }

    #[test]
    fn a_settings_key_goes_to_the_api_and_otherwise_the_shell_decides() {
        let shell = env(&[("ANTHROPIC_BASE_URL", "http://127.0.0.1:9999"), ("ANTHROPIC_AUTH_TOKEN", "tok"), ("OPENAI_BASE_URL", "http://127.0.0.1:4000/v1"), ("OPENAI_API_KEY", "sk-shell")]);
        let key = |k: &str| Auth::ApiKey(k.to_owned());
        let bearer = |k: &str| Auth::Bearer(k.to_owned());
        assert_eq!(made(client_for(Provider::Anthropic, Some(" sk-ant-test "), &shell)), (API_URL.to_owned(), key("sk-ant-test"), "your Anthropic API key".to_owned()));
        assert_eq!(made(client_for(Provider::Anthropic, None, &shell)), ("http://127.0.0.1:9999".to_owned(), bearer("tok"), "127.0.0.1:9999".to_owned()));
        assert_eq!(made(client_for(Provider::OpenAi, Some("sk-test"), &shell)), (openai::API_URL.to_owned(), bearer("sk-test"), "your OpenAI API key".to_owned()), "a saved key goes to OpenAI's API");
        assert_eq!(made(client_for(Provider::OpenAi, None, &shell)), ("http://127.0.0.1:4000/v1".to_owned(), bearer("sk-shell"), "127.0.0.1:4000/v1".to_owned()));
        let api = env(&[("ANTHROPIC_AUTH_TOKEN", "tok"), ("OPENAI_API_KEY", "sk-shell")]);
        assert_eq!(made(client_for(Provider::Anthropic, None, &api)).2, "your Claude subscription");
        assert_eq!(made(client_for(Provider::OpenAi, None, &api)), (openai::API_URL.to_owned(), bearer("sk-shell"), "your OpenAI API key".to_owned()));
        assert_eq!(made(client_for(Provider::OpenAi, Some("  "), &shell)).0, "http://127.0.0.1:4000/v1");
    }

    #[test]
    fn a_provider_without_credentials_says_which_key_to_add() {
        let only_claude = env(&[("ANTHROPIC_API_KEY", "sk-ant-shell")]);
        assert_eq!(made(client_for(Provider::Anthropic, None, &only_claude)).1, Auth::ApiKey("sk-ant-shell".into()), "Anthropic's own key");
        assert_eq!(client_for(Provider::OpenAi, None, &only_claude).err().as_deref(), Some("no OpenAI credentials: set OPENAI_API_KEY, or save an OpenAI API key in Settings › Accounts"));
        let only_gpt = env(&[("OPENAI_API_KEY", "sk-shell")]);
        assert_eq!(made(client_for(Provider::OpenAi, None, &only_gpt)).1, Auth::Bearer("sk-shell".into()), "OpenAI's own key");
        assert_eq!(
            client_for(Provider::Anthropic, None, &only_gpt).err().as_deref(),
            Some("no Anthropic credentials: set ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN, or save an Anthropic API key in Settings › Accounts")
        );
    }

    fn sources(dir: &Path, root: &Path, out: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).unwrap().map(Result::unwrap) {
            let path = entry.path();
            if path.is_dir() {
                sources(&path, root, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let name = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                out.push((name, std::fs::read_to_string(&path).unwrap()));
            }
        }
    }

    /// A tripwire for the offline guarantee. It reads text, so a renamed import gets past it: it
    /// catches the slip, and review catches the rest.
    #[test]
    fn only_main_and_the_live_tests_ask_for_the_real_outside() {
        const HERE: &str = "src/backend/outside.rs";
        // Each name as it is written in code (comment lines aren't read), and the files that may write it.
        let real: [(&str, &[&str]); 16] = [
            ("Outside::system(", &[HERE, "src/main.rs", "tests/live.rs"]),
            // Either provider's client: `openai::Client::new(` holds `Client::new(`, and is listed
            // by its own name too, so the list says both are meant.
            ("Client::new(", &[HERE]),
            ("Client::from_env(", &[HERE]),
            ("openai::Client::new(", &[HERE]),
            ("openai::Client::from_env(", &[HERE]),
            ("ModelCalls::through(", &[HERE]),
            ("WebLive::new(", &[HERE]),
            (".engine_on(", &[HERE]),
            ("ClaudeCodeEngine::for_gateway(", &[HERE]),
            ("CodexEngine::for_gateway(", &[HERE]),
            (".ask_models(", &[HERE]),
            (".ask_sign_in(", &[HERE]),
            ("ClientJudge::new(", &[HERE]),
            ("login_item::", &[HERE]),
            ("login_shell_env(", &[HERE, "src/shellenv.rs"]),
            ("process_env(", &[HERE]),
        ];
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        sources(&root.join("src"), root, &mut files);
        sources(&root.join("tests"), root, &mut files);
        assert!(files.iter().any(|(name, _)| name == "tests/workflows.rs"), "the walk found the tests: {:?}", files.iter().map(|(n, _)| n).collect::<Vec<_>>());
        let mut found = Vec::new();
        for (name, text) in &files {
            for (call, allowed) in real {
                if allowed.contains(&name.as_str()) {
                    continue;
                }
                for (n, line) in text.lines().enumerate().filter(|(_, line)| !line.trim_start().starts_with("//") && line.contains(call)) {
                    found.push(format!("{name}:{}: {}", n + 1, line.trim()));
                }
            }
        }
        assert!(found.is_empty(), "the engine's outside is made in {HERE} and handed to Backend::start; these reach it themselves:\n{}", found.join("\n"));
    }
}
