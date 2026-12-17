//! The engine in the app's process: one tokio runtime, the gateway and its proxy, the chat
//! service, the environment library, eval logs, jobs and Inspect View.
//!
//! Screens call it from worker threads ([`crate::bridge::Bridge`]); every call blocks until its
//! answer is ready. Every call answers with typed view data, the owning crate's own types where
//! they fit (`crate::model` says which); JSON is left to the files on disk, the gateway's control
//! API and `mirage mcp`.

mod chats;
mod command;
mod connections;
pub mod engines;
pub mod gateway;
pub mod inspect;
pub mod jobs;
mod library;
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
use mirage_gateway::home::{mirage_home, process_env};
use mirage_model::Model;
use tokio_util::sync::CancellationToken;

use crate::settings::{self, Folders, KeyKind, Keys, Settings};
use crate::shellenv;
use engines::{GatewayClaudeCode, SearchLive, SettingsModel};
use gateway::{Phase, Supervisor};
use jobs::Jobs;

pub use chats::CHAT_CHANGED;
use chats::make_chats;
use command::{app_executable, mirage_program};
pub use connections::ClientSetup;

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
            gateway: Supervisor::new(&options.home, port, proxy),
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
    use mirage_chat::{ChatStore, Engine, ServiceConfig};
    use mirage_core::{SearchProvider, Variant, load_environment};

    use super::jobs::{JobInfo, JobRequest, JobStatus};
    use super::runs::search_line;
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
        assert_eq!(
            search_line(SearchProvider::Brave, &Search::Brave(None)),
            "Searching with the Brave Search API, whose key wasn't read yet when this recording started, so searches the snapshot lacks fail. Record again once it has been."
        );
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
        assert!(b.routing().unwrap_err().contains("isn't running"));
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
        while b.0.in_flight.count() == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        b.shutdown();
        assert_eq!(call.join().unwrap().unwrap_err(), "Mirage is quitting");
        assert_eq!(b.0.in_flight.count(), 0);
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
        use std::io::{Read, Write};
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
        // Conversation `x` on connection `c`, as the gateway sees a client's request (the upstream
        // is down; the request is noted first).
        let body = serde_json::json!({"model": "m", "messages": [{"role": "user", "content": "hello"}]}).to_string();
        let mut http = std::net::TcpStream::connect(("127.0.0.1", s.gateway.port)).unwrap();
        write!(
            http,
            "POST /c/c/v1/messages HTTP/1.1\r\nHost: 127.0.0.1\r\nx-claude-code-session-id: x\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        http.read_to_end(&mut Vec::new()).unwrap();
        let path = environment.path().to_str().unwrap();
        let own = b.arm(path, Variant::Control, Some("x")).unwrap();
        assert_eq!(own.connection.as_deref(), Some("c"), "a conversation's rule, on the connection it was seen on");
        let rules = vec![own, b.arm(path, Variant::Tampered, Some("sess")).unwrap()];
        let under_test = |b: &Backend| b.0.gateway.gateway().is_some_and(|g| g.under_test("c"));
        assert!(under_test(&b));
        assert_eq!(b.gateway_info().armed, 2);
        b.pause_gateway();
        assert_eq!(b.0.gateway.user_rules(), rules, "a paused gateway's rules are the saved ones");
        b.start_gateway().unwrap();
        assert_eq!(b.0.gateway.user_rules(), rules, "each rule keeps its id and its connection across pause and resume");
        assert!(under_test(&b), "x's rule puts c under test before x is seen again");
        let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        s.gateway.port = busy.local_addr().unwrap().port();
        assert!(b.apply_settings(s.clone()).unwrap().contains("in use"));
        assert_eq!(b.0.gateway.user_rules(), rules, "a gateway that failed to start still has its saved rules");
        s.gateway.port = inspect::free_port().unwrap();
        assert_eq!(b.apply_settings(s).unwrap(), "");
        let info = b.gateway_info();
        assert_eq!((info.phase, info.armed), (Phase::Running, 2), "kept across a failed restart");
        assert_eq!(b.0.gateway.user_rules(), rules, "and across a failed restart");
        assert!(under_test(&b));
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
        let b = Backend::start(options(home.path(), repo.path())).unwrap();
        wait_started(&b);
        let mut s = b.settings();
        s.gateway.port = inspect::free_port().unwrap();
        s.gateway.proxy_port = 0;
        s.gateway.start_on_open = false;
        b.apply_settings(s).unwrap();
        b.pause_gateway();
        let saved = serde_json::json!({
            "connections": [{"name": "alpha", "created": 1.0}],
            "rules": [{"id": "old", "environment": environment.path(), "variant": "tampered", "connection": "alpha", "session": "conv", "owner": null}],
        });
        std::fs::write(home.path().join("gateway.json"), saved.to_string()).unwrap();
        b.start_gateway().unwrap();
        let rule = |b: &Backend| b.gateway_status().unwrap().rules.into_iter().map(|r| (r.rule.id, r.rule.connection)).collect::<Vec<_>>();
        assert_eq!(rule(&b), [("old".to_string(), Some("alpha".to_string()))], "read back as saved");
        b.pause_gateway();
        b.start_gateway().unwrap();
        assert_eq!(rule(&b), [("old".to_string(), Some("alpha".to_string()))], "the same id and connection after resuming");
        assert!(b.0.gateway.gateway().is_some_and(|g| g.under_test("alpha")));
        b.connection_remove("alpha").unwrap();
        assert!(rule(&b).is_empty(), "removing alpha removes its conversation's rule");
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
        let search = mirage_gateway::clientenv::Shell::native().prefix("MIRAGE_SEARCH", "keyless");
        assert!(job.command.starts_with(&search), "its command searches as it did: {}", job.command);
        assert!(!provenance.to_string().contains("\"k\""));
        b.shutdown();
    }

    /// Settings change the search and the snapshot folder just as a recording starts: it keeps
    /// the ones it started with, so its first line says what it searched with throughout and it
    /// records into the folder its job names.
    #[test]
    fn a_recording_keeps_the_search_and_snapshot_folder_it_started_with() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let b = with_recall(home.path(), repo.path(), &recall);
        let first = b.folders().snapshots;
        // The seed query is recorded (with no results, so no page is fetched) in the first folder
        // only: read from the second, it would go to the search and fail for want of a key.
        let web = first.join(recall.load().web_name());
        mirage_core::Snapshot::new(&web).put_search(&mirage_core::SearchRecord::new(mirage_core::testing::QUERY, Vec::new())).unwrap();
        b.0.live.set(Search::Brave(None));
        let id = b.start_job(JobRequest::Record { environment: "recall".into() }).unwrap().id;
        b.0.live.set(Search::Serper(None));
        let mut s = b.settings();
        s.folders.snapshots = home.path().join("elsewhere").display().to_string();
        b.apply_settings(s).unwrap();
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
        assert!(lines[0].contains("Brave"), "{lines:?}");
        assert_eq!(job.spec, super::jobs::JobSpec::Record { environment: recall.path().to_path_buf(), snapshot_dir: first }, "the folder it recorded into");
        assert_eq!(job.status, JobStatus::Done, "the search was read from the first folder: {lines:?}");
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

    /// Another process saves the chat while a send from a screen that read it earlier waits for
    /// the store's lock: the send is refused as stale, never added beside that process's turn.
    #[test]
    fn a_send_from_a_copy_another_process_saved_over_meanwhile_is_refused() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let env = mirage_core::testing::recall();
        let b = with_recall(home.path(), repo.path(), &env);
        b.0.model.use_model(Answering::new("http://fake.test"));
        let chat = b.chats().create(mirage_chat::NewChat::new(env.path(), "haiku-5-5")).unwrap();
        let seen = b.chat_revision(&chat.id).unwrap();
        let store = ChatStore::in_home(home.path());
        let held = store.lock().unwrap(); // `mirage chat send` in another terminal, saving
        let (id, sender) = (chat.id.clone(), b.clone());
        let send = std::thread::spawn(move || sender.chat_send(&id, Some(&seen), &[None], "from the app", None));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while b.0.lifecycle.try_lock().is_ok() {
            assert!(std::time::Instant::now() < deadline, "the send never started");
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(100)); // the send is now waiting for the store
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
        let b = with_recall(home.path(), repo.path(), &env);
        let (open, gate) = tokio::sync::watch::channel(false);
        let gated = {
            let _enter = b.0.rt.enter();
            let config = ServiceConfig { store: ChatStore::in_home(home.path()), snapshot_dir: home.path().join("snapshots"), live: None };
            ChatService::new(config, vec![(mirage_chat::engines::DIRECT.to_owned(), Arc::new(Gated(gate)) as Arc<dyn Engine>)])
        };
        write(&b.0.chats, gated.clone());
        let chat = gated.create(mirage_chat::NewChat::new(env.path(), "haiku-5-5")).unwrap();
        let epoch = b.chat_epoch();
        b.0.chat_pending.store(true, Ordering::SeqCst); // a settings change waiting for idle chats
        {
            // What `chat_send` does under the lock, after maintenance has had a tick to look.
            let _lock = b.lock();
            std::thread::sleep(Duration::from_millis(2500));
            assert_eq!(b.chat_epoch(), epoch, "replaced while a send held the lock");
            let _enter = b.0.rt.enter();
            b.chats().send(&chat.id, &[None], "hi", None).unwrap();
        }
        std::thread::sleep(Duration::from_millis(2500));
        assert!(b.chats_busy(), "the backend lost sight of the running turn");
        assert_eq!(b.chat_epoch(), epoch);
        open.send(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while b.chat_epoch() == epoch {
            assert!(std::time::Instant::now() < deadline, "the replacement never followed");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(gated.running_here(), 0);
        b.shutdown();
    }
}
