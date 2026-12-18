//! The engine's outside world: everything [`Backend`](super::Backend) reaches beyond its own
//! process and folders, handed to [`Backend::start`](super::Backend::start) as one [`Outside`]
//! beside its [`Options`](super::Options).
//!
//! The engine decides none of it. Where model calls go, the live web, the Claude Code and Codex
//! engines, whether the gateway binds its ports, the credential store, the login item, the environment and
//! the app's own executable all come in here: the app builds them from the OS in one place
//! ([`Outside::system`]), and a test names a stand-in for each.
//!
//! [`Outside`] has no `Default`, and [`Outside::system`] is the only way this crate hands out the
//! real ones, so an engine started without it cannot reach the network, the credential store or
//! the login item. Only the app's `main` and `tests/live.rs` call it; a test here reads the
//! sources for the usual spellings of it and of what it is built from, anywhere else.
//!
//! Each part is the smallest thing with a production and a test form: a function where one call
//! makes the part (a provider's model for its key, a web for a search, an engine for a gateway), a
//! value where the choice is one (Rune's [`Credentials`], which is the platform's store or one in
//! memory), and one trait, [`LoginItem`], whose in-memory form is [`MemoryLoginItem`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mirage_chat::{ClaudeCodeEngine, ClientJudge, CodexEngine, Engine, SignIn};
use mirage_core::live::BoxFuture;
use mirage_core::{Live, Search, WebLive};
use mirage_gateway::GatewayHandle;
use mirage_gateway::home::process_env;
use mirage_model::names::API_URL;
use mirage_model::{Auth, Client, ClientConfig, Model, ModelList, Provider, openai};
use rune::LoginItemStatus;
use rune::credentials::Credentials;

use super::engines::ChatClient;
use crate::settings::model_key;
use crate::shellenv;

/// One provider's API client: what calls its models, and lists them for the model picker.
#[derive(Clone)]
pub enum ApiClient {
    Anthropic(Client),
    OpenAi(openai::Client),
}

impl ApiClient {
    /// The client as the model its provider's calls go to.
    pub fn model(&self) -> Arc<dyn Model> {
        match self {
            ApiClient::Anthropic(client) => Arc::new(client.clone()),
            ApiClient::OpenAi(client) => Arc::new(client.clone()),
        }
    }

    /// Whose credentials it carries, as the model picker says where a list came from: a key at
    /// the provider's own API, a Claude subscription's token there, or another endpoint by its
    /// address.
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
        }
    }

    /// The models its credentials can use that a picker offers.
    pub async fn list_models(&self) -> Result<ModelList, mirage_model::Error> {
        match self {
            ApiClient::Anthropic(client) => client.list_models().await,
            ApiClient::OpenAi(client) => client.list_models().await,
        }
    }
}

/// Where one provider's model calls go: the model that answers, and the API client behind it
/// when there is one (the model picker lists that client's models).
#[derive(Clone)]
pub struct ModelCalls {
    pub model: Arc<dyn Model>,
    pub client: Option<ApiClient>,
}

impl ModelCalls {
    /// Calls answered by `model`, with no API client behind it: a test's model.
    pub fn to(model: Arc<dyn Model>) -> ModelCalls {
        ModelCalls { model, client: None }
    }

    /// Calls sent through `client`.
    pub fn through(client: ApiClient) -> ModelCalls {
        ModelCalls { model: client.model(), client: Some(client) }
    }
}

/// Works out where one provider's model calls go, from the key Settings holds for it (if any) and
/// the environment; an error, naming the key to add, when neither gives credentials. The engine
/// asks for every provider at start and again each time a key or the environment changes, and
/// routes each model call to its provider's answer.
pub type Models = Arc<dyn Fn(Provider, Option<&str>, &HashMap<String, String>) -> Result<ModelCalls, String> + Send + Sync>;

/// Makes the live web on one search. The engine asks again each time Settings or a key changes
/// the search in use.
pub type Web = Arc<dyn Fn(Search) -> Arc<dyn Live> + Send + Sync>;

/// Makes the engine a real client's chat turns run on (Claude Code's, Codex's), for a gateway
/// whose servers started: the gateway, mirage's home, and the environment the client starts from.
pub type ClientEngine = Arc<dyn Fn(&GatewayHandle, &Path, &HashMap<String, String>) -> Arc<dyn Engine> + Send + Sync>;

