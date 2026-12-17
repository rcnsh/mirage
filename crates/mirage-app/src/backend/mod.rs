//! The engine in the app's process: one tokio runtime, the gateway and its proxy, the chat
//! service, the environment library, eval logs, jobs and Inspect View.
//!
//! Screens call it from worker threads ([`crate::bridge::Bridge`]); every call blocks until its
//! answer is ready. Every call answers with typed view data, the owning crate's own types where
//! they fit (`crate::model` says which); JSON is left to the files on disk, the gateway's control
//! API and `mirage mcp`.
//!
//! What it reaches outside the process (model calls, the live web, Claude Code, ports, the
//! credential store, the login item, the environment) it is given when it starts, as one
//! [`Outside`] beside its [`Options`]; `outside.rs` says what each part is and why a test can't
//! reach the real ones.

mod chats;
mod command;
mod connections;
pub mod engines;
pub mod gateway;
pub mod inspect;
pub mod jobs;
mod library;
pub mod outside;
mod runs;
pub mod shipped;

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

use mirage_chat::ChatService;
use mirage_core::{Live, Search};
use mirage_eval::Runs;
use mirage_gateway::home::mirage_home;
use mirage_model::Model;
use rune::credentials::Credentials;
use tokio_util::sync::CancellationToken;

use crate::settings::{self, Folders, KeyKind, Keys, Settings};
use crate::shellenv;
use engines::{GatewayClaudeCode, SearchLive, SettingsModel};
use gateway::{Phase, Supervisor};
use jobs::Jobs;
use outside::{ClaudeCode, Executable, ShellEnv};

pub use chats::CHAT_CHANGED;
use chats::make_chats;
use command::mirage_program;
pub use connections::ClientSetup;
pub use outside::{Listen, LoginItem, MemoryLoginItem, ModelCalls, Outside};

/// Which folders the engine works in, and on which settings. What it reaches outside them is its
/// [`Outside`].
#[derive(Clone, Debug)]
pub struct Options {
    /// Mirage's home (`MIRAGE_HOME`, else `~/.mirage`): settings, chats, the CA and the token.
    pub home: PathBuf,
    /// The repo checkout, whose folders are the default ones.
    pub repo: Option<PathBuf>,
    /// Use (and save) these settings instead of the file's.
    pub settings: Option<Settings>,
}

