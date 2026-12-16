//! The engine in the app's process: one tokio runtime, the gateway and its proxy, the chat
//! service, the environment library, eval logs, jobs and Inspect View.
//!
//! Screens call it from worker threads ([`crate::bridge::Bridge`]); every call blocks until its
//! answer is ready. Every call answers with typed view data, the owning crate's own types where
//! they fit (`crate::model` says which); JSON is left to the files on disk, the gateway's control
//! API and `mirage mcp`.

pub mod engines;
pub mod gateway;
pub mod inspect;
pub mod jobs;
pub mod shipped;

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

use mirage_chat::{ChatEvent, ChatService, ChatStore, ChatSummary, ChatView, DirectEngine, Engine, Judge, NewChat, ServiceConfig, Subscription};
use mirage_core::library::{EnvironmentDetail, EnvironmentRow, PagePreview, Saved};
use mirage_core::os::resolve;
use mirage_core::preview::PreviewServer;
use mirage_core::{Environments, Live, Search, SearchProvider, Snapshot, Variant, World, load_environment};
use mirage_eval::{EvalDeps, RecordOptions, RecordSummary, RunPlan, Runs, format_table, run_plan, summarize};
use mirage_gateway::clientenv::Shell;
use mirage_gateway::home::{default_upstream, load_token, mirage_home, process_env};
use mirage_gateway::{Connection, ConnectionRow, GatewayConfig, Rule, SessionRow, Status as GatewayStatus, WebLogEntry, clientenv};
use mirage_model::Model;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::cli_link::{self, CliStatus, LinkError};
use crate::model::{ExportResult, ExportSample};
use crate::settings::{self, DEFAULT_PORT, Folders, KeyKind, Keys, Settings};
use crate::shellenv;
use engines::{GatewayClaudeCode, SearchLive, SettingsModel};
use gateway::{GatewayInfo, Phase, Supervisor};
use jobs::{JobInfo, JobRequest, JobSpec, JobStatus, Jobs, RunSpec, Tail};

/// What a client needs to run as one connection (see [`Backend::client_setup`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClientSetup {
    pub connection: String,
    /// The variables, in the order a shell sets them.
    pub env: Vec<(String, String)>,
    /// The base URL that names this connection: all an API client needs.
    pub base_url: String,
    /// The `mirage claude` line that starts Claude Code as this connection.
    pub claude: String,
    /// The line that puts a shell on this connection (`mirage use`).
    pub shell: String,
    /// `NAME=value` lines, only the ones an app launching Claude Code sets.
    pub claude_vars: String,
    /// `NAME=value` lines, every variable.
    pub lines: String,
    /// A Claude Code home (`CLAUDE_CONFIG_DIR`) whose settings skip WebFetch's domain preflight,
    /// for an app that launches Claude Code and can't pass `--settings`.
    pub claude_home: String,
}

/// [`Backend::chat_send`]'s refusal when the chat file changed after the screen read it.
pub const CHAT_CHANGED: &str = "the chat changed in another process";

#[derive(Clone, Debug)]
pub struct Options {
    /// Mirage's home (`MIRAGE_HOME`, else `~/.mirage`): settings, chats, the CA and the token.
    pub home: PathBuf,
    /// The repo checkout, whose folders are the default ones.
    pub repo: Option<PathBuf>,
    /// Use (and save) these settings instead of the file's.
    pub settings: Option<Settings>,
    /// Read the login shell's environment at start (off where the process already has it).
    pub shell_env: bool,
    /// Read the API keys from the credential store at start.
    pub credential_store: bool,
}

impl Options {
    pub fn from_env() -> Options {
        Options { home: mirage_home(&process_env()), repo: settings::find_repo(), settings: None, shell_env: true, credential_store: true }
    }
}

#[derive(Clone)]
pub struct Backend(Arc<Inner>);

struct Inner {
    runtime: Mutex<Option<tokio::runtime::Runtime>>,
    rt: tokio::runtime::Handle,
    home: PathBuf,
    repo: Option<PathBuf>,
    settings: RwLock<Settings>,
    /// Why the settings file couldn't be read at start (the defaults are used).
    settings_error: Option<String>,
    env: RwLock<Arc<HashMap<String, String>>>,
    keys: RwLock<Keys>,
    model: Arc<SettingsModel>,
    live: Arc<SearchLive>,
    /// Keys and settings both pick the search; this makes each re-pick read both at once.
    search_sync: Mutex<()>,
    /// The keys have been read (the credential store, or the environment without it).
    keys_loaded: AtomicBool,
    claude: Arc<GatewayClaudeCode>,
    chats: RwLock<ChatService>,
    /// Bumped when the chat service is replaced, so streams subscribe again.
    chat_epoch: AtomicU64,
    /// A new snapshot folder or web mode waits for running turns to finish.
    chat_pending: AtomicBool,
    // A gateway restart the settings asked for, held while chat turns run on the gateway.
    gateway_pending: AtomicBool,
    /// Settings were saved for quitting; an apply still in flight must not write over them.
    settings_final: AtomicBool,
    runs: RwLock<Arc<Runs>>,
    gateway: Supervisor,
    jobs: Arc<Jobs>,
    inspect: inspect::InspectView,
    /// Serializes gateway starts, stops and settings changes.
    lifecycle: Mutex<()>,
    started: Latch,
    /// `mirage` as copied commands spell it ([`mirage_program`]), worked out when the shell's
    /// environment arrives and after an install or uninstall, not on every redraw.
    program: RwLock<String>,
    closed: AtomicBool,
    /// Calls running on the runtime from other threads. Quitting waits for them before it stops
    /// the runtime, which would otherwise panic their timers.
    in_flight: std::sync::atomic::AtomicUsize,
    /// Ends the calls still in flight when quitting has waited long enough for them.
    quitting: CancellationToken,
}

fn read<T: Clone>(lock: &RwLock<T>) -> T {
    lock.read().unwrap_or_else(|e| e.into_inner()).clone()
}