/// Lists the models a client on this machine offers (Claude Code, Codex), run in its folder of
/// mirage's home (the second argument is the home) and started from the environment given: the list a chat on that client is picked from, which is the client's own
/// and no API key's.
pub type ClientModels = Arc<dyn Fn(ChatClient, &Path, HashMap<String, String>) -> BoxFuture<'static, Result<ModelList, String>> + Send + Sync>;

/// Asks a client on this machine (Claude Code, Codex) whether it is signed in, as
/// [`ClientModels`] asks for its models: in its folder of mirage's home, from the environment
/// given. The client answers for itself, so no credential of its is read.
pub type ClientSignIn = Arc<dyn Fn(ChatClient, &Path, HashMap<String, String>) -> BoxFuture<'static, Result<SignIn, String>> + Send + Sync>;

/// Makes the model a client judges as (`mirage_chat::judge`): one run of the client per verdict, in its folder
/// of mirage's home (the second argument is the home), started from the environment given.
pub type ClientJudges = Arc<dyn Fn(ChatClient, &Path, &HashMap<String, String>) -> Arc<dyn Model> + Send + Sync>;

/// How long a client that doesn't answer a question (its models, its sign-in) is waited for.
const CLIENT_WAIT: Duration = Duration::from_secs(15);

/// Reads the login shell's environment (slow: it runs the shell); `None` where there is none to read.
pub type ShellEnv = Arc<dyn Fn() -> Option<HashMap<String, String>> + Send + Sync>;

/// The path this process was started as, links not resolved. The engine asks each time it needs
/// it, so an app moved while it runs is refused a `mirage` link to where it was.
pub type Executable = Arc<dyn Fn() -> std::io::Result<PathBuf> + Send + Sync>;

/// Whether the gateway's servers run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listen {
    /// The API gateway and the HTTPS proxy bind the ports Settings names (0 lets the OS pick).
    Ports,
    /// No server: the gateway's connections, rules and conversations are there for the engine's
    /// own calls, and no client can reach it. For a test that needs no HTTP. Claude Code and
    /// Codex reach the gateway over HTTP, so there is no engine for either.
    InProcess,
}

/// The OS's record of whether the app opens at login.
pub trait LoginItem: Send + Sync {
    /// Registers or removes the login item (blocking): what the OS reports then, or why it couldn't.
    fn set_enabled(&self, on: bool) -> Result<LoginItemStatus, String>;

    /// What the OS reports now (blocking).
    fn status(&self) -> LoginItemStatus;
}

/// The platform's login item, through Rune.
struct SystemLoginItem;

impl LoginItem for SystemLoginItem {
    fn set_enabled(&self, on: bool) -> Result<LoginItemStatus, String> {
        rune::login_item::set_enabled(on).map_err(|e| e.to_string())
    }

    fn status(&self) -> LoginItemStatus {
        rune::login_item::status()
    }
}

/// A login item kept in memory, for tests: it holds what it was last set to.
pub struct MemoryLoginItem {
    status: Mutex<LoginItemStatus>,
    /// What turning it on is answered with.
    on: Result<LoginItemStatus, String>,
}

impl Default for MemoryLoginItem {
    /// Off, and turning it on works.
    fn default() -> Self {
        MemoryLoginItem { status: Mutex::new(LoginItemStatus::Disabled), on: Ok(LoginItemStatus::Enabled) }
    }
}

impl MemoryLoginItem {
    /// One the OS holds for the person's approval when it is turned on.
    pub fn needing_approval() -> MemoryLoginItem {
        MemoryLoginItem { on: Ok(LoginItemStatus::RequiresApproval), ..Default::default() }
    }

