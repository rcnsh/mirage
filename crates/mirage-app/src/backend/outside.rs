//! The engine's outside world: everything [`Backend`](super::Backend) reaches beyond its own
//! process and folders, handed to [`Backend::start`](super::Backend::start) as one [`Outside`]
//! beside its [`Options`](super::Options).
//!
//! The engine decides none of it. Where model calls go, the live web, the Claude Code engine,
//! whether the gateway binds its ports, the credential store, the login item, the environment and
//! the app's own executable all come in here: the app builds them from the OS in one place
//! ([`Outside::system`]), and a test names a stand-in for each.
//!
//! [`Outside`] has no `Default`, and [`Outside::system`] is the only way this crate hands out the
//! real ones, so an engine started without it cannot reach the network, the credential store or
//! the login item. Only the app's `main` and `tests/live.rs` call it; a test here reads the
//! sources for the usual spellings of it and of what it is built from, anywhere else.
//!
//! Each part is the smallest thing with a production and a test form: a function where one call
//! makes the part (a model for a key, a web for a search, an engine for a gateway), a value where
//! the choice is one (Rune's [`Credentials`], which is the platform's store or one in memory), and
//! one trait, [`LoginItem`], whose in-memory form is [`MemoryLoginItem`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mirage_chat::{ClaudeCodeEngine, Engine};
use mirage_core::{Live, Search, WebLive};
use mirage_gateway::GatewayHandle;
use mirage_gateway::home::process_env;
use mirage_model::names::API_URL;
use mirage_model::{Auth, Client, ClientConfig, Model};
use rune::LoginItemStatus;
use rune::credentials::Credentials;

use crate::shellenv;

/// Where model calls go: the model that answers, and the API client behind it when there is one
/// (the model picker lists that client's models).
#[derive(Clone)]
pub struct ModelCalls {
    pub model: Arc<dyn Model>,
    pub client: Option<Client>,
}

impl ModelCalls {
    /// Calls answered by `model`, with no API client behind it: a test's model.
    pub fn to(model: Arc<dyn Model>) -> ModelCalls {
        ModelCalls { model, client: None }
    }
}

/// Works out where model calls go, from the Anthropic key Settings holds (if any) and the
/// environment; an error when neither gives credentials. The engine asks at start and again each
/// time the key or the environment changes.
pub type Models = Arc<dyn Fn(Option<&str>, &HashMap<String, String>) -> Result<ModelCalls, String> + Send + Sync>;

/// Makes the live web on one search. The engine asks again each time Settings or a key changes
/// the search in use.
pub type Web = Arc<dyn Fn(Search) -> Arc<dyn Live> + Send + Sync>;

/// Makes the engine Claude Code turns run on, for a gateway whose servers started: the gateway,
/// mirage's home, and the environment Claude Code starts from.
pub type ClaudeCode = Arc<dyn Fn(&GatewayHandle, &Path, &HashMap<String, String>) -> Arc<dyn Engine> + Send + Sync>;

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
    /// own calls, and no client can reach it. For a test that needs no HTTP. Claude Code reaches
    /// the gateway over HTTP, so there is no Claude Code engine either.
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
    /// Where model calls go, for a key and an environment.
    pub models: Models,
    /// The live web, for a search.
    pub web: Web,
    /// The engine for Claude Code turns, for a gateway that started.
    pub claude_code: ClaudeCode,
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
    /// The real one, as the app runs on it: model calls to the Anthropic API or the shell's
    /// endpoint, the live web and its searches, Claude Code through the gateway on its ports, the
    /// platform's credential store and login item, this process's environment with the login
    /// shell's, and this executable.
    pub fn system() -> Outside {
        Outside {
            models: Arc::new(|key, env| client_for(key, env).map(|client| ModelCalls { model: Arc::new(client.clone()), client: Some(client) })),
            web: Arc::new(|search| Arc::new(WebLive::new(search))),
            claude_code: Arc::new(|gateway, home, env| Arc::new(ClaudeCodeEngine::for_gateway(gateway, home).with_env(env.clone()))),
            listen: Listen::Ports,
            credentials: Credentials::system(),
            login_item: Arc::new(SystemLoginItem),
            env: process_env(),
            shell_env: Arc::new(|| shellenv::login_shell_env(Duration::from_secs(10))),
            executable: Arc::new(std::env::current_exe),
        }
    }
}

/// The client for `key` (sent to the API), else the one `env`'s credentials describe.
fn client_for(key: Option<&str>, env: &HashMap<String, String>) -> Result<Client, String> {
    let config = match key.map(str::trim).filter(|k| !k.is_empty()) {
        Some(key) => ClientConfig::new(API_URL, Auth::ApiKey(key.to_owned())),
        None => ClientConfig::from_vars(|name| env.get(name).cloned()).map_err(|e| format!("{e} (or save an Anthropic API key in Settings)"))?,
    };
    Client::new(config).map_err(|e| e.to_string())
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
    /// makes a real client, web, Claude Code engine, credential store, login item or shell
    /// environment appears in this file only, and of the real `Outside` in the app's `main` and
    /// the live tests only. A test (or engine code) that writes one fails here, whether or not it
    /// would have called it. It reads text, so a renamed import gets past it: it catches the slip,
    /// and review catches the rest.
    #[test]
    fn only_main_and_the_live_tests_ask_for_the_real_outside() {
        const HERE: &str = "src/backend/outside.rs";
        // Each name as it is written in code (comment lines aren't read), and the files that may write it.
        let real: [(&str, &[&str]); 9] = [
            ("Outside::system(", &[HERE, "src/main.rs", "tests/live.rs"]),
            ("Client::new(", &[HERE]),
            ("Client::from_env(", &[HERE]),
            ("WebLive::new(", &[HERE]),
            ("ClaudeCodeEngine::for_gateway(", &[HERE]),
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