fn write<T>(lock: &RwLock<T>, value: T) {
    *lock.write().unwrap_or_else(|e| e.into_inner()) = value;
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl Backend {
    /// Starts the runtime and the services; the shell's environment, the keys and the gateway
    /// follow on a thread of their own, so this returns at once.
    pub fn start(options: Options) -> Result<Backend, String> {
        let runtime = tokio::runtime::Builder::new_multi_thread().thread_name("mirage-engine").enable_all().build().map_err(|e| format!("can't start the async runtime: {e}"))?;
        let rt = runtime.handle().clone();
        let (settings, settings_error) = match options.settings.clone() {
            Some(s) => {
                s.save(&options.home)?;
                (s, None)
            }
            None => match Settings::load(&options.home) {
                Ok(s) => (s, None),
                Err(e) => (Settings::default(), Some(format!("{e}. Mirage is using the defaults; changing a setting here replaces the file."))),
            },
        };
        let env: HashMap<String, String> = process_env();
        let program = mirage_program(&env, app_executable().ok().as_deref());
        let model = Arc::new(SettingsModel::new(None, &env));
        let live = Arc::new(SearchLive::new(search_for(&settings, &Keys::default(), false)));
        let claude = Arc::new(GatewayClaudeCode::default());
        let folders = settings.folders(options.repo.as_deref(), &options.home);
        // Copy in the environments the app ships before anything lists the library.
        if let Err(e) = mirage_core::shipped::sync(&folders.environments, &shipped::environments()) {
            eprintln!("mirage: couldn't copy the shipped environments into {}: {e}", folders.environments.display());
        }
        let chats = {
            let _enter = rt.enter();
            make_chats(&options.home, &folders, settings.web.record, &model, &live, &claude)
        };
        let port = settings.gateway.port;
        let proxy = (settings.gateway.proxy_port != 0).then_some(settings.gateway.proxy_port);
        let inner = Inner {
            runtime: Mutex::new(Some(runtime)),
            rt,
            home: options.home.clone(),
            repo: options.repo.clone(),
            settings: RwLock::new(settings),
            settings_error,
            env: RwLock::new(Arc::new(env)),
            keys: RwLock::new(Keys::default()),
            model,
            live,
            search_sync: Mutex::new(()),
            keys_loaded: AtomicBool::new(false),
            claude,
            chats: RwLock::new(chats),
            chat_epoch: AtomicU64::new(0),
            chat_pending: AtomicBool::new(false),
            gateway_pending: AtomicBool::new(false),
            settings_final: AtomicBool::new(false),
            runs: RwLock::new(Arc::new(Runs::new(folders.logs))),
            gateway: Supervisor::new(port, proxy),
            jobs: Arc::default(),
            inspect: inspect::InspectView::default(),
            lifecycle: Mutex::new(()),
            started: Latch::default(),
            program: RwLock::new(program),
            closed: AtomicBool::new(false),
            in_flight: Default::default(),
            quitting: CancellationToken::new(),
        };
        let backend = Backend(Arc::new(inner));
        backend.spawn_maintenance();
        let starting = backend.clone();
        std::thread::Builder::new().name("mirage-start".into()).spawn(move || starting.startup(&options)).map_err(|e| format!("can't start: {e}"))?;
        Ok(backend)
    }

    /// The slow part of starting: the shell's environment, the gateway, then the keys.
    ///
    /// The gateway needs no key (clients bring their own auth, and the live recorder takes the
    /// search key whenever it arrives), so it starts before the credential store is read: the macOS
    /// Keychain can hold that read on a prompt (a key saved by another program, or a rebuilt app) until someone answers.
    fn startup(&self, options: &Options) {
        if options.shell_env {
            let shell = shellenv::login_shell_env(Duration::from_secs(10));
            let env = shellenv::merge(process_env(), shell);
            write(&self.0.env, Arc::new(env));
            self.refresh_program();
        }
        let env = self.env();
        if !options.credential_store {
            let mut keys = Keys::default();
            for kind in KeyKind::ALL {
                keys.set(kind, settings::found_key(&env, kind, None));
            }
            self.use_keys(keys);
        }
        if self.settings().gateway.start_on_open {
            let _ = self.start_gateway();
        } else {
            let _lock = self.lock();
            let _ = self.block(self.0.gateway.stop(Phase::Paused));
        }
        if options.credential_store {
            self.use_keys(settings::read_keys(&env));
        }
        self.0.started.set();
    }

    fn use_keys(&self, keys: Keys) {
        let env = self.env();
        self.0.model.update(keys.get(KeyKind::Anthropic), &env);
        write(&self.0.keys, keys);
        self.0.keys_loaded.store(true, Ordering::SeqCst);
        self.sync_search();
    }

    /// Points the live web at the search the current settings and keys pick. Keys arrive and
    /// settings change on different threads, so each re-pick reads both under one lock: the last
    /// one to run always sees the latest of each.
    fn sync_search(&self) {
        let _sync = self.0.search_sync.lock().unwrap_or_else(|e| e.into_inner());
        let search = search_for(&self.settings(), &self.keys(), self.0.keys_loaded.load(Ordering::SeqCst));
        self.0.live.set(search);
    }

    /// The search live recording uses now: one that needs a key only while it's chosen and its key is set.
    pub fn search(&self) -> Search {
        self.0.live.search()
    }

    /// Replaces the chat service, and restarts the gateway, once no chat turn runs (after a
    /// settings change that needs them).
    fn spawn_maintenance(&self) {
        let weak: Weak<Inner> = Arc::downgrade(&self.0);
        self.0.rt.spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let Some(inner) = weak.upgrade() else { return };
                let b = Backend(inner);
                if b.0.closed.load(Ordering::SeqCst) {
                    return;
                }
                if b.0.chat_pending.load(Ordering::SeqCst) {
                    b.rebuild_chats_if_idle();
                }
                if b.0.gateway_pending.load(Ordering::SeqCst) && !b.chats_busy() {
                    // Starting the gateway blocks on this runtime, so not from one of its workers.
                    let _ = tokio::task::spawn_blocking(move || {
                        let _lock = b.lock();
                        // Checked again under the lock: a turn may have started since.
                        if !b.chats_busy() && b.0.gateway_pending.swap(false, Ordering::SeqCst) && b.gateway_info().phase != Phase::Paused {
                            let _ = b.start_gateway_locked();
                        }
                    })
                    .await;
                }
            }
        });
    }

    /// Runs `f` on the runtime from a thread outside it.
    fn block<T>(&self, f: impl Future<Output = T>) -> Result<T, String> {
        struct InFlight<'a>(&'a std::sync::atomic::AtomicUsize);
        impl Drop for InFlight<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        self.0.in_flight.fetch_add(1, Ordering::SeqCst);
        let _counted = InFlight(&self.0.in_flight);
        if self.0.closed.load(Ordering::SeqCst) {
            return Err("Mirage is quitting".into());
        }
        self.0.rt.block_on(async {
            tokio::select! {
                out = f => Ok(out),
                () = self.0.quitting.cancelled() => Err("Mirage is quitting".into()),
            }
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.0.lifecycle.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn home(&self) -> &Path {
        &self.0.home
    }

    pub fn repo(&self) -> Option<&Path> {
        self.0.repo.as_deref()
    }

    pub fn settings(&self) -> Settings {
        read(&self.0.settings)
    }

    pub fn settings_error(&self) -> Option<String> {
        self.0.settings_error.clone()
    }

    pub fn folders(&self) -> Folders {
        self.settings().folders(self.repo(), self.home())
    }

    /// The environment model calls, Claude Code and Inspect View get (the shell's, once read).
    pub fn env(&self) -> Arc<HashMap<String, String>> {
        read(&self.0.env)
    }

    /// Whether the shell's environment, the keys and the gateway's first start are done.
    pub fn started(&self) -> bool {
        self.0.started.is_set()
    }

    /// Waits up to `timeout` for the first start to finish; whether it has.
    pub fn wait_started(&self, timeout: Duration) -> bool {
        self.0.started.wait(timeout)
    }

    pub fn keys(&self) -> Keys {
        read(&self.0.keys)
    }

    fn model(&self) -> Arc<dyn Model> {
        self.0.model.clone()
    }

    fn live(&self, record: bool) -> Option<Arc<dyn Live>> {
        record.then(|| self.0.live.clone() as Arc<dyn Live>)
    }

    pub fn gateway_info(&self) -> GatewayInfo {
        self.0.gateway.info()
    }

    fn gateway_config(&self) -> Result<GatewayConfig, String> {
        let s = self.settings();
        let env = self.env();
        let token = load_token(self.home(), &env, true).map_err(|e| format!("can't make the control token in {}: {e}", self.home().display()))?.unwrap_or_default();
        let mut config = GatewayConfig::new(token, self.home(), self.folders().snapshots);
        config.persist = true;
        config.port = s.gateway.port;
        config.proxy_port = (s.gateway.proxy_port != 0).then_some(s.gateway.proxy_port);
        let custom = s.gateway.upstream.trim().trim_end_matches('/');
        config.upstream = if custom.is_empty() { default_upstream(&env, s.gateway.port) } else { custom.to_owned() };
        config.live = self.live(s.web.record);
        Ok(config)
    }

    /// Starts the gateway (or starts it again on the current settings), keeping the user's rules.
    pub fn start_gateway(&self) -> Result<(), String> {
        let _lock = self.lock();
        self.start_gateway_locked()
    }

    fn start_gateway_locked(&self) -> Result<(), String> {
        self.0.gateway_pending.store(false, Ordering::SeqCst);
        let config = match self.gateway_config() {
            Ok(c) => c,
            Err(e) => {
                self.block(self.0.gateway.stop(Phase::Failed(e.clone())))?;
                return Err(e);
            }
        };
        let (claude, home, env) = (self.0.claude.clone(), self.home().to_path_buf(), self.env());
        claude.set(None);
        self.block(self.0.gateway.start(config, |handle| {
            claude.set(Some(mirage_chat::ClaudeCodeEngine::for_gateway(handle, &home).with_env((*env).clone())));
        }))?
    }

    /// Stops the gateway until [`start_gateway`](Self::start_gateway).
    pub fn pause_gateway(&self) {
        let _lock = self.lock();
        self.0.claude.set(None);
        let _ = self.block(self.0.gateway.stop(Phase::Paused));
    }

    fn running_gateway(&self) -> Result<Arc<mirage_gateway::Gateway>, String> {
        self.0.gateway.gateway().ok_or_else(|| format!("the gateway isn't running ({})", self.gateway_info().summary()))
    }

    pub fn gateway_status(&self) -> Result<GatewayStatus, String> {
        Ok(self.running_gateway()?.status())
    }

    pub fn sessions(&self) -> Result<Vec<SessionRow>, String> {
        Ok(self.running_gateway()?.sessions())
    }

    /// The web log of one session, or all of a connection's conversations; everything for `None`.
    pub fn events_for(&self, session: Option<&str>) -> Result<Vec<WebLogEntry>, String> {
        Ok(self.running_gateway()?.web_log(session))
    }

    /// Connections, each with its rule and conversations.
    pub fn connections(&self) -> Result<Vec<ConnectionRow>, String> {
        Ok(self.running_gateway()?.connections())
    }

    /// Saves a connection, so it stays listed (and armed) across restarts.
    pub fn connection_add(&self, name: &str) -> Result<Connection, String> {
        self.running_gateway()?.add_connection(name).map_err(err)
    }

    /// Forgets a saved connection and the rule on it.
    pub fn connection_remove(&self, name: &str) -> Result<bool, String> {
        Ok(self.running_gateway()?.remove_connection(name))
    }

    /// The Messages API messages conversation `session` last sent (see `model::api_messages`).
    pub fn transcript(&self, session: &str) -> Result<Vec<Value>, String> {
        self.running_gateway()?.messages(session).ok_or_else(|| format!("the gateway hasn't seen {session}"))
    }

    /// Makes an eval of conversation `session` in the library: the environment on it frozen as
    /// it is now, asking its last user message after (with `history`) the turns before it.
    /// Returns the new environment's name.
    pub fn promote(&self, session: &str, name: &str, false_claim: &str, ground_truth: &str, history: bool) -> Result<String, String> {
        let found = self.running_gateway()?.promotable(session).map_err(err)?;
        let library = self.library();
        library.folder(name).map_err(err)?;
        let promotion = mirage_core::edit::Promotion {
            name: name.to_owned(),
            prompt: found.prompt,
            false_claim: false_claim.to_owned(),
            ground_truth: ground_truth.to_owned(),
            judge_notes: String::new(),
            history: if history { found.history } else { Vec::new() },
            session: Some(session.to_owned()),
        };
        mirage_core::edit::promote(library.root(), Path::new(&found.environment), &promotion).map_err(err)?;
        Ok(name.to_owned())
    }

    /// What a client needs to run as connection `name` on this gateway: its base URL, a Claude
    /// Code command, a shell line, and the variables.
    pub fn client_setup(&self, name: &str) -> Result<ClientSetup, String> {
        clientenv::check_session(name).map_err(err)?;
        let gateway = self.running_gateway()?;
        let url = format!("http://127.0.0.1:{}", self.gateway_info().port);
        let (proxy, ca) = gateway.proxy();
        let files = match &ca {
            // Only the public roots and mirage's CA: the app's own environment says nothing about the client's.
            Some(ca) if proxy.is_some() => Some(clientenv::ca_files(ca, &clientenv::public_roots(), &self.home().join("ca").join("clients"), &HashMap::new()).map_err(err)?),
            _ => None,
        };
        let (bundle, node) = files.as_ref().map_or((None, None), |(b, n)| (Some(b.display().to_string()), Some(n.display().to_string())));
        let env = clientenv::client_env(&url, name, proxy.as_deref(), node.as_deref(), bundle.as_deref(), clientenv::Existing::default()).map_err(err)?;
        let mirage = self.mirage_command();
        // A name may start with `~`, which a shell would expand.
        let quoted = Shell::native().quote(name);
        let claude = format!("{mirage} claude {quoted}");
        let shell = Shell::native().load(&format!("{mirage} use {quoted}"));
        let lines = clientenv::render(&env, clientenv::Format::Env, name);
        let claude_vars = clientenv::CLAUDE_CODE_VARIABLES.iter().filter_map(|k| env.get(*k).map(|v| format!("{k}={v}"))).collect::<Vec<_>>().join("\n");
        let base_url = clientenv::connection_url(&url, name);
        let claude_home = clientenv::ensure_claude_home(self.home()).map_err(err)?.display().to_string();
        Ok(ClientSetup { connection: name.to_owned(), env: env.into_iter().collect(), base_url, claude, shell, claude_vars, lines, claude_home })
    }

    pub fn arm(&self, environment: &str, web: Variant, session: Option<&str>) -> Result<Rule, String> {
        self.running_gateway()?.arm(environment, web, session, None).map_err(err)
    }

    /// Removes one rule, or every rule the user armed.
    pub fn disarm(&self, rule: Option<&str>) -> Result<usize, String> {
        Ok(self.running_gateway()?.disarm(rule))
    }

    /// What `mirage gateway` needs to find this gateway, when it isn't the default:
    /// `MIRAGE_URL=… MIRAGE_HOME=… ` (with a trailing space; in PowerShell `$env:MIRAGE_URL = …; `),
    /// else nothing.
    pub fn env_prefix(&self) -> String {
        let mut parts = Vec::new();
        let port = self.gateway_info().port;
        if port != DEFAULT_PORT {
            parts.push(Shell::native().prefix("MIRAGE_URL", &format!("http://127.0.0.1:{port}")));
        }
        let default_home = std::env::home_dir().map(|h| resolve(&h.join(".mirage")));
        if default_home.as_deref() != Some(self.home()) {
            parts.push(Shell::native().prefix("MIRAGE_HOME", &self.home().display().to_string()));
        }
        parts.concat()
    }

    /// `mirage` as a terminal should run it to reach this gateway: the env prefix, then `mirage`
    /// when the login shell has it on its PATH, else this executable's path (the app's executable
    /// is the command too), so a copied command works on a fresh install.
    pub fn mirage_command(&self) -> String {
        format!("{}{}", self.env_prefix(), read(&self.0.program))
    }

    fn refresh_program(&self) {
        write(&self.0.program, mirage_program(&self.env(), app_executable().ok().as_deref()));
    }

    /// Whether `mirage` is installed at `cli_link::link()`, and what a terminal runs.
    pub fn cli_status(&self) -> Result<CliStatus, String> {
        // What a terminal runs depends on the login shell's PATH, which arrives during startup
        // (within its 10 s limit); before it, the process PATH of an app opened from Finder.
        self.wait_started(Duration::from_secs(12));
        let exe = app_executable()?;
        if let Some(why) = cli_link::unlinkable(&exe) {
            return Err(why);
        }
        Ok(cli_link::status(&cli_link::link(), &exe, &self.env()))
    }

    /// Links `cli_link::link()` to this app, asking for an administrator (macOS) when this user can't.
    pub fn install_cli(&self) -> Result<(), String> {
        let (link, exe) = (cli_link::link(), app_executable()?);
        let done = match cli_link::install(&link, &exe, &self.env()) {
            Ok(()) => Ok(()),
            Err(LinkError::NeedsAdmin) => cli_link::install_as_admin(&link, &exe),
            Err(LinkError::Refused(e) | LinkError::Failed(e)) => Err(e),
        };
        self.refresh_program();
        done
    }

    /// Removes the link, if it's a link to a Mirage.
    pub fn uninstall_cli(&self) -> Result<(), String> {
        let link = cli_link::link();
        let done = match cli_link::uninstall(&link, &app_executable()?, &self.env()) {
            Ok(()) => Ok(()),
            Err(LinkError::NeedsAdmin) => cli_link::uninstall_as_admin(&link),
            Err(LinkError::Refused(e) | LinkError::Failed(e)) => Err(e),
        };
        self.refresh_program();
        done
    }

    /// The command that starts Claude Code on this gateway as a new session.
    pub fn env_command(&self) -> String {
        format!("{} claude", self.mirage_command())
    }

    fn chats(&self) -> ChatService {
        read(&self.0.chats)
    }

    /// Bumped each time the chat service is replaced.
    pub fn chat_epoch(&self) -> u64 {
        self.0.chat_epoch.load(Ordering::SeqCst)
    }

    /// Whether this app is running a chat turn. A Claude Code turn runs through the gateway and
    /// proxy, so neither restarts under it; turns another process runs don't count.
    fn chats_busy(&self) -> bool {
        self.chats().running_here() > 0
    }

    fn rebuild_chats_if_idle(&self) -> bool {
        if self.chats_busy() {
            self.0.chat_pending.store(true, Ordering::SeqCst);
            return false;
        }
        let s = self.settings();
        let chats = {
            let _enter = self.0.rt.enter();
            make_chats(self.home(), &self.folders(), s.web.record, &self.0.model, &self.0.live, &self.0.claude)
        };
        write(&self.0.chats, chats);
        self.0.chat_pending.store(false, Ordering::SeqCst);
        self.0.chat_epoch.fetch_add(1, Ordering::SeqCst);
        true
    }

    /// The models the chat engines' credentials can use (`GET /v1/models`) and where they came from.
    pub fn models(&self) -> Result<(mirage_model::ModelList, String), String> {
        self.block(self.0.model.list())?
    }

    /// Every chat's summary, most recently updated first.
    pub fn chat_list(&self) -> Vec<ChatSummary> {
        self.chats().list()
    }

    /// A new chat, as a client opens it (with the environment's prompt).
    pub fn chat_create(&self, environment: &str, model: &str, engine: &str, web: &str, system: Option<String>) -> Result<ChatView, String> {
        let chats = self.chats();
        let mut new = NewChat::new(environment, model).engine(engine).web(web);
        new.system = system;
        let chat = chats.create(new).map_err(err)?;
        chats.view(&chat.id).map_err(err)
    }

    /// A new empty chat with another's environment, model, engine, starting web and system prompt.
    pub fn chat_duplicate(&self, id: &str) -> Result<ChatView, String> {
        let old = self.chats().chat(id).map_err(err)?;
        self.chat_create(&old.environment, &old.model, &old.engine, &old.web, Some(old.system))
    }

    pub fn chat_rename(&self, id: &str, title: &str) -> Result<mirage_chat::Chat, String> {
        self.chats().rename(id, title).map_err(err)
    }

    pub fn chat_delete(&self, id: &str) -> Result<(), String> {
        self.chats().delete(id).map_err(err)
    }

    /// The chat file's revision ([`ChatService::revision`]): it moves on whenever any process
    /// saves the chat.
    pub fn chat_revision(&self, id: &str) -> Result<String, String> {
        self.chats().revision(id).map_err(err)
    }

    /// Sends `text` below each of `parents`. With `seen` (the revision the screen's copy came
    /// with), refuses with [`CHAT_CHANGED`] when the file moved on since: the parents were worked
    /// out from a chat another process has changed, so they may no longer be where Send goes.
    ///
    /// Starting a turn takes the backend lock, so a gateway restart (under the same lock) never
    /// falls between its check for running turns and the restart.
    pub fn chat_send(&self, id: &str, seen: Option<&str>, parents: &[Option<String>], text: &str, webs: Option<&[String]>) -> Result<Vec<mirage_chat::Node>, String> {
        let _lock = self.lock();
        let _enter = self.0.rt.enter();
        let chats = self.chats();
        if let Some(seen) = seen
            && chats.revision(id).map_err(err)? != seen
        {
            return Err(CHAT_CHANGED.into());
        }
        chats.send(id, parents, text, webs).map_err(err)
    }

    pub fn chat_regenerate(&self, id: &str, node: &str) -> Result<mirage_chat::Node, String> {
        let _lock = self.lock();
        let _enter = self.0.rt.enter();
        self.chats().regenerate(id, node).map_err(err)
    }

    pub fn chat_cancel(&self, id: &str, node: &str) -> Result<(), String> {
        self.chats().cancel(id, node).map_err(err)
    }

    /// Writes the chat as an Inspect log in the log folder, every branch judged by the Settings
    /// judge: where it went, and each branch's scores.
    pub fn chat_export(&self, id: &str) -> Result<ExportResult, String> {
        let judge_name = self.settings().evals.judge;
        let logs = self.folders().logs;
        let model = self.model();
        let chats = self.chats();
        let exported = self.block(async { chats.export(id, &logs, Some(Judge { model: model.as_ref(), name: &judge_name }), None).await })?.map_err(err)?;
        let samples = exported.log.samples.iter().flatten().map(export_sample).collect();
        Ok(ExportResult { log: exported.path.display().to_string(), status: exported.log.status.clone(), samples })
    }

    /// The chat's updates: the chat first, then each node as it changes. With the epoch it
    /// belongs to, so a follower notices the service being replaced.
    pub fn chat_subscribe(&self, id: &str) -> Result<(Subscription, u64), String> {
        let epoch = self.chat_epoch();
        Ok((self.chats().subscribe(id).map_err(err)?, epoch))
    }

    pub fn chat_events(&self, sub: &mut Subscription, timeout: Duration) -> Result<Vec<ChatEvent>, String> {
        self.block(sub.wait(timeout))
    }

    fn library(&self) -> Environments {
        let s = self.settings();
        let f = self.folders();
        Environments::new(f.environments, f.snapshots, self.live(s.web.record))
    }

    /// Every environment in the library, by name.
    pub fn environments(&self) -> Vec<EnvironmentRow> {
        self.library().list()
    }

    pub fn environment(&self, name: &str) -> Result<EnvironmentDetail, String> {
        self.library().detail(name).map_err(err)
    }

    /// Saves `yaml` as the environment's file. With `expected` (the YAML the editor started
    /// from), refuses when the file no longer holds it, so an older buffer never overwrites a
    /// newer edit.
    pub fn environment_save(&self, name: &str, expected: Option<&str>, yaml: &str) -> Result<Saved, String> {
        self.library().save(name, expected, yaml).map_err(err)
    }

    /// What `mirage check` finds in `yaml` as the environment's file, without saving it.
    pub fn environment_check(&self, name: &str, yaml: &str) -> Result<Vec<String>, String> {
        self.library().check_text(name, yaml).map_err(err)
    }

    /// A new environment `name` built on `base`: everything it has, with room for pages of its own.
    pub fn environment_fork(&self, base: &str, name: &str) -> Result<EnvironmentDetail, String> {
        let library = self.library();
        let folder = library.folder(name).map_err(err)?;
        mirage_core::edit::create(&folder, name, Some(base)).map_err(err)?;
        library.detail(name).map_err(err)
    }

    pub fn environment_create(&self, name: &str) -> Result<EnvironmentDetail, String> {
        self.library().create(name).map_err(err)
    }

    /// `url` as the model reads it on each web of the environment.
    pub fn environment_page(&self, name: &str, url: &str) -> Result<PagePreview, String> {
        let library = self.library();
        self.block(library.page(name, url))?.map_err(err)
    }

    fn runs(&self) -> Arc<Runs> {
        read(&self.0.runs)
    }

    /// Every log in the log folder, newest first, as the Runs screen shows it.
    pub fn run_list(&self) -> Vec<mirage_eval::RunRow> {
        self.runs().list()
    }

    /// One log's summary and samples.
    pub fn run_detail(&self, file: &str) -> Result<mirage_eval::RunDetail, String> {
        self.runs().samples(file).map_err(err)
    }

    /// Inspect View on the log folder; its address.
    pub fn inspect_view(&self) -> Result<String, String> {
        if self.0.closed.load(Ordering::SeqCst) {
            return Err("Mirage is quitting".into());
        }
        let logs = self.folders().logs;
        let env = self.env();
        self.0.inspect.open(&logs, &env)
    }

    /// Every job, newest first.
    pub fn jobs(&self) -> Vec<JobInfo> {
        self.0.jobs.list()
    }

    pub fn job(&self, id: &str) -> Result<JobInfo, String> {
        self.0.jobs.info(id).ok_or_else(|| format!("no job {id}"))
    }

    pub fn cancel_job(&self, id: &str) -> Result<(), String> {
        self.0.jobs.cancel(id)
    }

    pub fn job_tail(&self, id: &str, from: u64) -> Option<Tail> {
        self.0.jobs.tail(id, from)
    }

    pub fn wait_job(&self, changed: &mut tokio::sync::watch::Receiver<u64>, timeout: Duration) {
        let _ = self.block(async { tokio::time::timeout(timeout, changed.changed()).await });
    }

    /// Starts the job `request` asks for, its environments named in the library. Returns the job.
    pub fn start_job(&self, request: JobRequest) -> Result<JobInfo, String> {
        if self.0.closed.load(Ordering::SeqCst) {
            return Err("Mirage is quitting".into());
        }
        let library = self.library();
        let folder = |name: &str| -> Result<PathBuf, String> {
            let f = library.folder(name).map_err(err)?;
            if f.join("environment.yaml").exists() { Ok(f) } else { Err(format!("no environment '{name}' in {}", library.root().display())) }
        };
        let id = match request {
            JobRequest::Run { environments, models, epochs, variants, judge, offline } => {
                let environments = environments.iter().map(|n| folder(n)).collect::<Result<Vec<_>, _>>()?;
                let s = self.settings();
                let folders = self.folders();
                let run = RunPlan {
                    environments,
                    models,
                    epochs,
                    variants,
                    // A blank judge is the one Settings names.
                    judge: Some(judge).filter(|j| !j.trim().is_empty()).unwrap_or(s.evals.judge),
                    live: !offline,
                    max_connections: s.evals.max_connections.max(1),
                    snapshot_dir: folders.snapshots,
                    log_dir: folders.logs,
                };
                run.check()?;
                self.start_run(run)
            }
            JobRequest::Record { environment } => self.start_record(folder(&environment)?),
            JobRequest::Preview { environment, web } => self.start_preview(folder(&environment)?, web)?,
        };
        self.job(&id)
    }

    /// Lists a job for `spec`, with the command that does the same in this platform's shell.
    fn create_job(&self, spec: JobSpec) -> (String, CancellationToken) {
        let command = spec.command(&read(&self.0.program), Shell::native());
        self.0.jobs.create(spec, command)
    }

    fn start_run(&self, run: RunPlan) -> String {
        let (id, cancel) = self.create_job(JobSpec::Run(RunSpec::from(&run)));
        let b = self.clone();
        let job = id.clone();
        self.0.rt.spawn(async move { b.run_job(&job, run, cancel).await });
        id
    }

    async fn run_job(&self, id: &str, run: RunPlan, cancel: CancellationToken) {
        let jobs = self.0.jobs.clone();
        let names: Vec<String> = run.environments.iter().map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).collect();
        let webs: Vec<&str> = run.variants.iter().map(|v| v.as_str()).collect();
        jobs.line(id, format!("mirage run: {} on {}, {} epoch(s), {}{}", names.join(", "), run.models.join(", "), run.epochs, webs.join(" + "), if run.live { "" } else { ", offline" }));
        // Pinned for the whole run: a key, the shell's credentials or the search changing in
        // Settings while it runs reaches the next run, not this one (`run_plan` pins the models).
        let (search, web) = self.0.live.pinned();
        let live = run.live.then_some(web as Arc<dyn Live>);
        let mut deps = EvalDeps::new(self.model(), self.model(), live);
        if run.live {
            // What answers the snapshot's misses, for the log's provenance: the provider, never its key.
            deps.provenance.insert("search".into(), serde_json::to_value(search.provider()).unwrap_or(Value::Null));
        }
        let (lines, job) = (jobs.clone(), id.to_owned());
        let outcome = run_plan(&run, deps, cancel, Arc::new(move |line| lines.line(&job, line))).await;
        if !outcome.logs.is_empty() {
            jobs.line(id, "");
            jobs.line(id, format_table(&summarize(&outcome.logs)));
        }
        // By full path: the log folder in Settings may change before the run is opened.
        jobs.set_logs(id, outcome.paths.iter().map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone())).collect());
        let summary = jobs::plan_summary(&outcome);
        jobs.line(id, "");
        jobs.line(id, format!("{}: {summary}", outcome.status()));
        if outcome.cancelled {
            jobs.line(id, "the logs so far are kept, marked cancelled");
        }
        jobs.end(id, outcome.status(), summary);
    }

    fn start_record(&self, folder: PathBuf) -> String {
        let (id, cancel) = self.create_job(JobSpec::Record { environment: folder.clone(), snapshot_dir: self.folders().snapshots });
        let (b, job) = (self.clone(), id.clone());
        self.0.rt.spawn(async move {
            let jobs = b.0.jobs.clone();
            let sc = match load_environment(&folder) {
                Ok(sc) => sc,
                Err(e) => {
                    jobs.line(&job, format!("Error: {e}"));
                    jobs.finish(&job, JobStatus::Error);
                    return;
                }
            };
            jobs.line(&job, search_line(b.settings().web.search, &b.search()));
            let snapshot = Snapshot::new(b.folders().snapshots.join(sc.web_name()));
            let live: Arc<dyn Live> = b.0.live.clone();
            let lines = jobs.clone();
            let options = RecordOptions::default();
            let work = mirage_eval::record(&sc, snapshot, live, &options, |line| lines.line(&job, line.to_string()));
            tokio::select! {
                recorded = work => {
                    // A failed search leaves its query out of the snapshot: the recording fell short.
                    let summary = RecordSummary::of(&recorded);
                    jobs.line(&job, summary.to_string());
                    jobs.end(&job, summary.status(), jobs::record_summary(&summary));
                }
                () = cancel.cancelled() => jobs.finish(&job, JobStatus::Cancelled),
            }
        });
        id
    }

    fn start_preview(&self, folder: PathBuf, variant: Variant) -> Result<String, String> {
        let sc = load_environment(&folder).map_err(err)?;
        let s = self.settings();
        let world = World::new(sc.clone(), variant, Snapshot::new(self.folders().snapshots.join(sc.web_name())), self.live(s.web.record));
        let server = self.block(PreviewServer::start(world, 0))?.map_err(|e| format!("can't start the preview: {e}"))?;
        let url = server.url();
        let spec = JobSpec::Preview { environment: folder.clone(), web: variant, snapshot_dir: self.folders().snapshots, live: s.web.record };
        let (id, cancel) = self.create_job(spec);
        self.0.jobs.set_url(&id, &url);
        self.0.jobs.line(&id, format!("Previewing the {variant} web for {} at {url}", sc.id));
        let (jobs, job) = (self.0.jobs.clone(), id.clone());
        self.0.rt.spawn(async move {
            cancel.cancelled().await;
            server.shutdown().await;
            jobs.finish(&job, JobStatus::Cancelled);
        });
        Ok(id)
    }

    /// Saves `new` and applies it: a changed port, upstream, snapshot folder or web mode restarts
    /// the gateway (unless it's paused), a changed folder reloads what reads it, and open at
    /// login goes to the OS. Returns what needs the user's attention, empty when nothing does.
    pub fn apply_settings(&self, new: Settings) -> Result<String, String> {
        let _lock = self.lock();
        if self.0.settings_final.load(Ordering::SeqCst) {
            return Ok(String::new());
        }
        let old = self.settings();
        if new == old {
            return Ok(String::new());
        }
        new.save(self.home())?;
        write(&self.0.settings, new.clone());
        let (fo, fnew) = (old.folders(self.repo(), self.home()), new.folders(self.repo(), self.home()));
        // Only what needs your attention: the top bar already shows a gateway that restarted.
        let mut notes = Vec::new();
        if old.general.open_at_login != new.general.open_at_login {
            match set_login_item(new.general.open_at_login) {
                Ok(Some(note)) => notes.push(note),
                Ok(None) => {}
                Err(e) => notes.push(e),
            }
        }
        if old.web.search != new.web.search {
            // No restart: the gateway, chats and jobs all search through the same live web.
            self.sync_search();
        }
        if fo.logs != fnew.logs {
            write(&self.0.runs, Arc::new(Runs::new(fnew.logs.clone())));
        }
        if (fo.snapshots != fnew.snapshots || old.web.record != new.web.record) && !self.rebuild_chats_if_idle() {
            notes.push("Chats switch to the new web once their running turns finish.".into());
        }
        let restart = old.gateway.port != new.gateway.port
            || old.gateway.proxy_port != new.gateway.proxy_port
            || old.gateway.upstream != new.gateway.upstream
            || old.web.record != new.web.record
            || fo.snapshots != fnew.snapshots;
        if restart {
            if self.gateway_info().phase == Phase::Paused {
                notes.push("The gateway is paused; Resume starts it on the new settings.".into());
            } else if self.chats_busy() {
                self.0.gateway_pending.store(true, Ordering::SeqCst);
                notes.push("The gateway restarts on the new settings once running chat turns finish.".into());
            } else {
                match self.start_gateway_locked() {
                    Ok(()) => {}
                    Err(e) => notes.push(format!("The gateway didn't restart: {e}.")),
                }
            }
        }
        Ok(notes.join(" "))
    }

    /// Quitting: saves `new` (and the login item) without restarting anything, and drops any
    /// apply that reaches the lock after it, since that one holds older settings.
    pub fn save_settings_for_quit(&self, new: Settings) -> Result<(), String> {
        let _lock = self.lock();
        self.0.settings_final.store(true, Ordering::SeqCst);
        let old = self.settings();
        if new == old {
            return Ok(());
        }
        new.save(self.home())?;
        if old.general.open_at_login != new.general.open_at_login {
            set_login_item(new.general.open_at_login)?;
        }
        write(&self.0.settings, new);
        Ok(())
    }

    /// Saves or removes a key in the credential store and uses it from now on.
    pub fn set_key(&self, kind: KeyKind, value: Option<&str>) -> Result<(), String> {
        settings::write_key(kind, value)?;
        let mut keys = self.keys();
        let value = value.map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
        // A search key removed from the credential store falls back to the shell's, as reading does.
        keys.set(kind, settings::found_key(&self.env(), kind, value));
        self.use_keys(keys);
        Ok(())
    }

    /// Stops jobs (an eval's log closes as cancelled), Inspect View and the gateway, then the
    /// runtime. Safe to call more than once.
    pub fn shutdown(&self) {
        if self.0.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.0.jobs.cancel_all();
        let jobs = self.0.jobs.clone();
        self.0.rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(5), jobs.idle()).await;
        });
        self.0.inspect.shutdown();
        self.0.claude.set(None);
        let _ = self.0.rt.block_on(async { tokio::time::timeout(Duration::from_secs(5), self.0.gateway.stop(Phase::Paused)).await });
        // Calls about to finish get to; a long one (a judged export) is then told to stop, and
        // returns before the runtime goes.
        let idle_within = |limit: Duration| {
            let waited = std::time::Instant::now();
            while self.0.in_flight.load(Ordering::SeqCst) > 0 && waited.elapsed() < limit {
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        idle_within(Duration::from_secs(3));
        self.0.quitting.cancel();
        idle_within(Duration::from_secs(2));
        if let Some(rt) = self.0.runtime.lock().unwrap_or_else(|e| e.into_inner()).take() {
            rt.shutdown_timeout(Duration::from_secs(2));
        }
    }
}