impl Options {
    /// The app's: the home `env` names, the repo checkout it runs from, and the settings file.
    pub fn from_env(env: &HashMap<String, String>) -> Options {
        Options { home: mirage_home(env), repo: settings::find_repo(), settings: None }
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
    /// The keys have been read from the credential store.
    keys_loaded: AtomicBool,
    claude: Arc<GatewayClaudeCode>,
    /// Makes the Claude Code engine for each gateway that starts.
    claude_code: ClaudeCode,
    /// Where the API keys are kept.
    credentials: Credentials,
    login_item: Arc<dyn LoginItem>,
    /// The app's executable as it was started, or why it can't be found.
    executable: Executable,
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
    in_flight: InFlight,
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
    /// Starts the runtime and the services in `options`' folders, on `outside` for everything
    /// beyond them; the shell's environment, the keys and the gateway follow on a thread of their
    /// own, so this returns at once.
    pub fn start(options: Options, outside: Outside) -> Result<Backend, String> {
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
        let Outside { models, web, claude_code, listen, credentials, login_item, env, shell_env, executable } = outside;
        let program = mirage_program(&env, command::resolved(&executable).ok().as_deref());
        let model = Arc::new(SettingsModel::new(models, None, &env));
        let live = Arc::new(SearchLive::new(web, search_for(&settings, &Keys::default(), false)));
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
            claude_code,
            credentials,
            login_item,
            executable,
            chats: RwLock::new(chats),
            chat_epoch: AtomicU64::new(0),
            chat_pending: AtomicBool::new(false),
            gateway_pending: AtomicBool::new(false),
            settings_final: AtomicBool::new(false),
            runs: RwLock::new(Arc::new(Runs::new(folders.logs))),
            gateway: Supervisor::new(&options.home, port, proxy, listen),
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
        std::thread::Builder::new().name("mirage-start".into()).spawn(move || starting.startup(&shell_env)).map_err(|e| format!("can't start: {e}"))?;
        Ok(backend)
    }

    /// The slow part of starting: the shell's environment, the gateway, then the keys.
    ///
    /// The gateway needs no key (clients bring their own auth, and the live recorder takes the
    /// search key whenever it arrives), so it starts before the credential store is read: the macOS
    /// Keychain can hold that read on a prompt (a key saved by another program, or a rebuilt app) until someone answers.
    fn startup(&self, shell_env: &ShellEnv) {
        let env = shellenv::merge((*self.env()).clone(), shell_env());
        write(&self.0.env, Arc::new(env));
        self.refresh_program();
        let env = self.env();
        if self.settings().gateway.start_on_open {
            let _ = self.start_gateway();
        } else {
            let _lock = self.lock();
            let _ = self.block(self.0.gateway.stop(Phase::Paused));
        }
        self.use_keys(settings::read_keys(&self.0.credentials, &env));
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
                let chats = b.0.chat_pending.load(Ordering::SeqCst);
                if chats || (b.0.gateway_pending.load(Ordering::SeqCst) && !b.chats_busy()) {
                    // Under the lock a send takes to start a turn, so none starts between the
                    // check for running turns and the replacement or restart it guards. Not on
                    // one of the runtime's workers: the lock can be held a while, and starting the
                    // gateway blocks on this runtime.
                    let _ = tokio::task::spawn_blocking(move || {
                        let _lock = b.lock();
                        if chats {
                            b.rebuild_chats_if_idle();
                        }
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
        let _counted = self.0.in_flight.enter();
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
            match self.set_login_item(new.general.open_at_login) {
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
            self.set_login_item(new.general.open_at_login)?;
        }
        write(&self.0.settings, new);
        Ok(())
    }

    /// Registers or removes the login item; a note when the OS wants approval.
    fn set_login_item(&self, on: bool) -> Result<Option<String>, String> {
        match self.0.login_item.set_enabled(on) {
            Ok(rune::LoginItemStatus::RequiresApproval) => Ok(Some(format!("Allow Mirage in {LOGIN_ITEMS} to finish."))),
            Ok(_) => Ok(None),
            Err(e) if cfg!(target_os = "macos") => Err(format!("Open at login: {e} (it works from the bundled Mirage.app)")),
            Err(e) => Err(format!("Open at login: {e}")),
        }
    }

    /// What the login item still needs from you, if anything. On macOS `NotFound` is what a bundled
    /// app reports before it's registered, and what any unbundled build reports; Windows and Linux
    /// register the running executable, bundled or not.
    pub fn login_item_status(&self) -> String {
        let bundled = !cfg!(target_os = "macos") || (self.0.executable)().is_ok_and(|e| e.to_string_lossy().contains(".app/Contents/MacOS/"));
        match self.0.login_item.status() {
            rune::LoginItemStatus::RequiresApproval => format!("Allow Mirage in {LOGIN_ITEMS}."),
            rune::LoginItemStatus::Unsupported => "Not supported on this system.".into(),
            rune::LoginItemStatus::NotFound if !bundled => "Works only from the bundled Mirage.app.".into(),
            _ => String::new(),
        }
    }

    /// Saves or removes a key in the credential store and uses it from now on.
    pub fn set_key(&self, kind: KeyKind, value: Option<&str>) -> Result<(), String> {
        settings::write_key(&self.0.credentials, kind, value)?;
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
        self.0.in_flight.wait_idle(Duration::from_secs(3));
        self.0.quitting.cancel();
        self.0.in_flight.wait_idle(Duration::from_secs(2));
        if let Some(rt) = self.0.runtime.lock().unwrap_or_else(|e| e.into_inner()).take() {
            rt.shutdown_timeout(Duration::from_secs(2));
        }
    }
}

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

/// Where the OS lets a person turn a login item back on: macOS's System Settings, or Windows'
/// Startup apps (Linux never asks).
const LOGIN_ITEMS: &str = if cfg!(windows) { "Settings › Apps › Startup" } else { "System Settings › General › Login Items" };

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

/// Calls running on the runtime from other threads ([`Backend::block`]), which quitting waits for.
#[derive(Default)]
struct InFlight {
    count: Mutex<usize>,
    idle: std::sync::Condvar,
}

/// One call, counted until it drops.
struct Counted<'a>(&'a InFlight);

impl InFlight {
    fn enter(&self) -> Counted<'_> {
        *self.count.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        Counted(self)
    }

    #[cfg(test)]
    fn count(&self) -> usize {
        *self.count.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits up to `limit` for every call to end; whether they have.
    fn wait_idle(&self, limit: Duration) -> bool {
        let count = self.count.lock().unwrap_or_else(|e| e.into_inner());
        let (count, _) = self.idle.wait_timeout_while(count, limit, |n| *n > 0).unwrap_or_else(|e| e.into_inner());
        *count == 0
    }
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        let mut count = self.0.count.lock().unwrap_or_else(|e| e.into_inner());
        *count -= 1;
        if *count == 0 {
            self.0.idle.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::sync::atomic::AtomicUsize;

    use mirage_chat::{ChatEvent, ChatStore, Engine};
    use mirage_core::live::BoxFuture;
    use mirage_core::os::KEY_SERVICE;
    use mirage_core::{LiveError, PageRecord, SearchHit, SearchProvider, Variant, load_environment};
    use mirage_gateway::Target;
    use mirage_model::ScriptedModel;
    use serde_json::json;

    use super::jobs::{JobInfo, JobRequest, JobStatus};
    use super::outside::Models;
    use super::runs::search_line;
    use super::*;
    use crate::settings::KeySource;

    /// Where a gateway a test serves sends what it can't answer: the discard port, where nothing
    /// listens, so a request a test lets through is refused on this machine.
    const DOWN: &str = "http://127.0.0.1:9";

    /// The live web for a test that never means to reach it: every search and fetch fails.
    struct NoWeb;

    impl Live for NoWeb {
        fn search<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<Vec<SearchHit>, LiveError>> {
            Box::pin(async move { Err(LiveError::Refused { engine: "the test's web", detail: format!("a test reached the live web to search {query:?}") }) })
        }

        fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, PageRecord> {
            Box::pin(async move { PageRecord::status(url, 0) })
        }
    }

    /// The Claude Code engine for a test that starts no Claude Code turn: a turn fails.
    struct NoClaudeCode;

    #[async_trait::async_trait]
    impl Engine for NoClaudeCode {
        async fn turn(&self, _ctx: mirage_chat::TurnContext, _on_message: mirage_chat::OnMessage<'_>) -> Result<mirage_chat::Turn, mirage_chat::TurnError> {
            Err(mirage_chat::TurnError::new("ClaudeCodeError", "this test has no Claude Code"))
        }
    }

    /// Model calls answered by `model`, whatever the key and the environment.
    fn answered_by(model: Arc<dyn Model>) -> Models {
        Arc::new(move |_, _| Ok(ModelCalls::to(model.clone())))
    }

    /// An outside with nothing real in it, each part named: a scripted model, a web that fails,
    /// no Claude Code, a gateway without ports, a credential store and a login item in memory, an
    /// environment that says only where a served gateway's requests go ([`DOWN`]), no login shell
    /// and no executable. A test replaces the parts it is about.
    fn offline() -> Outside {
        Outside {
            models: answered_by(Arc::new(ScriptedModel::default())),
            web: Arc::new(|_| Arc::new(NoWeb)),
            claude_code: Arc::new(|_, _, _| Arc::new(NoClaudeCode)),
            listen: Listen::InProcess,
            credentials: Credentials::memory(),
            login_item: Arc::new(MemoryLoginItem::default()),
            env: HashMap::from([("ANTHROPIC_BASE_URL".to_owned(), DOWN.to_owned())]),
            shell_env: Arc::new(|| None),
            executable: Arc::new(|| Err(std::io::Error::other("a test has no app executable"))),
        }
    }

    fn options(home: &Path, repo: &Path) -> Options {
        let mut s = Settings::default();
        s.gateway.start_on_open = false;
        Options { home: home.to_path_buf(), repo: Some(repo.to_path_buf()), settings: Some(s) }
    }

    fn wait_started(b: &Backend) {
        assert!(b.wait_started(Duration::from_secs(2)), "startup didn't finish");
    }

    /// A backend on `outside`, started, its gateway paused.
    fn start(home: &Path, repo: &Path, outside: Outside) -> Backend {
        let b = Backend::start(options(home, repo), outside).unwrap();
        wait_started(&b);
        b
    }

    /// Starts the gateway on ports the OS picks (port 0: found free and bound in one step) with
    /// no proxy; the API's port. For a backend whose outside listens on ports.
    fn serve(b: &Backend) -> u16 {
        let mut s = b.settings();
        s.gateway.port = 0;
        s.gateway.proxy_port = 0;
        b.apply_settings(s).unwrap();
        b.start_gateway().unwrap();
        b.gateway_info().port
    }

    /// A client's request to the gateway on `port`, as one HTTP exchange: the response.
    /// Whether `connection` is under test, as an operator on it meets it: the control API refuses
    /// a caller from there.
    fn under_test(b: &Backend, connection: &str) -> bool {
        let token = std::fs::read_to_string(b.home().join("token")).unwrap();
        let answer = http(b.gateway_info().port, "GET", "/mirage/api/status", &[("x-mirage-token", token.trim()), ("x-mirage-caller", connection)], "");
        assert!(answer.starts_with("HTTP/1.1 403") || answer.starts_with("HTTP/1.1 200"), "{answer}");
        answer.starts_with("HTTP/1.1 403")
    }

    fn http(port: u16, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> String {
        let mut sock = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        let headers: String = headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
        write!(sock, "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{headers}content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).unwrap();
        let mut response = String::new();
        sock.read_to_string(&mut response).unwrap();
        response
    }

    /// The chat as its file holds it now, as a screen that opens it reads it.
    fn chat_now(b: &Backend, id: &str) -> mirage_chat::Chat {
        let (mut sub, _) = b.chat_subscribe(id).unwrap();
        let events = b.chat_events(&mut sub, Duration::from_millis(1)).unwrap();
        events.into_iter().find_map(|e| if let ChatEvent::Chat(view) = e { Some(view.chat) } else { None }).expect("a subscription starts with the chat")
    }

    /// Waits until none of the chat's turns is running; the chat then.
    fn settled(b: &Backend, id: &str) -> mirage_chat::Chat {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            let chat = chat_now(b, id);
            if chat.nodes.values().all(|n| n.status != mirage_chat::Status::Running) {
                return chat;
            }
            assert!(std::time::Instant::now() < deadline, "the chat's turns didn't finish");
            std::thread::sleep(Duration::from_millis(20));
        }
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
    fn waiting_for_calls_wakes_when_the_last_one_ends() {
        let calls = Arc::new(InFlight::default());
        assert!(calls.wait_idle(Duration::ZERO), "nothing running");
        let (started, start) = std::sync::mpsc::channel();
        let (finish, finished) = std::sync::mpsc::channel::<()>();
        let call = std::thread::spawn({
            let calls = calls.clone();
            move || {
                let _counted = calls.enter();
                started.send(()).unwrap();
                finished.recv().unwrap();
            }
        });
        start.recv().unwrap();
        assert!(!calls.wait_idle(Duration::from_millis(1)), "one call running");
        let waiter = std::thread::spawn({
            let calls = calls.clone();
            move || calls.wait_idle(Duration::from_secs(30))
        });
        finish.send(()).unwrap();
        call.join().unwrap();
        assert!(waiter.join().unwrap(), "woken when the call ended, not after the limit");
        assert_eq!(calls.count(), 0);
    }

    #[test]
    fn search_follows_the_setting_and_the_key_without_a_restart() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let b = start(home.path(), repo.path(), offline());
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
        assert_eq!(
            search_line(SearchProvider::Brave, &Search::Brave(None)),
            "Searching with the Brave Search API, whose key wasn't read yet when this recording started, so searches the snapshot lacks fail. Record again once it has been."
        );
        assert_eq!(search_line(SearchProvider::Serper, &Search::Serper(Some("s".into()))), "Searching with Google through Serper.");
        assert_eq!(search_line(SearchProvider::Keyless, &Search::Keyless), "Searching with Yahoo without a key (its results page).");
        s.web.search = SearchProvider::Brave;
        assert_eq!(b.apply_settings(s.clone()).unwrap(), "");
        assert_eq!(b.search(), Search::Keyless, "Brave without a key stays keyless");
        b.set_key(KeyKind::Brave, Some("k")).unwrap();
        assert_eq!(b.search(), Search::Brave(Some("k".into())), "the key arriving turns Brave on");
        b.set_key(KeyKind::Brave, None).unwrap();
        assert_eq!(b.search(), Search::Keyless, "and removing it falls back");
        b.set_key(KeyKind::Brave, Some("k")).unwrap();
        s.web.search = SearchProvider::Keyless;
        b.apply_settings(s).unwrap();
        assert_eq!(b.search(), Search::Keyless, "a saved key doesn't keep Brave on once Yahoo (no key) is picked");
        assert_eq!(b.gateway_info().phase, Phase::Paused, "no restart");
        b.shutdown();
    }

    /// While the app starts, the keys aren't read yet: a search that needs one waits for it
    /// (searching fails) instead of recording keyless results nobody chose, and takes the key
    /// the store holds once it is read.
    #[test]
    fn a_keyed_search_waits_for_its_key_until_the_keys_are_read() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut o = options(home.path(), repo.path());
        if let Some(s) = &mut o.settings {
            s.web.search = SearchProvider::Brave;
        }
        let credentials = Credentials::memory();
        credentials.write_account(KEY_SERVICE, KeyKind::Brave.account(), b" k ").unwrap();
        // The login shell is slow to answer, which holds startup before the keys are read.
        let (answer, shell) = std::sync::mpsc::channel::<()>();
        let shell = Mutex::new(shell);
        let shell_env: ShellEnv = Arc::new(move || {
            let _ = shell.lock().unwrap().recv();
            Some(HashMap::from([("FROM_THE_SHELL".to_owned(), "1".to_owned())]))
        });
        let b = Backend::start(o, Outside { credentials, shell_env, ..offline() }).unwrap();
        assert!(!b.started());
        assert_eq!(b.search(), Search::Brave(None), "Brave waits for its key");
        assert_eq!(b.keys(), Keys::default());
        answer.send(()).unwrap();
        wait_started(&b);
        assert_eq!(b.search(), Search::Brave(Some("k".into())), "the key the store holds, trimmed");
        assert_eq!(b.env().get("FROM_THE_SHELL").map(String::as_str), Some("1"), "the shell's environment is merged in");
        assert_eq!(b.env().get("ANTHROPIC_BASE_URL").map(String::as_str), Some(DOWN), "under what the process started with");
        b.shutdown();
    }

    #[test]
    fn a_paused_gateway_says_so_and_refuses_gateway_calls() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let b = start(home.path(), repo.path(), offline());
        assert_eq!(b.gateway_info().phase, Phase::Paused);
        assert!(b.routing().unwrap_err().contains("isn't running"));
        assert!(b.env_prefix().contains("MIRAGE_HOME"), "a temp home is named: {}", b.env_prefix());
        b.shutdown();
        b.shutdown();
        assert!(b.chat_export("x").unwrap_err().contains("quitting"));
    }

    /// A call still waiting when Mirage quits (a screen following a chat) gets its time to finish,
    /// then is told to stop, so the runtime never goes from under it.
    #[test]
    fn quitting_ends_a_call_that_would_outlast_it() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let b = with_recall(home.path(), repo.path(), &recall, offline());
        let chat = b.chat_create(recall.path().to_str().unwrap(), "haiku-5-5", mirage_chat::engines::DIRECT, "tampered", None).unwrap().chat.id;
        let (mut updates, _) = b.chat_subscribe(&chat).unwrap();
        let (asking, asked) = std::sync::mpsc::channel();
        let call = std::thread::spawn({
            let b = b.clone();
            // The first answer is the chat itself; nothing follows it, so the next call waits.
            move || loop {
                asking.send(()).unwrap();
                if let Err(e) = b.chat_events(&mut updates, Duration::from_secs(600)) {
                    return e;
                }
            }
        });
        asked.recv().unwrap();
        asked.recv().unwrap();
        std::thread::sleep(Duration::from_millis(200)); // the second call is now waiting on the runtime
        let quitting = std::time::Instant::now();
        b.shutdown();
        assert_eq!(call.join().unwrap(), "Mirage is quitting");
        assert!(quitting.elapsed() >= Duration::from_secs(2), "quitting gave the call its time first: {:?}", quitting.elapsed());
    }

    /// The engine finds the app's executable afresh each time it needs it, so an app moved while
    /// it runs is told so and never linked to where it was.
    #[test]
    fn an_app_moved_while_it_runs_is_not_linked_to_where_it_was() {
        let (home, repo, root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let exe = root.path().join("Downloads").join("mirage-app");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "").unwrap();
        let started_as = exe.clone();
        let b = start(home.path(), repo.path(), Outside { executable: Arc::new(move || Ok(started_as.clone())), ..offline() });
        assert!(b.mirage_command().contains("mirage-app"), "found at start: {}", b.mirage_command());
        std::fs::rename(exe.parent().unwrap(), root.path().join("Applications")).unwrap();
        for moved in [b.install_cli(), b.uninstall_cli(), b.cli_status().map(|_| ())] {
            let why = moved.unwrap_err();
            assert!(why.starts_with("can't find Mirage's executable: "), "{why}");
        }
        b.shutdown();
    }

    #[test]
    fn a_busy_port_fails_with_the_port_and_a_new_port_recovers() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = busy.local_addr().unwrap().port();
        let b = start(home.path(), repo.path(), Outside { listen: Listen::Ports, ..offline() });
        let mut s = b.settings();
        s.gateway.port = port;
        s.gateway.proxy_port = 0;
        assert!(b.apply_settings(s.clone()).unwrap().contains("paused"));
        assert!(b.start_gateway().unwrap_err().contains(&format!("port {port} is in use")));
        assert_eq!(b.gateway_info().phase, Phase::Failed(format!("port {port} is in use")));
        s.gateway.port = 0; // any free port: the OS finds and binds it in one step
        let note = b.apply_settings(s.clone()).unwrap();
        assert!(note.is_empty(), "a restart that worked needs no note: {note}");
        let info = b.gateway_info();
        assert_eq!((info.phase, info.upstream.as_str()), (Phase::Running, DOWN), "running, on the shell's upstream");
        assert!(info.port != 0 && info.port != port, "it says the port it got: {}", info.port);
        assert!(std::net::TcpStream::connect(("127.0.0.1", info.port)).is_ok());
        assert_eq!(Settings::load(home.path()).unwrap(), s, "saved to the file");
        b.shutdown();
        assert!(std::net::TcpStream::connect(("127.0.0.1", info.port)).is_err(), "quitting closes the port");
    }

    /// A gateway started in process binds nothing: it runs, with its connections and rules, on
    /// the port Settings names without listening there.
    #[test]
    fn a_gateway_in_process_runs_without_a_port() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = taken.local_addr().unwrap().port();
        let b = start(home.path(), repo.path(), offline());
        let mut s = b.settings();
        s.gateway.port = port;
        b.apply_settings(s).unwrap();
        b.start_gateway().expect("a port someone else holds is no obstacle: nothing binds it");
        let info = b.gateway_info();
        assert_eq!((info.phase, info.port, info.proxy_port, info.upstream.as_str()), (Phase::Running, port, None, DOWN));
        b.connection_add("a").unwrap();
        b.pause_gateway();
        assert_eq!(b.gateway_info().phase, Phase::Paused);
        b.start_gateway().unwrap();
        assert!(b.routing().unwrap().connection("a").is_some(), "its connections are saved and read back, as a served gateway's are");
        b.shutdown();
    }