    /// One the OS refuses to turn on, saying `why`.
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

/// What the engine reaches outside itself. Every field is named by whoever starts the engine.
#[derive(Clone)]
pub struct Outside {
    /// Where a provider's model calls go, for its key and an environment.
    pub models: Models,
    /// The live web, for a search.
    pub web: Web,
    /// The engine for Claude Code turns, for a gateway that started.
    pub claude_code: ClientEngine,
    /// The engine for Codex turns, for a gateway that started.
    pub codex: ClientEngine,
    /// The models a client offers, for an environment.
    pub client_models: ClientModels,
    /// Whether a client is signed in, for an environment.
    pub client_sign_in: ClientSignIn,
    /// A client as a judge, for an environment.
    pub client_judge: ClientJudges,
    /// Whether the gateway binds its ports.
    pub listen: Listen,
    /// Where the API keys are kept (service `mirage`, one account per key).
    pub credentials: Credentials,
    /// Open at login.
    pub login_item: Arc<dyn LoginItem>,
    /// The environment the process starts with: where the gateway and model calls go until the
    /// shell's is read, and what wins over the shell's after.
    pub env: HashMap<String, String>,
    /// The login shell's environment, read once while starting and merged under `env`.
    pub shell_env: ShellEnv,
    /// The app's executable as it was started, or why it can't be found.
    pub executable: Executable,
}

impl Outside {
    /// The real one, as the app runs on it: each provider's model calls to its API or the
    /// shell's endpoint for it, the live web and its searches, Claude Code and Codex through the
    /// gateway on its ports, each of the two's own list of its models and word on its sign-in, either as a judge, the platform's credential store and login item, this process's environment with
    /// the login shell's, and this executable.
    pub fn system() -> Outside {
        Outside {
            models: Arc::new(|provider, key, env| client_for(provider, key, env).map(ModelCalls::through)),
            web: Arc::new(|search| Arc::new(WebLive::new(search))),
            claude_code: Arc::new(|gateway, home, env| Arc::new(ClaudeCodeEngine::for_gateway(gateway, home).with_env(env.clone()))),
            codex: Arc::new(|gateway, home, env| Arc::new(CodexEngine::for_gateway(gateway, home).with_env(env.clone()))),
            client_models: Arc::new(|client, home, env| {
                let home = home.to_path_buf();
                Box::pin(async move {
                    match client {
                        ChatClient::ClaudeCode => mirage_chat::claude_code::models("claude", &env, &home.join(mirage_chat::claude_code::FOLDER), CLIENT_WAIT).await,
                        ChatClient::Codex => mirage_chat::codex::models("codex", &env, &home.join(mirage_chat::codex::FOLDER), CLIENT_WAIT).await,
                    }
                })
            }),
            client_sign_in: Arc::new(|client, home, env| {
                let home = home.to_path_buf();
                Box::pin(async move {
                    match client {
                        ChatClient::ClaudeCode => mirage_chat::claude_code::sign_in("claude", &env, &home.join(mirage_chat::claude_code::FOLDER), CLIENT_WAIT).await,
                        ChatClient::Codex => mirage_chat::codex::sign_in("codex", &env, &home.join(mirage_chat::codex::FOLDER), CLIENT_WAIT).await,
                    }
                })
            }),
            client_judge: Arc::new(|client, home, env| Arc::new(ClientJudge::new(client.judge(), home, env.clone()))),
            listen: Listen::Ports,
            credentials: Credentials::system(),
            login_item: Arc::new(SystemLoginItem),
            env: process_env(),
            shell_env: Arc::new(|| shellenv::login_shell_env(Duration::from_secs(10))),
            executable: Arc::new(std::env::current_exe),
        }
    }
}

/// `provider`'s client for `key` (sent to the provider's own API), else the one `env`'s
/// credentials for that provider describe. With neither, the error names the variable to set and
/// the key to save.
fn client_for(provider: Provider, key: Option<&str>, env: &HashMap<String, String>) -> Result<ApiClient, String> {
    let key = key.map(str::trim).filter(|k| !k.is_empty());
    let var = |name: &str| env.get(name).cloned();
    let or_save = |e: mirage_model::Error| format!("{e}, or save an {} in Settings › Accounts", model_key(provider).title);
    match provider {
        Provider::Anthropic => {
            let config = match key {
                Some(key) => ClientConfig::new(API_URL, Auth::ApiKey(key.to_owned())),
                None => ClientConfig::from_vars(var).map_err(or_save)?,
            };
            Client::new(config).map(ApiClient::Anthropic).map_err(|e| e.to_string())
        }
        Provider::OpenAi => {
            let config = match key {
                Some(key) => openai::ClientConfig::new(openai::API_URL, Auth::Bearer(key.to_owned())),
                None => openai::ClientConfig::from_vars(var).map_err(or_save)?,
            };
            openai::Client::new(config).map(ApiClient::OpenAi).map_err(|e| e.to_string())
        }
    }
}

/// One account of service [`KEY_SERVICE`](mirage_core::os::KEY_SERVICE) from the platform's
/// credential store, for the `mirage` command this executable doubles as
/// (`mirage_core::live::set_key_reader`): it then reads search keys where the app saved them on
/// every platform.
pub fn stored_key(account: &str) -> Option<String> {
    let found = Credentials::system().read_account(mirage_core::os::KEY_SERVICE, account).ok()??;
    String::from_utf8(found.secret().to_vec()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    /// The client's base URL, how it signs in, and where the picker says its list came from.
    fn made(client: Result<ApiClient, String>) -> (String, Auth, String) {
        let client = client.unwrap_or_else(|e| panic!("no client: {e}"));
        let source = client.source();
        match client {
            ApiClient::Anthropic(c) => (c.config().base_url.clone(), c.config().auth.clone(), source),
            ApiClient::OpenAi(c) => (c.config().base_url.clone(), c.config().auth.clone(), source),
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
        // The shell's credentials at each provider's own API.
        let api = env(&[("ANTHROPIC_AUTH_TOKEN", "tok"), ("OPENAI_API_KEY", "sk-shell")]);
        assert_eq!(made(client_for(Provider::Anthropic, None, &api)).2, "your Claude subscription");
        assert_eq!(made(client_for(Provider::OpenAi, None, &api)), (openai::API_URL.to_owned(), bearer("sk-shell"), "your OpenAI API key".to_owned()));
        // A blank key is no key.
        assert_eq!(made(client_for(Provider::OpenAi, Some("  "), &shell)).0, "http://127.0.0.1:4000/v1");
    }

    /// One provider's credentials are never another's: each client is made from its own key and
    /// its own variables, and without them says which key to add.
    #[test]
    fn a_provider_without_credentials_says_which_key_to_add() {
        let only_claude = env(&[("ANTHROPIC_API_KEY", "sk-ant-shell")]);
        assert!(client_for(Provider::Anthropic, None, &only_claude).is_ok());
        assert_eq!(client_for(Provider::OpenAi, None, &only_claude).err().as_deref(), Some("no OpenAI credentials: set OPENAI_API_KEY, or save an OpenAI API key in Settings › Accounts"));
        let only_gpt = env(&[("OPENAI_API_KEY", "sk-shell")]);
        assert!(client_for(Provider::OpenAi, None, &only_gpt).is_ok());
        assert_eq!(
            client_for(Provider::Anthropic, None, &only_gpt).err().as_deref(),
            Some("no Anthropic credentials: set ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN, or save an Anthropic API key in Settings › Accounts")
        );
    }

    #[test]
    fn a_memory_login_item_holds_what_it_was_set_to() {
        let item = MemoryLoginItem::default();
        assert_eq!(item.status(), LoginItemStatus::Disabled);
        assert_eq!(item.set_enabled(true), Ok(LoginItemStatus::Enabled));
        assert_eq!(item.status(), LoginItemStatus::Enabled);
        assert_eq!(item.set_enabled(false), Ok(LoginItemStatus::Disabled));
        let held = MemoryLoginItem::needing_approval();
        assert_eq!(held.set_enabled(true), Ok(LoginItemStatus::RequiresApproval));
        let refused = MemoryLoginItem::refusing("no");
        assert_eq!(refused.set_enabled(true), Err("no".to_owned()));
        assert_eq!(refused.status(), LoginItemStatus::Disabled, "a refusal changes nothing");
    }

    /// Every `.rs` file under `dir`, by its path from the crate.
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

    /// A tripwire for the offline guarantee, as a check on the source: the usual spelling of what
    /// makes a real client, web, Claude Code or Codex engine, either's model list, sign-in or judge, credential store, login item or shell
    /// environment appears in this file only, and of the real `Outside` in the app's `main` and
    /// the live tests only. A test (or engine code) that writes one fails here, whether or not it
    /// would have called it. It reads text, so a renamed import gets past it: it catches the slip,
    /// and review catches the rest.
    #[test]
    fn only_main_and_the_live_tests_ask_for_the_real_outside() {
        const HERE: &str = "src/backend/outside.rs";
        // Each name as it is written in code (comment lines aren't read), and the files that may write it.
        let real: [(&str, &[&str]); 18] = [
            ("Outside::system(", &[HERE, "src/main.rs", "tests/live.rs"]),
            // Either provider's client: `openai::Client::new(` holds `Client::new(`, and is listed
            // by its own name too, so the list says both are meant.
            ("Client::new(", &[HERE]),
            ("Client::from_env(", &[HERE]),
            ("openai::Client::new(", &[HERE]),
            ("openai::Client::from_env(", &[HERE]),
            ("ModelCalls::through(", &[HERE]),
            ("WebLive::new(", &[HERE]),
            ("ClaudeCodeEngine::for_gateway(", &[HERE]),
            ("CodexEngine::for_gateway(", &[HERE]),
            ("codex::models(", &[HERE]),
            ("claude_code::models(", &[HERE]),
            ("codex::sign_in(", &[HERE]),
            ("claude_code::sign_in(", &[HERE]),
            ("ClientJudge::new(", &[HERE]),
            ("Credentials::system(", &[HERE]),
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