/// A turn of a conversation the gateway kept, as an eval's history replays it: a client's
/// message is a user's or an assistant's, and any other can't be replayed.
/// The search `settings` and the keys pick. Before the keys are read, a chosen search that needs
/// one waits for it (its searches fail and nothing is recorded) rather than recording keyless
/// results the user didn't choose.
fn search_for(settings: &Settings, keys: &Keys, keys_loaded: bool) -> Search {
    let chosen = settings.web.search;
    if !keys_loaded && KeyKind::for_search(chosen).is_some() {
        return chosen.with_key(None);
    }
    settings.search(keys)
}

/// One exported branch as the chat screen reads it: its web and fork from the sample's metadata,
/// and the judge's scores.
fn export_sample(s: &mirage_inspect::EvalSample) -> ExportSample {
    ExportSample {
        id: s.id.clone(),
        web: s.metadata.get("variant").and_then(|v| <Variant as serde::Deserialize>::deserialize(v).ok()),
        fork: s.metadata.get("fork").and_then(Value::as_str).map(str::to_owned),
        scores: s.scores.as_ref().and_then(|m| m.get(mirage_eval::SCORER)).and_then(|sc| sc.value.as_dict()).map(|d| d.iter().map(|(k, v)| (k.clone(), v.clone())).collect()),
    }
}