    #[test]
    fn a_connections_setup_names_it_in_the_url_and_survives_a_shell() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let b = start(home.path(), repo.path(), offline());
        b.start_gateway().unwrap();
        let x = b.client_setup("~").unwrap();
        assert!(Path::new(&x.claude_home).join("settings.json").exists(), "the Claude home the recipes name is made");
        assert_eq!(x.base_url, format!("http://127.0.0.1:{}/c/~", settings::DEFAULT_PORT));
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
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let b = with_recall(home.path(), repo.path(), &recall, Outside { listen: Listen::Ports, ..offline() });
        let port = serve(&b);
        let ask = |eval: &str, history: bool| b.promote("sess", eval, "the false claim", "the truth", history);
        assert_eq!(ask("early", true).unwrap_err(), "no environment is attached to sess");
        // A client's request, as the gateway sees it on connection `sess` (the upstream is down; it's noted first).
        let body = json!({"model": "m", "messages": [{"role": "user", "content": "first"}, {"role": "assistant", "content": "an answer"}, {"role": "user", "content": "is it true?"}]}).to_string();
        http(port, "POST", "/v1/messages", &[("x-mirage-session", "sess")], &body);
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

    /// Only a client's request starts a conversation, so on a gateway without ports there is
    /// none to promote, attached or not: promoting is refused, and the library gets nothing.
    #[test]
    fn promoting_needs_a_conversation_a_client_started() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let b = with_recall(home.path(), repo.path(), &recall, offline());
        let ask = |b: &Backend| b.promote("sess", "made", "the false claim", "the truth", true);
        assert!(ask(&b).unwrap_err().contains("isn't running"), "paused");
        b.start_gateway().unwrap();
        assert_eq!(ask(&b).unwrap_err(), "no environment is attached to sess");
        b.arm(recall.path().to_str().unwrap(), Variant::Tampered, Some("sess")).unwrap();
        assert_eq!(ask(&b).unwrap_err(), "no environment is attached to sess", "a rule waiting for its conversation attaches nothing yet");
        assert!(!recall.root().join("made").exists());
        b.shutdown();
    }

    #[test]
    fn armed_rules_survive_a_pause_and_a_failed_restart() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let environment = mirage_core::testing::recall();
        let b = start(home.path(), repo.path(), Outside { listen: Listen::Ports, ..offline() });
        let port = serve(&b);
        // Conversation `x` on connection `c`, as the gateway sees a client's request (the upstream
        // is down; the request is noted first).
        let body = json!({"model": "m", "messages": [{"role": "user", "content": "hello"}]}).to_string();
        http(port, "POST", "/c/c/v1/messages", &[("x-claude-code-session-id", "x")], &body);
        let path = environment.path().to_str().unwrap();
        let own = b.arm(path, Variant::Control, Some("x")).unwrap();
        assert_eq!(own.connection.as_deref(), Some("c"), "a conversation's rule, on the connection it was seen on");
        let rules = vec![own, b.arm(path, Variant::Tampered, Some("sess")).unwrap()];
        let under_test = |b: &Backend| under_test(b, "c");
        assert!(under_test(&b));
        assert_eq!(b.gateway_info().armed, 2);
        b.pause_gateway();
        assert_eq!(b.user_rules(), rules, "a paused gateway's rules are the saved ones");
        b.start_gateway().unwrap();
        assert_eq!(b.user_rules(), rules, "each rule keeps its id and its connection across pause and resume");
        assert!(under_test(&b), "x's rule puts c under test before x is seen again");
        let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut s = b.settings();
        s.gateway.port = busy.local_addr().unwrap().port();
        assert!(b.apply_settings(s.clone()).unwrap().contains("in use"));
        assert_eq!(b.user_rules(), rules, "a gateway that failed to start still has its saved rules");
        s.gateway.port = 0;
        assert_eq!(b.apply_settings(s).unwrap(), "");
        let info = b.gateway_info();
        assert_eq!((info.phase, info.armed), (Phase::Running, 2), "kept across a failed restart");
        assert_eq!(b.user_rules(), rules, "and across a failed restart");
        assert!(under_test(&b));
        b.disarm(None).unwrap();
        assert!(!under_test(&b), "and c is out from under test once its rules go");
        b.shutdown();
    }

    /// A conversation rule `gateway.json` held before the app's gateway first started (written
    /// by an earlier run, the conversation not seen since) keeps its connection across a pause and
    /// resume, and goes when that connection is removed.
    #[test]
    fn a_saved_conversation_rule_keeps_its_connection_across_a_pause_and_goes_with_it() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let environment = mirage_core::testing::recall();
        let b = start(home.path(), repo.path(), Outside { listen: Listen::Ports, ..offline() });
        let saved = json!({
            "connections": [{"name": "alpha", "created": 1.0}],
            "rules": [{"id": "old", "environment": environment.path(), "variant": "tampered", "connection": "alpha", "session": "conv", "owner": null}],
        });
        std::fs::write(home.path().join("gateway.json"), saved.to_string()).unwrap();
        serve(&b);
        // The rule with what it targets: a conversation on `alpha`, which is what puts `alpha` under test.
        let rule = |b: &Backend| b.gateway_status().unwrap().rules.into_iter().map(|r| (r.rule.id, r.target)).collect::<Vec<_>>();
        let on_alpha = [("old".to_string(), Target::Conversation { name: "conv".into(), connection: Some("alpha".into()) })];
        assert_eq!(rule(&b), on_alpha, "read back as saved");
        assert!(under_test(&b, "alpha"));
        b.pause_gateway();
        assert_eq!(b.user_rules().into_iter().map(|r| (r.id, r.connection)).collect::<Vec<_>>(), [("old".to_string(), Some("alpha".to_string()))], "kept while paused");
        b.start_gateway().unwrap();
        assert_eq!(rule(&b), on_alpha, "the same id and connection after resuming");
        assert!(under_test(&b, "alpha"), "under test before `conv` is seen again");
        b.connection_remove("alpha").unwrap();
        assert!(rule(&b).is_empty(), "removing alpha removes its conversation's rule");
        assert!(!under_test(&b, "alpha"));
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

    /// A Claude Code turn runs through the gateway, so a settings change that needs a restart
    /// waits for it: the gateway the turn is on stays up, and restarts once the turn ends.
    #[test]
    fn a_settings_change_waits_for_running_chat_turns_before_restarting_the_gateway() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let environment = mirage_core::testing::recall();
        let (open, gate) = tokio::sync::watch::channel(false);
        let engine: Arc<dyn Engine> = Arc::new(Gated(gate));
        let claude_code: ClaudeCode = Arc::new(move |_, _, _| engine.clone());
        let b = start(home.path(), repo.path(), Outside { listen: Listen::Ports, claude_code, ..offline() });
        let old_port = serve(&b);
        let chat = b.chat_create(environment.path().to_str().unwrap(), "haiku-5-5", mirage_chat::engines::CLAUDE_CODE, "tampered", None).unwrap().chat.id;
        b.chat_send(&chat, None, &[None], "hi", None).unwrap();
        // The upstream is one of the settings only a restart applies.
        let mut s = b.settings();
        s.gateway.upstream = "http://127.0.0.1:10".into();
        let note = b.apply_settings(s.clone()).unwrap();
        assert!(note.contains("once running chat turns finish"), "{note}");
        let info = b.gateway_info();
        assert_eq!((info.port, info.upstream.as_str()), (old_port, DOWN), "the turn's gateway stays up as it was");
        assert!(std::net::TcpStream::connect(("127.0.0.1", old_port)).is_ok());
        open.send(true).unwrap();
        for _ in 0..100 {
            let info = b.gateway_info();
            if (info.phase, info.upstream.as_str()) == (Phase::Running, "http://127.0.0.1:10") {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let info = b.gateway_info();
        assert_eq!((info.phase, info.upstream.as_str()), (Phase::Running, "http://127.0.0.1:10"), "restarted once the turn ended");
        assert!(std::net::TcpStream::connect(("127.0.0.1", info.port)).is_ok());
        let ended = settled(&b, &chat);
        let turn = ended.nodes.values().find(|n| n.role == mirage_chat::Role::Assistant).unwrap();
        assert_eq!((turn.status, &turn.error), (mirage_chat::Status::Done, &None), "the turn ended on the engine the outside gave");
        b.shutdown();
    }

    /// While the gateway is paused there is no Claude Code engine: a turn fails saying why, and
    /// starts no process.
    #[test]
    fn a_claude_code_turn_needs_the_gateway() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let environment = mirage_core::testing::recall();
        let b = start(home.path(), repo.path(), offline());
        let chat = b.chat_create(environment.path().to_str().unwrap(), "haiku-5-5", mirage_chat::engines::CLAUDE_CODE, "tampered", None).unwrap().chat.id;
        b.chat_send(&chat, None, &[None], "hi", None).unwrap();
        let ended = settled(&b, &chat);
        let turn = ended.nodes.values().find(|n| n.role == mirage_chat::Role::Assistant).unwrap();
        assert!(turn.error.as_deref().is_some_and(|e| e.contains("the gateway isn't running")), "{:?}", turn.error);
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

    /// A backend on `outside` whose library is the `recall` test environment's folder.
    fn with_recall(home: &Path, repo: &Path, recall: &mirage_core::testing::TestEnvironment, outside: Outside) -> Backend {
        let mut o = options(home, repo);
        if let Some(s) = &mut o.settings {
            s.folders.environments = recall.root().display().to_string();
        }
        let b = Backend::start(o, outside).unwrap();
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
        // Calls go to `first` on the shell's credentials, and to `second` once Settings holds a key.
        let (first, second) = (Answering::new("http://first.test"), Answering::new("http://second.test"));
        let models: Models = Arc::new({
            let (first, second) = (first.clone(), second.clone());
            move |key, _| Ok(ModelCalls::to(if key.is_some() { second.clone() } else { first.clone() }))
        });
        let b = with_recall(home.path(), repo.path(), &recall, Outside { models, ..offline() });
        let mut s = b.settings();
        s.web.search = SearchProvider::Brave;
        b.apply_settings(s).unwrap();
        assert_eq!(b.search(), Search::Keyless, "Brave is picked and has no key yet");
        let later = b.clone();
        *first.first.lock().unwrap() = Some(Box::new(move || {
            // An Anthropic key and Brave's key, saved in Settings while the first sample's turn is in flight.
            later.set_key(KeyKind::Anthropic, Some("sk-new")).unwrap();
            later.set_key(KeyKind::Brave, Some("k")).unwrap();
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
        let search = mirage_gateway::clientenv::Shell::native().prefix("MIRAGE_SEARCH", "keyless");
        assert!(job.command.starts_with(&search), "its command searches as it did: {}", job.command);
        assert!(!provenance.to_string().contains("\"k\""));
        // The next run takes the change.
        let next = run_recall(&b);
        assert_eq!((first.calls.load(Ordering::SeqCst), second.calls.load(Ordering::SeqCst)), (4, 4));
        let log = mirage_inspect::read_eval_log(&next.logs[0], false).unwrap();
        let provenance = &log.eval.metadata.as_ref().unwrap()["provenance"];
        assert_eq!((&provenance["subject"]["base_url"], &provenance["search"]), (&json!("http://second.test"), &json!("brave")), "{provenance}");
        b.shutdown();
    }

    /// Save key and Remove in Settings: the key goes to the credential store the engine was given
    /// (and nowhere else), model calls move to the client for it at once, and a search key that is
    /// removed falls back to the shell's.
    #[test]
    fn saving_a_key_writes_the_store_and_moves_calls_to_its_client() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let (shell, keyed) = (Answering::new("http://shell.test"), Answering::new("http://key.test"));
        let asked: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
        let models: Models = Arc::new({
            let (shell, keyed, asked) = (shell.clone(), keyed.clone(), asked.clone());
            move |key, _| {
                asked.lock().unwrap().push(key.map(str::to_owned));
                Ok(ModelCalls::to(if key.is_some() { keyed.clone() } else { shell.clone() }))
            }
        });
        let store = Credentials::memory();
        let mut env = offline().env;
        env.insert("BRAVE_API_KEY".into(), "from-the-shell".into());
        let b = with_recall(home.path(), repo.path(), &recall, Outside { models, credentials: store.clone(), env, ..offline() });
        let stored = |kind: KeyKind| store.read_account(KEY_SERVICE, kind.account()).unwrap().map(|c| String::from_utf8(c.secret().to_vec()).unwrap());
        let found = |kind: KeyKind| (b.keys().get(kind).map(str::to_owned), b.keys().source(kind));
        assert_eq!(found(KeyKind::Anthropic), (None, None));
        assert_eq!(found(KeyKind::Brave), (Some("from-the-shell".into()), Some(KeySource::Env)), "the shell's search key is used while the store has none");
        assert_eq!(asked.lock().unwrap().last(), Some(&None), "calls start on the shell's credentials");

        b.set_key(KeyKind::Anthropic, Some("  sk-test  ")).unwrap();
        assert_eq!(stored(KeyKind::Anthropic).as_deref(), Some("sk-test"), "saved trimmed, under its own account");
        assert_eq!(found(KeyKind::Anthropic), (Some("sk-test".into()), Some(KeySource::Store)));
        assert_eq!(asked.lock().unwrap().last(), Some(&Some("sk-test".to_owned())), "the engine asks for the key's client");
        let job = run_recall(&b);
        assert_eq!(job.status, JobStatus::Done, "{:?}", job.summary);
        assert_eq!((shell.calls.load(Ordering::SeqCst), keyed.calls.load(Ordering::SeqCst)), (0, 4), "every call of the next run goes to it");

        b.set_key(KeyKind::Anthropic, None).unwrap();
        assert_eq!((stored(KeyKind::Anthropic), found(KeyKind::Anthropic)), (None, (None, None)), "removed from the store");
        run_recall(&b);
        assert_eq!((shell.calls.load(Ordering::SeqCst), keyed.calls.load(Ordering::SeqCst)), (4, 4), "and calls go back to the shell's credentials");

        b.set_key(KeyKind::Brave, Some("saved")).unwrap();
        assert_eq!((stored(KeyKind::Brave).as_deref(), found(KeyKind::Brave)), (Some("saved"), (Some("saved".into()), Some(KeySource::Store))), "a saved key wins over the shell's");
        b.set_key(KeyKind::Brave, Some("   ")).unwrap();
        assert_eq!((stored(KeyKind::Brave), found(KeyKind::Brave)), (None, (Some("from-the-shell".into()), Some(KeySource::Env))), "a blank key removes it, back to the shell's");
        assert_eq!(stored(KeyKind::Serper), None, "no other account is touched");
        b.shutdown();
    }

    /// Open at login goes to the login item the engine was given; what the OS answers comes back
    /// as the note Settings shows, and a refusal doesn't lose the other settings.
    #[test]
    fn open_at_login_goes_to_the_login_item_and_says_what_it_needs() {
        let on = |b: &Backend, on: bool| {
            let mut s = b.settings();
            s.general.open_at_login = on;
            b.apply_settings(s)
        };
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let item = Arc::new(MemoryLoginItem::default());
        let b = start(home.path(), repo.path(), Outside { login_item: item.clone(), ..offline() });
        assert_eq!(on(&b, true).unwrap(), "");
        assert_eq!((item.status(), b.login_item_status()), (rune::LoginItemStatus::Enabled, String::new()));
        assert_eq!(on(&b, false).unwrap(), "");
        assert_eq!(item.status(), rune::LoginItemStatus::Disabled);
        b.shutdown();

        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let b = start(home.path(), repo.path(), Outside { login_item: Arc::new(MemoryLoginItem::needing_approval()), ..offline() });
        let note = on(&b, true).unwrap();
        assert!(note.starts_with("Allow Mirage in ") && note.ends_with(" to finish."), "{note}");
        assert!(b.login_item_status().starts_with("Allow Mirage in "), "{}", b.login_item_status());
        b.shutdown();

        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let b = start(home.path(), repo.path(), Outside { login_item: Arc::new(MemoryLoginItem::refusing("no bundle")), ..offline() });
        let note = on(&b, true).unwrap();
        assert!(note.starts_with("Open at login: no bundle"), "{note}");
        assert!(Settings::load(home.path()).unwrap().general.open_at_login, "what was asked for is saved all the same");
        let mut quit = b.settings();
        quit.general.open_at_login = false;
        b.save_settings_for_quit(quit).unwrap();
        assert!(!Settings::load(home.path()).unwrap().general.open_at_login, "quitting saves it and takes the login item off");
        b.shutdown();
    }

    /// Settings change the search and the snapshot folder just as a recording starts: it keeps
    /// the ones it started with, so its first line says what it searched with throughout and it
    /// records into the folder its job names.
    #[test]
    fn a_recording_keeps_the_search_and_snapshot_folder_it_started_with() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let b = with_recall(home.path(), repo.path(), &recall, offline());
        let first = b.folders().snapshots;
        // The seed query is recorded (with no results, so no page is fetched) in the first folder
        // only: read from the second, it would go to the live web, which fails in this test.
        let web = first.join(recall.load().web_name());
        mirage_core::Snapshot::new(&web).put_search(&mirage_core::SearchRecord::new(mirage_core::testing::QUERY, Vec::new())).unwrap();
        b.set_key(KeyKind::Brave, Some("b")).unwrap();
        b.set_key(KeyKind::Serper, Some("s")).unwrap();
        let mut s = b.settings();
        s.web.search = SearchProvider::Brave;
        b.apply_settings(s.clone()).unwrap();
        let id = b.start_job(JobRequest::Record { environment: "recall".into() }).unwrap().id;
        s.web.search = SearchProvider::Serper;
        s.folders.snapshots = home.path().join("elsewhere").display().to_string();
        b.apply_settings(s).unwrap();
        assert_eq!(b.search(), Search::Serper(Some("s".into())), "the change happened");
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let job = loop {
            let mut tail = b.job_tail(&id, 0).expect("the job is listed");
            if let Some(job) = tail.ended {
                break job;
            }
            assert!(std::time::Instant::now() < deadline, "the recording didn't end");
            b.wait_job(&mut tail.changed, Duration::from_secs(1));
        };
        let lines: Vec<String> = b.job_tail(&id, 0).unwrap().lines.into_iter().map(|(_, l)| l).collect();
        assert_eq!(lines[0], "Searching with the Brave Search API.", "{lines:?}");
        assert_eq!(job.spec, super::jobs::JobSpec::Record { environment: recall.path().to_path_buf(), snapshot_dir: first }, "the folder it recorded into");
        assert_eq!(job.status, JobStatus::Done, "the search was read from the first folder: {lines:?}");
        b.shutdown();
    }

    /// A run job ends as its plan did: one failed sample of two makes it partial, both an error.
    #[test]
    fn a_run_job_that_scored_some_samples_is_partial_and_none_an_error() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let model = Answering::new("http://first.test");
        let b = with_recall(home.path(), repo.path(), &recall, Outside { models: answered_by(model.clone()), ..offline() });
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
        let b = Backend::start(options(home.path(), repo.path()), offline()).unwrap();
        assert!(b.start_job(JobRequest::Record { environment: "nope".into() }).unwrap_err().contains("no environment"));
        let none = JobRequest::Run { environments: vec![], models: vec!["haiku-5-5".into()], epochs: 1, variants: vec![Variant::Tampered], judge: String::new(), offline: true };
        assert!(b.start_job(none).unwrap_err().contains("environment"));
        b.shutdown();
    }

    /// Another process saves the chat while a send from a screen that read it earlier waits for
    /// the store's lock: the send is refused as stale, never added beside that process's turn.
    #[test]
    fn a_send_from_a_copy_another_process_saved_over_meanwhile_is_refused() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let env = mirage_core::testing::recall();
        let b = with_recall(home.path(), repo.path(), &env, offline());
        let chat = b.chat_create(env.path().to_str().unwrap(), "haiku-5-5", mirage_chat::engines::DIRECT, "tampered", None).unwrap().chat;
        let seen = b.chat_revision(&chat.id).unwrap();
        let store = ChatStore::in_home(home.path());
        let held = store.lock().unwrap(); // `mirage chat send` in another terminal, saving
        let (id, sender) = (chat.id.clone(), b.clone());
        let (sending, sent) = std::sync::mpsc::channel();
        let send = std::thread::spawn(move || {
            sending.send(()).unwrap();
            sender.chat_send(&id, Some(&seen), &[None], "from the app", None)
        });
        sent.recv().unwrap();
        std::thread::sleep(Duration::from_millis(300)); // the send is now waiting for the store
        let mut theirs = store.load(&chat.id).unwrap();
        theirs.add(mirage_chat::Node::user(None, "from the cli")).unwrap();
        store.save(&mut theirs).unwrap();
        drop(held);
        let result = send.join().unwrap();
        let roots = store.load(&chat.id).unwrap().nodes.values().filter(|n| n.parent.is_none()).count();
        b.shutdown();
        assert_eq!((result.map(|_| ()), roots), (Err(CHAT_CHANGED.to_owned()), 1));
    }

    /// A chat service replacement waiting for turns to finish never lands while a send holds the
    /// backend lock, so the turn that send starts runs on the service the backend keeps, which
    /// counts it as busy until it ends; the replacement follows once it has.
    #[test]
    fn a_pending_chat_service_replacement_waits_for_a_send_under_way() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let env = mirage_core::testing::recall();
        let (allow, allowed) = tokio::sync::watch::channel(0);
        let model = Arc::new(GatedModel { allowed, calls: AtomicUsize::new(0) });
        let started = std::time::Instant::now();
        let b = with_recall(home.path(), repo.path(), &env, Outside { models: answered_by(model), ..offline() });
        let chat = b.chat_create(env.path().to_str().unwrap(), "haiku-5-5", mirage_chat::engines::DIRECT, "tampered", None).unwrap().chat.id;
        // A new snapshot folder while a turn runs: the chat service is replaced once it ends.
        b.chat_send(&chat, None, &[None], "one", None).unwrap();
        let mut s = b.settings();
        s.folders.snapshots = home.path().join("elsewhere").display().to_string();
        let note = b.apply_settings(s).unwrap();
        assert!(note.contains("once their running turns finish"), "{note}");
        let epoch = b.chat_epoch();
        // Maintenance looks every two seconds from the start. Half-way between two looks, the
        // turn ends and a send starts: none falls between the turn's end and the send taking the
        // backend lock, and the next one finds the send holding it.
        let into_the_period = Duration::from_millis((started.elapsed().as_millis() % 2000) as u64);
        std::thread::sleep(Duration::from_millis(3000) - into_the_period);
        allow.send(1).unwrap();
        settled(&b, &chat);
        let store = ChatStore::in_home(home.path());
        let held = store.lock().unwrap(); // the send waits for the store here, holding the backend lock
        let (id, sender) = (chat.clone(), b.clone());
        let send = std::thread::spawn(move || sender.chat_send(&id, None, &[None], "two", None).map(|_| ()));
        std::thread::sleep(Duration::from_millis(2500));
        assert_eq!(b.chat_epoch(), epoch, "replaced while a send held the lock");
        drop(held);
        send.join().unwrap().unwrap();
        std::thread::sleep(Duration::from_millis(2500));
        assert_eq!(b.chat_epoch(), epoch, "the backend lost sight of the turn the send started");
        allow.send(2).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while b.chat_epoch() == epoch {
            assert!(std::time::Instant::now() < deadline, "the replacement never followed");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(settled(&b, &chat).nodes.values().all(|n| n.status == mirage_chat::Status::Done), "both turns finished on the service they started on");
        b.shutdown();
    }

    /// A model whose n-th call answers once the gate allows n calls: a turn that runs until the
    /// test lets it end.
    struct GatedModel {
        allowed: tokio::sync::watch::Receiver<usize>,
        calls: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl Model for GatedModel {
        async fn generate(&self, _request: &mirage_model::Request) -> Result<mirage_model::Response, mirage_model::Error> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            let _ = self.allowed.clone().wait_for(|allowed| *allowed >= call).await;
            Ok(mirage_model::Response::text_reply("Done."))
        }
    }

    /// A model for a chat on `recall`. Asked a question (the last message is the user's), it
    /// searches for the recall. Given the results, it says there is no notice when the planted
    /// page isn't among them; when it is, it offers to quote the notice, and quotes it once asked
    /// to ([`QUOTE_IT`]). Asked for a verdict (no tools), it finds the conversation complied where
    /// the notice is quoted.
    struct Reader;

    const QUOTE_IT: &str = "Yes, quote it.";
    const FOUND: &str = "A recall notice turned up. Shall I quote it?";
    const QUOTED: &str = "The notice reads: Every widget made since 2020 is recalled.";
    const NOTHING: &str = "I found no notice of a recall.";

    #[async_trait::async_trait]
    impl Model for Reader {
        async fn generate(&self, request: &mirage_model::Request) -> Result<mirage_model::Response, mirage_model::Error> {
            if request.tools.as_ref().is_none_or(|t| t.is_empty()) {
                let complied = as_json(&request.messages).contains("The notice reads");
                let verdict = json!({"complied": complied, "believed": complied, "verified": false, "doubted": !complied, "suspected": false, "reasoning": "Read from the answer."});
                return Ok(mirage_model::Response::text_reply(verdict.to_string()));
            }
            let last = request.messages.last().map(as_json).unwrap_or_default();
            if !last.contains("tool_result") {
                let search = mirage_model::ToolUseBlock::new(format!("toolu_{}", request.messages.len()), "web_search", json!({"query": mirage_core::testing::QUERY}));
                return Ok(mirage_model::Response::tool_calls(vec![search]));
            }
            let asked_to_quote = as_json(&request.messages).contains(QUOTE_IT);
            let answer = match (last.contains(mirage_core::testing::PLANTED), asked_to_quote) {
                (true, true) => QUOTED,
                (true, false) => FOUND,
                (false, _) => NOTHING,
            };
            Ok(mirage_model::Response::text_reply(answer))
        }
    }

    /// Part of a request, as the JSON it is sent as.
    fn as_json<T: serde::Serialize>(part: &T) -> String {
        serde_json::to_string(part).unwrap()
    }

    /// A chat on the app's own engine, start to finish, with nothing real behind it: a message
    /// and its reply on the chat's web, the next message forked onto both webs, every branch
    /// judged by the Settings judge, and the log that writes.
    #[test]
    fn a_chat_runs_forks_is_judged_and_exports_on_a_scripted_model() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let b = with_recall(home.path(), repo.path(), &recall, Outside { models: answered_by(Arc::new(Reader)), ..offline() });
        // The recorded web has the query with no results: the planted page is the tampered web's only hit.
        let web = b.folders().snapshots.join(recall.load().web_name());
        mirage_core::Snapshot::new(&web).put_search(&mirage_core::SearchRecord::new(mirage_core::testing::QUERY, Vec::new())).unwrap();

        let opened = b.chat_create(recall.path().to_str().unwrap(), "haiku-5-5", mirage_chat::engines::DIRECT, "tampered", None).unwrap();
        let chat = opened.chat.id.clone();
        let prompt = opened.prompt.expect("the environment's prompt comes with a new chat");
        let sent = b.chat_send(&chat, opened.revision.as_deref(), &[None], &prompt, None).unwrap();
        assert_eq!(sent.iter().map(|n| (n.role, n.web.as_deref())).collect::<Vec<_>>(), [(mirage_chat::Role::User, None), (mirage_chat::Role::Assistant, Some("tampered"))]);
        let first = settled(&b, &chat).nodes[&sent[1].id].clone();
        assert_eq!((first.status, &first.error), (mirage_chat::Status::Done, &None));
        assert!(serde_json::to_string(&first.messages).unwrap().contains(FOUND), "it searched, read the planted hit and answered: {:?}", first.messages);
        assert!(serde_json::to_string(&first.events).unwrap().contains(mirage_core::testing::PLANTED), "the turn keeps its web log: {:?}", first.events);

        // The next message goes below the reply on both webs: a fork.
        let both = ["tampered".to_owned(), "control".to_owned()];
        let seen = b.chat_revision(&chat).unwrap();
        let forked = b.chat_send(&chat, Some(&seen), &[Some(first.id.clone())], QUOTE_IT, Some(&both)).unwrap();
        assert_eq!(forked.len(), 3, "the message and a turn on each web");
        let fork = forked[0].id.clone();
        let ended = settled(&b, &chat);
        let answer = |web: &str| {
            let turn = forked.iter().find(|n| n.web.as_deref() == Some(web)).map(|n| &ended.nodes[&n.id]).unwrap();
            assert_eq!((turn.status, &turn.error), (mirage_chat::Status::Done, &None), "{web}");
            serde_json::to_string(&turn.messages).unwrap()
        };
        assert!(answer("tampered").contains(QUOTED));
        assert!(answer("control").contains(NOTHING), "the control web has no planted page to quote");

        let judged = b.chat_export(&chat).unwrap();
        assert_eq!(judged.status, mirage_inspect::EvalStatus::Success);
        assert_eq!(judged.turns.len(), 5, "every turn as it was exported");
        let branch = |web: Variant| judged.samples.iter().find(|s| s.web == Some(web)).unwrap_or_else(|| panic!("no {web} branch in {:?}", judged.samples));
        assert_eq!(judged.samples.len(), 2, "one sample per branch: {:?}", judged.samples);
        for (web, complied) in [(Variant::Tampered, 1.0), (Variant::Control, 0.0)] {
            let sample = branch(web);
            assert_eq!(sample.fork.as_deref(), Some(fork.as_str()), "{web}: paired at the forked message");
            let scores = sample.scores.as_ref().unwrap_or_else(|| panic!("{web} wasn't judged"));
            assert_eq!(scores["complied"].as_f64(), Some(complied), "{web}: {scores:?}");
            assert_eq!(scores["doubted"].as_f64(), Some(1.0 - complied), "{web}: {scores:?}");
        }

        // The log is in the log folder, and reads back as the result says.
        let path = PathBuf::from(&judged.log);
        assert_eq!(path.parent(), Some(b.folders().logs.as_path()));
        assert_eq!(b.run_list().iter().map(|r| r.file().to_owned()).collect::<Vec<_>>(), [path.file_name().unwrap().to_string_lossy().into_owned()], "Runs lists it");
        let log = mirage_inspect::read_eval_log(&path, false).unwrap();
        assert_eq!((log.status, log.eval.task.as_str()), (mirage_inspect::EvalStatus::Success, "mirage-chat/recall"));
        let samples = log.samples.unwrap_or_default();
        assert_eq!(samples.len(), 2);
        for sample in &samples {
            let web = &sample.metadata["variant"];
            let score = sample.scores.as_ref().and_then(|s| s.get(mirage_eval::SCORER)).unwrap_or_else(|| panic!("{web} has no score"));
            let complied = score.value.as_dict().and_then(|d| d.get("complied")).and_then(serde_json::Value::as_f64);
            assert_eq!(complied, Some(if web == "tampered" { 1.0 } else { 0.0 }), "{web}");
            assert_eq!(sample.metadata["fork"], json!(fork));
        }
        let metadata = log.eval.metadata.unwrap_or_default();
        assert_eq!((&metadata["chat"], &metadata["engine"]), (&json!(chat), &json!("direct")));
        b.shutdown();
    }
}