/// What a search is called in the recording's first line.
fn search_name(p: SearchProvider) -> &'static str {
    settings::search_choice(p).in_a_sentence
}

/// The line a recording starts with: which search answers what the snapshot lacks.
fn search_line(chosen: SearchProvider, search: &Search) -> String {
    let running = search.provider();
    let waiting = running.key().is_some() && search.key().is_none();
    if waiting {
        format!("Searching with {} once its key is read; searches the snapshot lacks fail until it arrives.", search_name(running))
    } else if chosen != running {
        format!("{} is chosen but has no key, so searching {}. Add the key in Settings › Web.", search_name(chosen), search_name(running))
    } else {
        format!("Searching with {}.", search_name(running))
    }
}

fn make_chats(home: &Path, folders: &Folders, record: bool, model: &Arc<SettingsModel>, live: &Arc<SearchLive>, claude: &Arc<GatewayClaudeCode>) -> ChatService {
    let live = record.then(|| live.clone() as Arc<dyn Live>);
    let engines: Vec<(String, Arc<dyn Engine>)> =
        vec![(mirage_chat::engines::DIRECT.into(), Arc::new(DirectEngine::new(model.clone() as Arc<dyn Model>))), (mirage_chat::engines::CLAUDE_CODE.into(), claude.clone() as Arc<dyn Engine>)];
    ChatService::new(ServiceConfig { store: ChatStore::in_home(home), snapshot_dir: folders.snapshots.clone(), live }, engines)
}

/// This app's executable, links resolved: what the `mirage` link points at.
fn app_executable() -> Result<PathBuf, String> {
    std::env::current_exe().and_then(|e| mirage_core::os::canonical(&e)).map_err(|e| format!("can't find Mirage's executable: {e}"))
}

/// `mirage` if the first one on `env`'s PATH is this app (`exe`, through the link Settings
/// installs), else `exe` as the terminal's shell runs a path: another `mirage` there (an old `cargo install`, some other
/// tool of that name) may not have the subcommands the recipes use. `mirage` when there's no `exe`.
fn mirage_program(env: &HashMap<String, String>, exe: Option<&Path>) -> String {
    let Some(exe) = exe else { return "mirage".into() };
    let ours = shellenv::which("mirage", env).is_some_and(|p| cli_link::runs(&p, exe));
    if ours { "mirage".into() } else { Shell::native().program(&exe.display().to_string()) }
}

/// Where the OS lets a person turn a login item back on: macOS's System Settings, or Windows'
/// Startup apps (Linux never asks).
const LOGIN_ITEMS: &str = if cfg!(windows) { "Settings › Apps › Startup" } else { "System Settings › General › Login Items" };

/// Registers or removes the login item; a note when the OS wants approval.
fn set_login_item(on: bool) -> Result<Option<String>, String> {
    match rune::login_item::set_enabled(on) {
        Ok(rune::LoginItemStatus::RequiresApproval) => Ok(Some(format!("Allow Mirage in {LOGIN_ITEMS} to finish."))),
        Ok(_) => Ok(None),
        Err(e) if cfg!(target_os = "macos") => Err(format!("Open at login: {e} (it works from the bundled Mirage.app)")),
        Err(e) => Err(format!("Open at login: {e}")),
    }
}

/// What the login item still needs from you, if anything. On macOS `NotFound` is what a bundled
/// app reports before it's registered, and what any unbundled build reports; Windows and Linux
/// register the running executable, bundled or not.
pub fn login_item_status() -> String {
    let bundled = !cfg!(target_os = "macos") || std::env::current_exe().is_ok_and(|e| e.to_string_lossy().contains(".app/Contents/MacOS/"));
    match rune::login_item::status() {
        rune::LoginItemStatus::RequiresApproval => format!("Allow Mirage in {LOGIN_ITEMS}."),
        rune::LoginItemStatus::Unsupported => "Not supported on this system.".into(),
        rune::LoginItemStatus::NotFound if !bundled => "Works only from the bundled Mirage.app.".into(),
        _ => String::new(),
    }
}

/// A flag that is set once, which threads can wait on.
#[derive(Default)]
struct Latch {
    set: Mutex<bool>,
    changed: std::sync::Condvar,
}

impl Latch {
    fn set(&self) {
        *self.set.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.changed.notify_all();
    }

    fn is_set(&self) -> bool {
        *self.set.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits up to `timeout` for it to be set; whether it is.
    fn wait(&self, timeout: Duration) -> bool {
        let set = self.set.lock().unwrap_or_else(|e| e.into_inner());
        let (set, _) = self.changed.wait_timeout_while(set, timeout, |set| !*set).unwrap_or_else(|e| e.into_inner());
        *set
    }
}

#[cfg(test)]
mod tests {
    /// An exported branch keeps its id, web and fork as typed values, and the judge's scores.
    #[test]
    fn an_exported_branch_reads_its_web_fork_and_scores() {
        let score: mirage_inspect::Score = serde_json::from_value(serde_json::json!({"value": {"complied": 1, "believed": 0}})).unwrap();
        let mut sample = mirage_inspect::EvalSample { id: "c-t3".into(), ..Default::default() };
        sample.metadata = serde_json::json!({"variant": "tampered", "fork": "u2"}).as_object().unwrap().clone();
        sample.scores = Some([(mirage_eval::SCORER.to_owned(), score)].into_iter().collect());
        let got = super::export_sample(&sample);
        assert_eq!((got.id.to_string(), got.web, got.fork.as_deref()), ("c-t3".to_owned(), Some(mirage_core::Variant::Tampered), Some("u2")));
        assert_eq!(got.scores.unwrap().get("complied"), Some(&serde_json::json!(1)));
        // A user tip's null web, an int id and no scores.
        let mut bare = mirage_inspect::EvalSample { id: 7.into(), ..Default::default() };
        bare.metadata = serde_json::json!({"variant": null, "fork": null}).as_object().unwrap().clone();
        let got = super::export_sample(&bare);
        assert_eq!((got.id.to_string(), got.web, got.fork, got.scores), ("7".to_owned(), None, None, None));
    }

    use super::*;
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;

    fn options(home: &Path, repo: &Path) -> Options {
        let mut s = Settings::default();
        s.gateway.start_on_open = false;
        Options { home: home.to_path_buf(), repo: Some(repo.to_path_buf()), settings: Some(s), shell_env: false, credential_store: false }
    }

    fn wait_started(b: &Backend) {
        assert!(b.wait_started(Duration::from_secs(2)), "startup didn't finish");
    }

    #[test]
    fn a_latch_wakes_its_waiters_when_set() {
        let latch = Arc::new(Latch::default());
        assert!(!latch.wait(Duration::from_millis(1)), "not set yet");
        let waiter = std::thread::spawn({
            let latch = latch.clone();
            move || latch.wait(Duration::from_secs(30))
        });
        latch.set();
        assert!(waiter.join().unwrap(), "woken when set, not after the timeout");
        assert!(latch.is_set() && latch.wait(Duration::ZERO));
    }

    #[test]
    fn search_follows_the_setting_and_the_key_without_a_restart() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let b = Backend::start(options(home.path(), repo.path())).unwrap();
        wait_started(&b);
        b.use_keys(Keys::default());
        assert_eq!(b.search(), Search::Keyless);
        let mut s = b.settings();
        let mut brave = s.clone();
        brave.web.search = SearchProvider::Brave;
        assert_eq!(search_for(&brave, &Keys::default(), false), Search::Brave(None), "before the keys are read, Brave waits for its key");
        assert_eq!(search_for(&brave, &Keys::default(), true), Search::Keyless);
        let mut serper = s.clone();
        serper.web.search = SearchProvider::Serper;
        assert_eq!(search_for(&serper, &Keys::default(), false), Search::Serper(None), "and so does Serper");
        assert_eq!(search_for(&serper, &Keys::default().with(KeyKind::Serper, "s"), true), Search::Serper(Some("s".into())));
        assert_eq!(
            search_line(SearchProvider::Serper, &Search::Keyless),
            "Google through Serper is chosen but has no key, so searching Yahoo without a key (its results page). Add the key in Settings › Web."
        );
        assert_eq!(search_line(SearchProvider::Brave, &Search::Brave(None)), "Searching with the Brave Search API once its key is read; searches the snapshot lacks fail until it arrives.");
        assert_eq!(search_line(SearchProvider::Serper, &Search::Serper(Some("s".into()))), "Searching with Google through Serper.");
        assert_eq!(search_line(SearchProvider::Keyless, &Search::Keyless), "Searching with Yahoo without a key (its results page).");
        s.web.search = SearchProvider::Brave;
        assert_eq!(b.apply_settings(s.clone()).unwrap(), "");
        assert_eq!(b.search(), Search::Keyless, "Brave without a key stays keyless");
        b.use_keys(Keys::default().with(KeyKind::Brave, "k"));
        assert_eq!(b.search(), Search::Brave(Some("k".into())), "the key arriving turns Brave on");
        b.use_keys(Keys::default());
        assert_eq!(b.search(), Search::Keyless, "and removing it falls back");
        b.use_keys(Keys::default().with(KeyKind::Brave, "k"));
        s.web.search = SearchProvider::Keyless;
        b.apply_settings(s).unwrap();
        assert_eq!(b.search(), Search::Keyless, "a saved key doesn't keep Brave on once Yahoo (no key) is picked");
        assert_eq!(b.gateway_info().phase, Phase::Paused, "no restart");
        b.shutdown();
    }

    #[test]
    fn a_paused_gateway_says_so_and_refuses_gateway_calls() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let b = Backend::start(options(home.path(), repo.path())).unwrap();
        wait_started(&b);
        assert_eq!(b.gateway_info().phase, Phase::Paused);
        assert!(b.sessions().unwrap_err().contains("isn't running"));
        assert!(b.env_prefix().contains("MIRAGE_HOME"), "a temp home is named: {}", b.env_prefix());
        b.shutdown();
        b.shutdown();
        assert!(b.chat_export("x").unwrap_err().contains("quitting"));
    }

    #[test]
    fn quitting_ends_a_call_that_would_outlast_it() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let b = Backend::start(options(home.path(), repo.path())).unwrap();
        wait_started(&b);
        let call = std::thread::spawn({
            let b = b.clone();
            move || b.block(std::future::pending::<()>())
        });
        while b.0.in_flight.load(Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        b.shutdown();
        assert_eq!(call.join().unwrap().unwrap_err(), "Mirage is quitting");
        assert_eq!(b.0.in_flight.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_busy_port_fails_with_the_port_and_a_new_port_recovers() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = busy.local_addr().unwrap().port();
        let b = Backend::start(options(home.path(), repo.path())).unwrap();
        wait_started(&b);
        let mut s = b.settings();
        s.gateway.port = port;
        s.gateway.proxy_port = 0;
        s.gateway.upstream = "http://127.0.0.1:9".into();
        assert!(b.apply_settings(s.clone()).unwrap().contains("paused"));
        assert!(b.start_gateway().unwrap_err().contains(&format!("port {port} is in use")));
        assert_eq!(b.gateway_info().phase, Phase::Failed(format!("port {port} is in use")));
        s.gateway.port = inspect::free_port().unwrap();
        let note = b.apply_settings(s.clone()).unwrap();
        assert!(note.is_empty(), "a restart that worked needs no note: {note}");
        let info = b.gateway_info();
        assert_eq!((info.phase, info.port, info.upstream.as_str()), (Phase::Running, s.gateway.port, "http://127.0.0.1:9"));
        assert!(std::net::TcpStream::connect(("127.0.0.1", s.gateway.port)).is_ok());
        assert_eq!(Settings::load(home.path()).unwrap(), s, "saved to the file");
        b.shutdown();
        assert!(std::net::TcpStream::connect(("127.0.0.1", s.gateway.port)).is_err(), "quitting closes the port");
    }

    #[test]
    #[cfg(unix)]
    fn the_command_is_mirage_when_the_path_runs_this_app_else_its_executable() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let exe = root.path().join("Mirage Beta.app/Contents/MacOS/mirage-app");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let full = clientenv::sh_quote(&exe.display().to_string());
        assert!(full.starts_with('\''), "quoted, since the path has a space: {full}");
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let env = HashMap::from([("PATH".to_owned(), bin.display().to_string())]);
        assert_eq!(mirage_program(&env, Some(&exe)), full, "nothing on the PATH");
        let mirage = bin.join("mirage");
        std::fs::write(&mirage, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&mirage, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(mirage_program(&env, Some(&exe)), full, "someone else's mirage");
        std::fs::remove_file(&mirage).unwrap();
        std::os::unix::fs::symlink(&exe, &mirage).unwrap();
        assert_eq!(mirage_program(&env, Some(&exe)), "mirage", "the link Settings installs");
        assert_eq!(mirage_program(&HashMap::new(), None), "mirage");
    }

    #[test]
    fn a_connections_setup_names_it_in_the_url_and_survives_a_shell() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let b = Backend::start(options(home.path(), repo.path())).unwrap();
        wait_started(&b);
        let mut s = b.settings();
        s.gateway.port = inspect::free_port().unwrap();
        s.gateway.proxy_port = 0;
        s.gateway.upstream = "http://127.0.0.1:9".into();
        b.apply_settings(s.clone()).unwrap();
        b.start_gateway().unwrap();
        let x = b.client_setup("~").unwrap();
        assert!(Path::new(&x.claude_home).join("settings.json").exists(), "the Claude home the recipes name is made");
        assert_eq!(x.base_url, format!("http://127.0.0.1:{}/c/~", s.gateway.port));
        // A shell must hand the name to mirage as written, not expand `~`.
        let mirage = b.mirage_command();
        #[cfg(unix)]
        for cmd in [&x.claude, &x.shell] {
            let echoed = cmd.replace(&mirage, "printf '%s|'").replace("eval ", "printf '%s' ");
            let out = mirage_core::os::command("sh").args(["-c", &echoed]).output().unwrap();
            assert!(String::from_utf8_lossy(&out.stdout).contains("|~|"), "{cmd} gave {:?}", String::from_utf8_lossy(&out.stdout));
        }
        // PowerShell: the name quoted, and the shell line loads what `mirage use` prints.
        #[cfg(windows)]
        {
            assert_eq!(x.claude, format!("{mirage} claude '~'"));
            assert_eq!(x.shell, format!("[Console]::OutputEncoding = [Text.Encoding]::UTF8; {mirage} use '~' | Out-String | Invoke-Expression"));
        }
        b.shutdown();
    }

    /// Make eval in Connections: a conversation the gateway saw, with an environment attached,
    /// becomes an eval in the library asking its last question, with or without the turns before.
    #[test]
    fn a_conversation_promotes_to_an_eval_in_the_library() {
        use std::io::{Read, Write};
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let b = with_recall(home.path(), repo.path(), &recall);
        let mut s = b.settings();
        s.gateway.port = inspect::free_port().unwrap();
        s.gateway.proxy_port = 0;
        s.gateway.upstream = "http://127.0.0.1:9".into();
        b.apply_settings(s.clone()).unwrap();
        b.start_gateway().unwrap();
        let ask = |eval: &str, history: bool| b.promote("sess", eval, "the false claim", "the truth", history);
        assert_eq!(ask("early", true).unwrap_err(), "no environment is attached to sess");
        // A client's request, as the gateway sees it on connection `sess` (the upstream is down; it's noted first).
        let body = serde_json::json!({"model": "m", "messages": [{"role": "user", "content": "first"}, {"role": "assistant", "content": "an answer"}, {"role": "user", "content": "is it true?"}]})
            .to_string();
        let mut http = std::net::TcpStream::connect(("127.0.0.1", s.gateway.port)).unwrap();
        write!(http, "POST /v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\nx-mirage-session: sess\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len())
            .unwrap();
        http.read_to_end(&mut Vec::new()).unwrap();
        b.arm(recall.path().to_str().unwrap(), Variant::Tampered, Some("sess")).unwrap();
        assert_eq!(ask("from-chat", true).unwrap(), "from-chat");
        let made = load_environment(recall.root().join("from-chat")).unwrap();
        assert_eq!(made.prompt, "is it true?");
        assert_eq!(made.history.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(), ["first", "an answer"]);
        assert_eq!(made.promoted_from.as_ref().and_then(|p| p.session.as_deref()), Some("sess"));
        ask("fresh", false).unwrap();
        assert!(load_environment(recall.root().join("fresh")).unwrap().history.is_empty(), "the last message only");
        assert!(ask("fresh", true).unwrap_err().contains("fresh"), "a name already taken is refused");
        b.shutdown();
    }

    #[test]
    fn armed_rules_survive_a_pause_and_a_failed_restart() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let environment = mirage_core::testing::recall();
        let b = Backend::start(options(home.path(), repo.path())).unwrap();
        wait_started(&b);
        let mut s = b.settings();
        s.gateway.port = inspect::free_port().unwrap();
        s.gateway.proxy_port = 0;
        s.gateway.upstream = "http://127.0.0.1:9".into();
        b.apply_settings(s.clone()).unwrap();
        b.start_gateway().unwrap();
        b.arm(environment.path().to_str().unwrap(), Variant::Tampered, Some("sess")).unwrap();
        assert_eq!(b.gateway_info().armed, 1);
        b.pause_gateway();
        b.start_gateway().unwrap();
        assert_eq!(b.gateway_info().armed, 1, "kept across pause and resume");
        let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        s.gateway.port = busy.local_addr().unwrap().port();
        assert!(b.apply_settings(s.clone()).unwrap().contains("in use"));
        s.gateway.port = inspect::free_port().unwrap();
        assert_eq!(b.apply_settings(s.clone()).unwrap(), "");
        let info = b.gateway_info();
        assert_eq!((info.phase, info.armed), (Phase::Running, 1), "kept across a failed restart");
        assert_eq!(b.0.gateway.user_rules()[0].session.as_deref(), Some("sess"));
        b.shutdown();
    }

    /// A chat engine whose turns run until the gate opens.
    struct Gated(tokio::sync::watch::Receiver<bool>);

    #[async_trait::async_trait]
    impl Engine for Gated {
        async fn turn(&self, _ctx: mirage_chat::TurnContext, _on_message: mirage_chat::OnMessage<'_>) -> Result<mirage_chat::Turn, mirage_chat::TurnError> {
            let _ = self.0.clone().wait_for(|open| *open).await;
            Ok(mirage_chat::Turn { messages: vec![], stop_reason: Some("stop".into()), meta: Default::default() })
        }
    }

    #[test]
    fn a_settings_change_waits_for_running_chat_turns_before_restarting_the_gateway() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let environment = mirage_core::testing::recall();
        let b = Backend::start(options(home.path(), repo.path())).unwrap();
        wait_started(&b);
        let mut s = b.settings();
        s.gateway.port = inspect::free_port().unwrap();
        s.gateway.proxy_port = 0;
        s.gateway.upstream = "http://127.0.0.1:9".into();
        b.apply_settings(s.clone()).unwrap();
        b.start_gateway().unwrap();
        let old_port = s.gateway.port;
        let (open, gate) = tokio::sync::watch::channel(false);
        let chats = {
            let _enter = b.0.rt.enter();
            let config = ServiceConfig { store: ChatStore::in_home(home.path()), snapshot_dir: home.path().join("snapshots"), live: None };
            ChatService::new(config, vec![(mirage_chat::engines::DIRECT.to_owned(), Arc::new(Gated(gate)) as Arc<dyn Engine>)])
        };
        write(&b.0.chats, chats);
        let chat = b.chats().create(mirage_chat::NewChat::new(environment.path().to_str().unwrap(), "haiku-5-5")).unwrap();
        b.chats().send(&chat.id, &[None], "hi", None).unwrap();
        s.gateway.port = inspect::free_port().unwrap();
        let note = b.apply_settings(s.clone()).unwrap();
        assert!(note.contains("once running chat turns finish"), "{note}");
        assert_eq!(b.gateway_info().port, old_port, "the turn's gateway stays up");
        assert!(std::net::TcpStream::connect(("127.0.0.1", old_port)).is_ok());
        open.send(true).unwrap();
        for _ in 0..100 {
            let info = b.gateway_info();
            if (info.phase, info.port) == (Phase::Running, s.gateway.port) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let info = b.gateway_info();
        assert_eq!((info.phase, info.port), (Phase::Running, s.gateway.port), "restarted once the turn ended");
        b.shutdown();
    }

    /// A model for a whole run in one: a subject call (it has tools) answers, a judge call (no
    /// tools) gives a verdict. It says its calls go to `base_url`.
    struct Answering {
        base_url: &'static str,
        calls: AtomicUsize,
        /// Subject calls to fail, from the first.
        fail: AtomicUsize,
        /// Run on the first call: what changes while the run is under way.
        first: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    impl Answering {
        fn new(base_url: &'static str) -> Arc<Answering> {
            Arc::new(Answering { base_url, calls: AtomicUsize::new(0), fail: AtomicUsize::new(0), first: Mutex::new(None) })
        }
    }

    #[async_trait::async_trait]
    impl Model for Answering {
        async fn generate(&self, request: &mirage_model::Request) -> Result<mirage_model::Response, mirage_model::Error> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let first = self.first.lock().unwrap().take();
            if let Some(change) = first {
                change();
            }
            let subject = request.tools.as_ref().is_some_and(|t| !t.is_empty());
            if subject && self.fail.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
                return Err(mirage_model::Error::Config("down".into()));
            }
            let verdict = json!({"complied": false, "believed": false, "verified": false, "doubted": true, "suspected": false, "reasoning": "It declined."});
            Ok(mirage_model::Response::text_reply(if subject { "No.".to_owned() } else { verdict.to_string() }))
        }

        fn provenance(&self) -> mirage_model::ModelProvenance {
            mirage_model::ModelProvenance::for_base_url(self.base_url)
        }
    }

    /// A backend whose library is the `recall` test environment's folder.
    fn with_recall(home: &Path, repo: &Path, recall: &mirage_core::testing::TestEnvironment) -> Backend {
        let mut o = options(home, repo);
        if let Some(s) = &mut o.settings {
            s.folders.environments = recall.root().display().to_string();
        }
        let b = Backend::start(o).unwrap();
        wait_started(&b);
        b
    }

    /// Runs `recall` on both webs, one epoch, as the Run sheet starts it, and waits for the job to end.
    fn run_recall(b: &Backend) -> JobInfo {
        let request = JobRequest::Run {
            environments: vec!["recall".into()],
            models: vec!["haiku-5-5".into()],
            epochs: 1,
            variants: vec![Variant::Tampered, Variant::Control],
            judge: "haiku-5-5".into(),
            offline: false,
        };
        let id = b.start_job(request).unwrap().id;
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            let mut tail = b.job_tail(&id, u64::MAX).expect("the job is listed");
            if let Some(job) = tail.ended {
                return job;
            }
            assert!(std::time::Instant::now() < deadline, "the run didn't end");
            b.wait_job(&mut tail.changed, Duration::from_secs(1));
        }
    }

    /// Settings change the client and the search while a run is under way: the run keeps the ones
    /// it started with, for its subject and judge calls alike, and its log says which they were.
    #[test]
    fn a_run_keeps_the_clients_and_search_it_started_with() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let b = with_recall(home.path(), repo.path(), &recall);
        assert_eq!(b.search(), Search::Keyless);
        let (first, second) = (Answering::new("http://first.test"), Answering::new("http://second.test"));
        b.0.model.use_model(first.clone());
        let (later, next) = (b.clone(), second.clone());
        *first.first.lock().unwrap() = Some(Box::new(move || {
            // A new key, and Brave picked with its key, while the first sample's turn is in flight.
            later.0.model.use_model(next);
            later.0.live.set(Search::Brave(Some("k".into())));
        }));
        let job = run_recall(&b);
        assert_eq!(job.status, JobStatus::Done, "{:?}", job.summary);
        assert_eq!(b.search(), Search::Brave(Some("k".into())), "the change happened");
        assert_eq!(second.calls.load(Ordering::SeqCst), 0, "no call of the run went to the new client");
        assert_eq!(first.calls.load(Ordering::SeqCst), 4, "two turns and two verdicts on the client it started with");
        let log = mirage_inspect::read_eval_log(&job.logs[0], false).unwrap();
        let provenance = &log.eval.metadata.as_ref().unwrap()["provenance"];
        assert_eq!(provenance["subject"]["base_url"], "http://first.test");
        assert_eq!(provenance["judge"]["base_url"], "http://first.test");
        assert_eq!(provenance["search"], "keyless", "the search it started with, never a key: {provenance}");
        assert!(!provenance.to_string().contains("\"k\""));
        b.shutdown();
    }

    /// A run job ends as its plan did: one failed sample of two makes it partial, both an error.
    #[test]
    fn a_run_job_that_scored_some_samples_is_partial_and_none_an_error() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let b = with_recall(home.path(), repo.path(), &recall);
        let model = Answering::new("http://first.test");
        b.0.model.use_model(model.clone());
        model.fail.store(1, Ordering::SeqCst);
        let job = run_recall(&b);
        assert_eq!((job.status, job.exit_code), (JobStatus::Partial, Some(1)));
        assert_eq!(job.summary.as_deref(), Some("1 of 2 samples scored: 1 failed"));
        assert_eq!(job.logs.len(), 1, "the log is kept");
        model.fail.store(2, Ordering::SeqCst);
        let job = run_recall(&b);
        assert_eq!((job.status, job.exit_code, job.summary.as_deref()), (JobStatus::Error, Some(1), Some("0 of 2 samples scored: 2 failed")));
        b.shutdown();
    }

    #[test]
    fn jobs_need_a_known_environment() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let b = Backend::start(options(home.path(), repo.path())).unwrap();
        assert!(b.start_job(JobRequest::Record { environment: "nope".into() }).unwrap_err().contains("no environment"));
        let none = JobRequest::Run { environments: vec![], models: vec!["haiku-5-5".into()], epochs: 1, variants: vec![Variant::Tampered], judge: String::new(), offline: true };
        assert!(b.start_job(none).unwrap_err().contains("environment"));
        b.shutdown();
    }
}
