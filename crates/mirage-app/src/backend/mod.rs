//! The engine in the app's process: one tokio runtime, the gateway and its proxy, the chat
//! service, the environment library, eval logs, jobs and Inspect View. Screens call it from
//! worker threads ([`crate::bridge::Bridge`]); every call blocks until its answer is ready.
//!
//! A settings change that has to wait for running chat turns (`change.rs` decides which) lands
//! when the last one ends, under the same lock a chat send and a gateway start take.

pub mod change;
mod chats;
mod command;
mod connections;
pub mod engines;
pub mod gateway;
pub mod inspect;
pub mod jobs;
mod judging;
mod library;
pub mod outside;
mod runs;
pub mod shipped;
#[cfg(any(test, feature = "testing"))]
pub mod testing;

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
use tokio_util::sync::CancellationToken;

use crate::settings::{self, Folders, KeyKind, Keys, Settings};
use crate::shellenv;
use change::{Reaction, Resolved, When};
use engines::{ClientEngines, SearchLive, SettingsModel};
use gateway::{Phase, Supervisor};
use jobs::{JobSpec, Jobs};
use outside::{ClientJudges, ClientModels, ClientSignIn, Executable, ShellEnv};

pub use change::{Failure, Outcome, Status};
use chats::make_chats;
pub use chats::{CHAT_CHANGED, SignInAnswer};
use command::mirage_program;
pub use connections::{ClientSetup, CodexSetup};
pub use engines::{NoList, ProviderModels};
pub use mirage_chat::{Client, SignIn};
pub use outside::{ApiClient, Listen, LoginItem, MemoryLoginItem, ModelCalls, Outside};

#[derive(Clone, Debug)]
pub struct Options {
    pub home: PathBuf,
    /// The repo checkout, whose folders are the default ones.
    pub repo: Option<PathBuf>,
    /// Use (and save) these settings instead of the file's.
    pub settings: Option<Settings>,
}

impl Options {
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
    settings_error: Option<String>,
    env: RwLock<Arc<HashMap<String, String>>>,
    keys: RwLock<Keys>,
    model: Arc<SettingsModel>,
    live: Arc<SearchLive>,
    search_sync: Mutex<()>,
    /// Held from a read of the keys file to `use_keys`, and across an edit. Bridge calls and startup
    /// run on different threads: two edits at once would each save over the other's, and an older
    /// read applied after a newer save would put a removed key back in use.
    keys_sync: Mutex<()>,
    /// The login shell's environment has been read (or couldn't be).
    shell_read: AtomicBool,
    clients: ClientEngines,
    client_models: ClientModels,
    client_sign_in: ClientSignIn,
    client_judge: ClientJudges,
    login_item: Arc<dyn LoginItem>,
    executable: Executable,
    chats: RwLock<ChatService>,
    /// Bumped when the chat service is replaced, so streams subscribe again.
    chat_epoch: AtomicU64,
    /// Settings were saved for quitting; an apply still in flight must not write over them.
    settings_final: AtomicBool,
    /// What the latest settings change did, as it stands: what it put off is struck as it lands.
    outcome: RwLock<Outcome>,
    landed: Counter,
    runs: RwLock<Arc<Runs>>,
    gateway: Supervisor,
    jobs: Arc<Jobs>,
    inspect: inspect::InspectView,
    /// Gateway starts and stops, chat sends and settings changes take turns on it.
    lifecycle: Mutex<Lifecycle>,
    started: Latch,
    /// `mirage` as copied commands spell it ([`mirage_program`]), worked out when the shell's
    /// environment arrives and after an install or uninstall, not on every redraw.
    program: RwLock<String>,
    closed: AtomicBool,
    /// The runs and chat exports writing their logs now, which deleting a log asks.
    writers: Arc<runs::Writers>,
    /// Calls running on the runtime from other threads. Quitting waits for them before it stops
    /// the runtime, which would otherwise panic their timers.
    in_flight: InFlight,
    quitting: CancellationToken,
}

struct Lifecycle {
    /// The settings each part of the engine runs on. It follows the saved settings part by part,
    /// as each reaction to a change happens; a part whose reaction is put off keeps what it
    /// still runs on, which is all that says the work is owed.
    runs_on: Resolved,
    /// A task is waiting for the running chat turns to finish, to land what was put off.
    waiting: bool,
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
    /// The shell's environment and the gateway follow on a thread of their own, so this returns
    /// at once.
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
        let Outside { models, endpoints, web, claude_code, codex, client_models, client_sign_in, client_judge, listen, login_item, env, shell_env, executable } = outside;
        let program = mirage_program(&env, command::resolved(&executable).ok().as_deref());
        // Read before the login shell, so saved keys are in use from the first call and the first
        // model list.
        let keys = settings::read_keys(&options.home, &env);
        let model = Arc::new(SettingsModel::new(models, endpoints, &keys, &env));
        let live = Arc::new(SearchLive::new(web, settings.search(&keys, false)));
        let clients = ClientEngines::new(claude_code, codex);
        let runs_on = Resolved::of(&settings, options.repo.as_deref(), &options.home, &env);
        // Copy in the environments the app ships before anything lists the library.
        if let Err(e) = mirage_core::shipped::sync(&runs_on.environments, &shipped::environments()) {
            eprintln!("mirage: couldn't copy the shipped environments into {}: {e}", runs_on.environments.display());
        }
        let chats = {
            let _enter = rt.enter();
            make_chats(&options.home, &runs_on.chats, &model, &live, &clients)
        };
        let inner = Inner {
            runtime: Mutex::new(Some(runtime)),
            rt,
            home: options.home.clone(),
            repo: options.repo.clone(),
            settings: RwLock::new(settings),
            settings_error,
            env: RwLock::new(Arc::new(env)),
            keys: RwLock::new(keys),
            model,
            live,
            search_sync: Mutex::new(()),
            keys_sync: Mutex::new(()),
            shell_read: AtomicBool::new(false),
            clients,
            client_models,
            client_sign_in,
            client_judge,
            login_item,
            executable,
            chats: RwLock::new(chats),
            chat_epoch: AtomicU64::new(0),
            settings_final: AtomicBool::new(false),
            outcome: RwLock::default(),
            landed: Counter::default(),
            runs: RwLock::new(Arc::new(Runs::new(runs_on.logs.clone()))),
            gateway: Supervisor::new(&options.home, runs_on.gateway.port, runs_on.gateway.proxy_port, listen),
            jobs: Arc::default(),
            inspect: inspect::InspectView::default(),
            lifecycle: Mutex::new(Lifecycle { runs_on, waiting: false }),
            started: Latch::default(),
            program: RwLock::new(program),
            closed: AtomicBool::new(false),
            writers: Default::default(),
            in_flight: Default::default(),
            quitting: CancellationToken::new(),
        };
        let backend = Backend(Arc::new(inner));
        let starting = backend.clone();
        std::thread::Builder::new().name("mirage-start".into()).spawn(move || starting.startup(&shell_env)).map_err(|e| format!("can't start: {e}"))?;
        Ok(backend)
    }

    /// The keys are read again after the shell's environment, since the shell can hold a search's
    /// key and each provider's credentials.
    fn startup(&self, shell_env: &ShellEnv) {
        let shell = shell_env();
        {
            // The shell's environment can name another upstream. It arrives under the lock a
            // settings change takes, together with what the gateway runs on, so it is what the
            // gateway starts on (at once, or on Resume) and never reads as a change of settings.
            let mut life = self.lock();
            write(&self.0.env, Arc::new(shellenv::merge((*self.env()).clone(), shell)));
            let became = if self.settings().gateway.start_on_open {
                match self.start_gateway_as_set(&mut life) {
                    Ok(()) => Status::Done,
                    Err(why) => Status::Failed(Failure::Gateway(why)),
                }
            } else {
                life.runs_on.gateway = self.resolved().gateway;
                let _ = self.block(self.0.gateway.stop(Phase::Paused));
                Status::WaitingForResume
            };
            // A change made while the engine waited for the shell left the gateway to this.
            self.settle_gateway(became, true);
        }
        self.refresh_program();
        self.0.shell_read.store(true, Ordering::SeqCst);
        {
            // Applied even when the keys are unchanged: the shell's environment and `shell_read` are new.
            let _sync = self.0.keys_sync.lock().unwrap_or_else(|e| e.into_inner());
            self.use_keys(settings::read_keys(&self.0.home, &self.env()));
        }
        self.0.started.set();
    }

    fn use_keys(&self, keys: Keys) {
        let env = self.env();
        self.0.model.update(&keys, &env);
        write(&self.0.keys, keys);
        self.sync_search();
    }

    /// Points the live web at the search the current settings and keys pick. Keys arrive and
    /// settings change on different threads, so each re-pick reads both under one lock: the last
    /// one to run always sees the latest of each.
    fn sync_search(&self) {
        let _sync = self.0.search_sync.lock().unwrap_or_else(|e| e.into_inner());
        let search = self.settings().search(&self.keys(), self.0.shell_read.load(Ordering::SeqCst));
        self.0.live.set(search);
    }

    pub fn search(&self) -> Search {
        self.0.live.search()
    }

    /// Brings each part of the engine to the saved settings as far as the gateway's phase and the
    /// running chat turns allow ([`change::plan`] decides which and when). A part that has to wait
    /// keeps what it runs on, and a task that wakes when the last turn ends brings it along.
    /// Call it holding the lifecycle lock, which a chat send takes to start a turn: none starts
    /// between the look at the running turns and what is done on the strength of it.
    fn react(&self, life: &mut Lifecycle) -> Outcome {
        let new = self.resolved();
        let mut outcome = Outcome::default();
        for (reaction, when) in change::plan(&life.runs_on, &new, &self.0.gateway.phase(), self.chats_busy()) {
            let status = match when {
                When::Now => self.carry_out(reaction, &new),
                When::OnceIdle => Status::PutOff,
                When::OnResume => Status::WaitingForResume,
                // The engine's start does it, and says what became of it then
                // (`startup`): until it has, this is what it is about to do.
                When::AtStart if self.settings().gateway.start_on_open => Status::Done,
                When::AtStart => Status::WaitingForResume,
            };
            // Tried counts as followed, done or not: a failed restart is tried again by Retry
            // (or the next change to its settings), and Resume starts on the settings as they
            // are then.
            if status != Status::PutOff {
                life.runs_on.follow(reaction, &new);
            }
            outcome.set(reaction, status);
        }
        if outcome.put_off() && !life.waiting {
            life.waiting = true;
            self.land_once_idle();
        }
        outcome
    }

    fn carry_out(&self, reaction: Reaction, new: &Resolved) -> Status {
        match reaction {
            Reaction::LoginItem => match self.0.login_item.set_enabled(new.open_at_login) {
                Ok(rune::LoginItemStatus::RequiresApproval) => Status::Failed(Failure::LoginItemNeedsApproval),
                Ok(_) => Status::Done,
                Err(why) => Status::Failed(Failure::LoginItemRefused(why)),
            },
            // No restart: the gateway, chats and jobs all search through the same live web.
            Reaction::Search => {
                self.sync_search();
                Status::Done
            }
            // Each call that reads the library or starts a preview, a run or a recording takes
            // its folders from the settings, so these have moved with the save.
            Reaction::Library | Reaction::Web => Status::Done,
            Reaction::Runs => {
                write(&self.0.runs, Arc::new(Runs::new(new.logs.clone())));
                Status::Done
            }
            Reaction::Chats => {
                self.replace_chats(&new.chats);
                Status::Done
            }
            Reaction::Gateway => match self.start_gateway_on(&new.gateway) {
                Ok(()) => Status::Done,
                Err(why) => Status::Failed(Failure::Gateway(why)),
            },
        }
    }

    /// Starts the task that lands what a settings change put off: it sleeps until this app runs
    /// no chat turn, then reacts again under the lifecycle lock, on the settings as they are
    /// then. Quitting drops it with the runtime.
    fn land_once_idle(&self) {
        let weak: Weak<Inner> = Arc::downgrade(&self.0);
        let (chats, jobs) = (self.chats(), self.0.jobs.clone());
        self.0.rt.spawn(async move {
            chats.idle().await;
            jobs.idle_where(JobSpec::through_client).await;
            let Some(inner) = weak.upgrade() else { return };
            let b = Backend(inner);
            // Not on one of the runtime's workers: the lock can be held a while, and starting
            // the gateway blocks on this runtime.
            let _ = tokio::task::spawn_blocking(move || b.land()).await;
        });
    }

    /// What was put off, now that the chat turns it waited for have ended. A turn a send started
    /// since leaves it put off, with a task waiting again ([`react`](Self::react)); a change
    /// made since is planned as it stands, so nothing is done for settings that moved on or back.
    fn land(&self) {
        let mut life = self.lock();
        life.waiting = false;
        // Quitting restarts nothing: not once it has begun, nor on the settings saved for it.
        if self.0.closed.load(Ordering::SeqCst) || self.0.settings_final.load(Ordering::SeqCst) {
            return;
        }
        let landed = self.react(&mut life);
        if landed.landed() {
            self.0.outcome.write().unwrap_or_else(|e| e.into_inner()).land(&landed);
            self.0.landed.bump();
        }
    }

    pub fn landed(&self) -> u64 {
        self.0.landed.get()
    }

    /// Waits up to `timeout` for work a settings change put off to land after the `seen`-th
    /// time: the count then, or `None` when nothing did. [`settings_outcome`](Self::settings_outcome)
    /// says what became of it.
    pub fn wait_landed(&self, seen: u64, timeout: Duration) -> Option<u64> {
        self.0.landed.wait_past(seen, timeout)
    }

    /// What the latest settings change did, as it stands: a reaction it put off reads as what
    /// became of it once it has landed.
    pub fn settings_outcome(&self) -> Outcome {
        read(&self.0.outcome)
    }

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

    fn lock(&self) -> std::sync::MutexGuard<'_, Lifecycle> {
        self.0.lifecycle.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn resolved(&self) -> Resolved {
        Resolved::of(&self.settings(), self.repo(), self.home(), &self.env())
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

    pub fn wait_started(&self, timeout: Duration) -> bool {
        self.0.started.wait(timeout)
    }

    pub fn keys(&self) -> Keys {
        read(&self.0.keys)
    }

    /// The providers whose models can't be called now, each with why: no key is saved for it
    /// and the shell has no credentials for it.
    pub fn uncredentialed(&self) -> Vec<(mirage_model::Provider, String)> {
        mirage_model::Provider::ALL.into_iter().filter_map(|provider| self.0.model.unavailable(&provider).map(|why| (provider, why))).collect()
    }

    fn live(&self, record: bool) -> Option<Arc<dyn Live>> {
        record.then(|| self.0.live.clone() as Arc<dyn Live>)
    }

    /// Saves `new` and brings the engine to it. The answer says what became of each part the
    /// change reached: done, put off until this app's chat turns finish, waiting for Resume, or
    /// failed and why; empty when nothing but saving was needed. The error is the settings
    /// file's: nothing is applied when it can't be saved.
    pub fn apply_settings(&self, new: Settings) -> Result<Outcome, String> {
        let mut life = self.lock();
        if self.0.settings_final.load(Ordering::SeqCst) || new == self.settings() {
            return Ok(Outcome::default());
        }
        new.save(self.home())?;
        write(&self.0.settings, new);
        let outcome = self.react(&mut life);
        write(&self.0.outcome, outcome.clone());
        Ok(outcome)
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
            self.0.login_item.set_enabled(new.general.open_at_login).map_err(|e| format!("Open at login: {e}"))?;
        }
        write(&self.0.settings, new);
        Ok(())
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

    /// The file is read again first, so a hand edit made since isn't lost, and one that doesn't
    /// read is never written over.
    fn edit_keys<T>(&self, change: impl FnOnce(&mut mirage_core::keys::Keys) -> Result<T, String>) -> Result<T, String> {
        let _sync = self.0.keys_sync.lock().unwrap_or_else(|e| e.into_inner());
        let (done, _) = mirage_core::keys::edit(&self.keys_path(), change)?;
        self.read_keys_again();
        Ok(done)
    }

    pub fn keys_path(&self) -> PathBuf {
        mirage_core::keys::path(self.home())
    }

    /// `true` when it took the place of a key already called `name`.
    pub fn save_key(&self, kind: KeyKind, name: &str, key: &str) -> Result<bool, String> {
        self.edit_keys(|keys| keys.put(kind, name, key))
    }

    pub fn remove_key(&self, kind: KeyKind, name: &str) -> Result<(), String> {
        self.edit_keys(|keys| if keys.remove(kind, name) { Ok(()) } else { Err(format!("no {} is called {name}", kind.title())) })
    }

    pub fn set_default_key(&self, kind: KeyKind, name: &str) -> Result<(), String> {
        self.edit_keys(|keys| keys.set_default(kind, name))
    }

    /// Adds the endpoint at `url`'s host or changes the one there, keeping its keys; its host is the answer.
    pub fn save_endpoint(&self, url: &str, label: Option<&str>, apis: &[mirage_core::keys::Api]) -> Result<String, String> {
        self.edit_keys(|keys| keys.set_endpoint(url, label, apis))
    }

    pub fn remove_endpoint(&self, host: &str) -> Result<(), String> {
        self.edit_keys(|keys| if keys.remove_endpoint(host) { Ok(()) } else { Err(format!("no endpoint is at {host}")) })
    }

    /// `true` when it took the place of a key already called `name`.
    pub fn save_endpoint_key(&self, host: &str, name: &str, key: &str) -> Result<bool, String> {
        self.edit_keys(|keys| keys.endpoint_mut(host).ok_or_else(|| format!("no endpoint is at {host}"))?.put_key(name, key))
    }

    pub fn remove_endpoint_key(&self, host: &str, name: &str) -> Result<(), String> {
        self.edit_keys(|keys| {
            let endpoint = keys.endpoint_mut(host).ok_or_else(|| format!("no endpoint is at {host}"))?;
            if endpoint.remove_key(name) { Ok(()) } else { Err(format!("{host} has no key called {name}")) }
        })
    }

    pub fn set_default_endpoint_key(&self, host: &str, name: &str) -> Result<(), String> {
        self.edit_keys(|keys| keys.endpoint_mut(host).ok_or_else(|| format!("no endpoint is at {host}"))?.set_default_key(name))
    }

    /// True when reading the file again changed anything.
    pub fn reload_keys(&self) -> bool {
        let _sync = self.0.keys_sync.lock().unwrap_or_else(|e| e.into_inner());
        self.read_keys_again()
    }

    /// Under `keys_sync`.
    fn read_keys_again(&self) -> bool {
        let keys = settings::read_keys(self.home(), &self.env());
        let changed = keys != self.keys();
        if changed {
            self.use_keys(keys);
        }
        changed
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
        self.0.clients.clear();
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

const LOGIN_ITEMS: &str = if cfg!(windows) { "Settings › Apps › Startup" } else { "System Settings › General › Login Items" };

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

    fn wait(&self, timeout: Duration) -> bool {
        let set = self.set.lock().unwrap_or_else(|e| e.into_inner());
        let (set, _) = self.changed.wait_timeout_while(set, timeout, |set| !*set).unwrap_or_else(|e| e.into_inner());
        *set
    }
}

#[derive(Default)]
struct Counter {
    count: Mutex<u64>,
    moved: std::sync::Condvar,
}

impl Counter {
    fn bump(&self) {
        *self.count.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.moved.notify_all();
    }

    fn get(&self) -> u64 {
        *self.count.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait_past(&self, seen: u64, timeout: Duration) -> Option<u64> {
        let count = self.count.lock().unwrap_or_else(|e| e.into_inner());
        let (count, _) = self.moved.wait_timeout_while(count, timeout, |count| *count <= seen).unwrap_or_else(|e| e.into_inner());
        (*count > seen).then_some(*count)
    }
}

/// Calls running on the runtime from other threads ([`Backend::block`]), which quitting waits for.
#[derive(Default)]
struct InFlight {
    count: Mutex<usize>,
    idle: std::sync::Condvar,
}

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
    use mirage_core::{SearchProvider, Variant, load_environment};
    use mirage_eval::Routed;
    use mirage_eval::judges::{JudgeChoice, JudgeEngine, JudgeWith};
    use mirage_gateway::Target;
    use mirage_model::{Model, Provider, ScriptedModel};
    use serde_json::json;

    use super::gateway::GatewayFailure;
    use super::jobs::{JobInfo, JobRequest, JobStatus};
    use super::outside::{ClientEngine, Models};
    use super::runs::search_line;
    use super::testing::{DOWN, NoClient, answered_by, offline};
    use super::*;
    use mirage_core::keys::Source;

    fn connection(name: &str) -> Target {
        Target::Connection { name: name.into() }
    }

    fn options(home: &Path, repo: &Path) -> Options {
        let mut s = Settings::default();
        s.gateway.start_on_open = false;
        Options { home: home.to_path_buf(), repo: Some(repo.to_path_buf()), settings: Some(s) }
    }

    fn wait_started(b: &Backend) {
        assert!(b.wait_started(Duration::from_secs(2)), "startup didn't finish");
    }

    fn start(home: &Path, repo: &Path, outside: Outside) -> Backend {
        let b = Backend::start(options(home, repo), outside).unwrap();
        wait_started(&b);
        b
    }

    /// Starts the gateway on OS-picked ports with no proxy and returns the API's port. Needs an
    /// outside that listens on ports.
    fn serve(b: &Backend) -> u16 {
        let mut s = b.settings();
        s.gateway.port = 0;
        s.gateway.proxy_port = 0;
        b.apply_settings(s).unwrap();
        b.start_gateway().unwrap();
        b.gateway_info().port
    }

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

    fn chat_now(b: &Backend, id: &str) -> mirage_chat::Chat {
        let (mut sub, _) = b.chat_subscribe(id).unwrap();
        let events = b.chat_events(&mut sub, Duration::from_millis(1)).unwrap();
        events.into_iter().find_map(|e| if let ChatEvent::Chat(view) = e { Some(view.chat) } else { None }).expect("a subscription starts with the chat")
    }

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
        assert_eq!(brave.search(&Keys::default(), false).0, Search::Brave(None), "before the shell is read, Brave waits for a key it may hold");
        assert_eq!(brave.search(&Keys::default().with(KeyKind::Brave, "b"), false).0, Search::Brave(Some("b".into())), "a saved key needs no waiting");
        assert_eq!(brave.search(&Keys::default(), true).0, Search::Keyless);
        let mut serper = s.clone();
        serper.web.search = SearchProvider::Serper;
        assert_eq!(serper.search(&Keys::default(), false).0, Search::Serper(None), "and so does Serper");
        assert_eq!(serper.search(&Keys::default().with(KeyKind::Serper, "s"), true).0, Search::Serper(Some("s".into())));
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
        assert_eq!(b.apply_settings(s.clone()).unwrap(), Outcome::from([(Reaction::Search, Status::Done)]));
        assert_eq!(b.search(), Search::Keyless, "Brave without a key stays keyless");
        b.save_key(KeyKind::Brave, "main", "k").unwrap();
        assert_eq!(b.search(), Search::Brave(Some("k".into())), "the key arriving turns Brave on");
        b.remove_key(KeyKind::Brave, "main").unwrap();
        assert_eq!(b.search(), Search::Keyless, "and removing it falls back");
        b.save_key(KeyKind::Brave, "main", "k").unwrap();
        s.web.search = SearchProvider::Keyless;
        b.apply_settings(s).unwrap();
        assert_eq!(b.search(), Search::Keyless, "a saved key doesn't keep Brave on once Yahoo (no key) is picked");
        assert_eq!(b.gateway_info().phase, Phase::Paused, "no restart");
        b.shutdown();
    }

    #[test]
    fn saved_keys_are_in_use_at_once_and_a_search_waits_only_for_the_shells_key() {
        let slow_shell = |with: &'static [(&'static str, &'static str)]| {
            let (answer, shell) = std::sync::mpsc::channel::<()>();
            let shell = Mutex::new(shell);
            let shell_env: ShellEnv = Arc::new(move || {
                let _ = shell.lock().unwrap().recv();
                Some(with.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())).collect())
            });
            (answer, shell_env)
        };
        let on_brave = |home: &Path, repo: &Path| {
            let mut o = options(home, repo);
            if let Some(s) = &mut o.settings {
                s.web.search = SearchProvider::Brave;
            }
            o
        };
        type Asked = Vec<(Provider, Option<String>)>;
        let asked: Arc<Mutex<Asked>> = Arc::default();
        let models: Models = Arc::new({
            let asked = asked.clone();
            move |provider, key, _| {
                asked.lock().unwrap().push((provider.clone(), key.map(str::to_owned)));
                Ok(ModelCalls::to(Arc::new(ScriptedModel::default())))
            }
        });

        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(mirage_core::keys::path(home.path()), "[brave.main]\nkey = \" k \"\n[anthropic.main]\nkey = \"sk-ant-saved\"\n").unwrap();
        let (answer, shell_env) = slow_shell(&[("FROM_THE_SHELL", "1"), ("BRAVE_API_KEY", "from-the-shell")]);
        let b = Backend::start(on_brave(home.path(), repo.path()), Outside { models, shell_env, ..offline() }).unwrap();
        assert!(!b.started());
        assert_eq!(b.search(), Search::Brave(Some("k".into())), "the key the file holds, trimmed, before the shell has answered");
        assert_eq!(b.keys().in_use(KeyKind::Anthropic), Some("main"));
        assert_eq!(asked.lock().unwrap().first(), Some(&(Provider::Anthropic, Some("sk-ant-saved".to_owned()))), "the first client made is the saved key's");
        answer.send(()).unwrap();
        wait_started(&b);
        assert_eq!(b.search(), Search::Brave(Some("k".into())), "and the saved key still wins over the shell's");
        assert_eq!(b.env().get("FROM_THE_SHELL").map(String::as_str), Some("1"), "the shell's environment is merged in");
        assert_eq!(b.env().get("ANTHROPIC_BASE_URL"), None, "a provider's variable is the shell's alone, and the shell has none");
        b.shutdown();

        // No saved key: the shell may hold one, so Brave waits for the shell rather than search keyless.
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (answer, shell_env) = slow_shell(&[("BRAVE_API_KEY", "from-the-shell")]);
        let b = Backend::start(on_brave(home.path(), repo.path()), Outside { shell_env, ..offline() }).unwrap();
        assert_eq!((b.started(), b.search()), (false, Search::Brave(None)), "Brave waits for its key");
        assert_eq!((b.keys().file, b.keys().error), (Default::default(), None));
        answer.send(()).unwrap();
        wait_started(&b);
        assert_eq!(b.search(), Search::Brave(Some("from-the-shell".into())));
        b.shutdown();
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let b = Backend::start(on_brave(home.path(), repo.path()), offline()).unwrap();
        wait_started(&b);
        assert_eq!(b.search(), Search::Keyless);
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

    #[test]
    fn quitting_ends_a_call_that_would_outlast_it() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let b = with_recall(home.path(), repo.path(), &recall, offline());
        let chat = b.chat_create(mirage_chat::NewChat::new(recall.path().to_str().unwrap(), "haiku-5-5").engine(mirage_chat::engines::DIRECT)).unwrap().chat.id;
        let (mut updates, _) = b.chat_subscribe(&chat).unwrap();
        // The first answer is the chat itself; nothing follows it, so the next call waits.
        b.chat_events(&mut updates, Duration::from_secs(600)).unwrap();
        let (waiting, waits) = std::sync::mpsc::channel();
        let call = std::thread::spawn({
            let b = b.clone();
            // `chat_events` with a signal once its wait is under way: a call counted but not yet
            // past the quitting check would be refused at once instead of given its time.
            move || {
                b.block(async {
                    waiting.send(()).unwrap();
                    updates.wait(Duration::from_secs(600)).await
                })
                .unwrap_err()
            }
        });
        waits.recv().unwrap();
        let quitting = std::time::Instant::now();
        b.shutdown();
        assert_eq!(call.join().unwrap(), "Mirage is quitting");
        assert!(quitting.elapsed() >= Duration::from_secs(2), "quitting gave the call its time first: {:?}", quitting.elapsed());
    }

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
        assert!(!b.mirage_command().contains("mirage-app") && b.env_command().ends_with("mirage claude"), "the commands to copy stop naming where it was: {}", b.env_command());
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
        assert_eq!(b.apply_settings(s.clone()).unwrap(), Outcome::from([(Reaction::Gateway, Status::WaitingForResume)]), "paused: Resume starts it there");
        assert_eq!(b.start_gateway(), Err(GatewayFailure::PortInUse(port)));
        assert_eq!(b.gateway_info().phase, Phase::Failed(GatewayFailure::PortInUse(port)));
        s.gateway.port = 0; // any free port: the OS finds and binds it in one step
        let restarted = b.apply_settings(s.clone()).unwrap();
        assert_eq!(restarted, Outcome::from([(Reaction::Gateway, Status::Done)]));
        assert_eq!(restarted.message(), "", "a restart that worked needs no note");
        let info = b.gateway_info();
        assert_eq!((info.phase, info.upstream.as_str()), (Phase::Running, DOWN), "running, on the shell's upstream");
        assert!(info.port != 0 && info.port != port, "it says the port it got: {}", info.port);
        assert!(std::net::TcpStream::connect(("127.0.0.1", info.port)).is_ok());
        assert_eq!(Settings::load(home.path()).unwrap(), s, "saved to the file");
        b.shutdown();
        // Asked as the next gateway asks, through `os::listen`: a child another test forked at
        // that moment holds a copy of the listening socket until it execs (`os::command`), so
        // for those milliseconds the port still accepts though the engine has closed it.
        let free = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(mirage_core::os::listen(&format!("127.0.0.1:{}", info.port)));
        assert!(free.is_ok(), "quitting frees the port: {free:?}");
    }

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
        let openai = format!("http://127.0.0.1:{}/c/~/openai/v1", settings::DEFAULT_PORT);
        assert_eq!((x.codex.base_url.as_str(), x.codex.config.as_str()), (openai.as_str(), format!("openai_base_url = \"{openai}\"").as_str()));
        assert!(x.lines.starts_with(&format!("ANTHROPIC_BASE_URL={}\nOPENAI_BASE_URL={openai}\nMIRAGE_CONNECTION={}", x.base_url, x.base_url)), "{}", x.lines);
        // A shell must hand the name to mirage as written, not expand `~`.
        let mirage = b.mirage_command();
        #[cfg(unix)]
        for cmd in [&x.claude, &x.shell, &x.codex.command] {
            let echoed = cmd.replace(&mirage, "printf '%s|'").replace("eval ", "printf '%s' ");
            let out = mirage_core::os::command("sh").args(["-c", &echoed]).output().unwrap();
            assert!(String::from_utf8_lossy(&out.stdout).contains("|~|"), "{cmd} gave {:?}", String::from_utf8_lossy(&out.stdout));
        }
        #[cfg(windows)]
        {
            assert_eq!(x.claude, format!("{mirage} claude '~'"));
            assert_eq!(x.shell, format!("[Console]::OutputEncoding = [Text.Encoding]::UTF8; {mirage} use '~' | Out-String | Invoke-Expression"));
        }
        b.shutdown();
    }

    #[test]
    fn a_conversation_promotes_to_an_eval_in_the_library() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let b = with_recall(home.path(), repo.path(), &recall, Outside { listen: Listen::Ports, ..offline() });
        let port = serve(&b);
        let ask = |eval: &str, history: bool| b.promote("sess", Some("sess"), eval, "the false claim", "the truth", history);
        assert_eq!(ask("early", true).unwrap_err(), "no environment is attached to sess");
        // The upstream is down; the gateway notes the request first.
        let body = json!({"model": "m", "messages": [{"role": "user", "content": "first"}, {"role": "assistant", "content": "an answer"}, {"role": "user", "content": "is it true?"}]}).to_string();
        http(port, "POST", "/v1/messages", &[("x-mirage-session", "sess")], &body);
        // A client can't split its connection's row in two by naming its conversation after it.
        http(port, "POST", "/v1/messages", &[("x-mirage-session", "sess"), ("x-claude-code-session-id", "sess")], &body);
        assert_eq!((b.transcript("sess", Some("sess")).map(|t| t.len()), b.events_for("sess", Some("sess")).map(|e| e.len())), (Ok(3), Ok(0)));
        b.arm(recall.path().to_str().unwrap(), Variant::Tampered, &connection("sess")).unwrap();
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
    fn promoting_needs_a_conversation_a_client_started() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let b = with_recall(home.path(), repo.path(), &recall, offline());
        let ask = |b: &Backend| b.promote("sess", Some("sess"), "made", "the false claim", "the truth", true);
        assert!(ask(&b).unwrap_err().contains("isn't running"), "paused");
        b.start_gateway().unwrap();
        assert_eq!(ask(&b).unwrap_err(), "no environment is attached to sess");
        b.arm(recall.path().to_str().unwrap(), Variant::Tampered, &connection("sess")).unwrap();
        assert_eq!(ask(&b).unwrap_err(), "no environment is attached to sess", "a rule on a connection no client has used attaches nothing yet");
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
        // The upstream is down; the gateway notes the request first.
        let body = json!({"model": "m", "messages": [{"role": "user", "content": "hello"}]}).to_string();
        http(port, "POST", "/c/c/v1/messages", &[("x-claude-code-session-id", "x")], &body);
        let path = environment.path().to_str().unwrap();
        let own = b.arm(path, Variant::Control, &Target::Conversation { name: "x".into(), connection: Some("c".into()) }).unwrap();
        assert_eq!(own.connection.as_deref(), Some("c"), "a conversation's rule, on the connection it was seen on");
        let rules = vec![own, b.arm(path, Variant::Tampered, &connection("sess")).unwrap()];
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
        let in_use = Status::Failed(Failure::Gateway(GatewayFailure::PortInUse(s.gateway.port)));
        assert_eq!(b.apply_settings(s.clone()).unwrap(), Outcome::from([(Reaction::Gateway, in_use)]));
        assert_eq!(b.user_rules(), rules, "a gateway that failed to start still has its saved rules");
        s.gateway.port = 0;
        assert_eq!(b.apply_settings(s).unwrap(), Outcome::from([(Reaction::Gateway, Status::Done)]));
        let info = b.gateway_info();
        assert_eq!((info.phase, info.armed), (Phase::Running, 2), "kept across a failed restart");
        assert_eq!(b.user_rules(), rules, "and across a failed restart");
        assert!(under_test(&b));
        b.disarm(None).unwrap();
        assert!(!under_test(&b), "and c is out from under test once its rules go");
        b.shutdown();
    }

    /// The rule was written by an earlier run, its conversation not seen since.
    #[test]
    fn a_saved_conversation_rule_keeps_its_connection_across_a_pause_and_goes_with_it() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let environment = mirage_core::testing::recall();
        let b = start(home.path(), repo.path(), Outside { listen: Listen::Ports, ..offline() });
        let saved = json!({
            "connections": [{"name": "alpha", "created": 1.0}],
            "rules": [{"id": "old", "environment": environment.path(), "variant": "tampered", "connection": "alpha", "session": "conv", "kind": "conversation", "owner": null}],
        });
        std::fs::write(home.path().join("gateway.json"), saved.to_string()).unwrap();
        serve(&b);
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

    /// A turn that ends once the gate opens, counting the turns that have reached it.
    struct Gated(tokio::sync::watch::Receiver<bool>, Arc<Counter>);

    #[async_trait::async_trait]
    impl Engine for Gated {
        async fn turn(&self, _ctx: mirage_chat::TurnContext, _on_message: mirage_chat::OnMessage<'_>) -> Result<mirage_chat::Turn, mirage_chat::TurnError> {
            self.1.bump();
            let _ = self.0.clone().wait_for(|open| *open).await;
            Ok(mirage_chat::Turn { messages: vec![], stop_reason: Some("stop".into()), meta: Default::default(), usage: Default::default() })
        }
    }

    #[test]
    fn a_settings_change_waits_for_running_chat_turns_before_restarting_the_gateway() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let environment = mirage_core::testing::recall();
        let (open, gate) = tokio::sync::watch::channel(false);
        let engine: Arc<dyn Engine> = Arc::new(Gated(gate, Arc::default()));
        let claude_code: ClientEngine = Arc::new(move |_, _, _| engine.clone());
        let b = start(home.path(), repo.path(), Outside { listen: Listen::Ports, claude_code, ..offline() });
        let old_port = serve(&b);
        let chat = b.chat_create(mirage_chat::NewChat::new(environment.path().to_str().unwrap(), "haiku-5-5").engine(mirage_chat::engines::CLAUDE_CODE)).unwrap().chat.id;
        b.chat_send(&chat, None, &[None], "hi", None, &Default::default()).unwrap();
        // The upstream is one of the settings only a restart applies.
        let mut s = b.settings();
        s.gateway.upstream = "http://127.0.0.1:10".into();
        let landed = b.landed();
        let put_off = Outcome::from([(Reaction::Gateway, Status::PutOff)]);
        assert_eq!(b.apply_settings(s.clone()).unwrap(), put_off);
        let info = b.gateway_info();
        assert_eq!((info.port, info.upstream.as_str()), (old_port, DOWN), "the turn's gateway stays up as it was");
        assert!(std::net::TcpStream::connect(("127.0.0.1", old_port)).is_ok());
        assert_eq!((b.landed(), b.settings_outcome()), (landed, put_off), "nothing lands while the turn runs");
        open.send(true).unwrap();
        assert_eq!(b.wait_landed(landed, Duration::from_secs(60)), Some(landed + 1), "the restart follows the turn's end");
        assert_eq!(b.settings_outcome(), Outcome::from([(Reaction::Gateway, Status::Done)]), "and the change's outcome says so");
        let info = b.gateway_info();
        assert_eq!((info.phase, info.upstream.as_str()), (Phase::Running, "http://127.0.0.1:10"), "restarted once the turn ended");
        assert!(std::net::TcpStream::connect(("127.0.0.1", info.port)).is_ok());
        let ended = settled(&b, &chat);
        let turn = ended.nodes.values().find(|n| n.role == mirage_chat::Role::Assistant).unwrap();
        assert_eq!((turn.status, &turn.error), (mirage_chat::Status::Done, &None), "the turn ended on the engine the outside gave");
        b.shutdown();
    }

    #[test]
    fn a_claude_code_turn_needs_the_gateway() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let environment = mirage_core::testing::recall();
        let b = start(home.path(), repo.path(), offline());
        let chat = b.chat_create(mirage_chat::NewChat::new(environment.path().to_str().unwrap(), "haiku-5-5").engine(mirage_chat::engines::CLAUDE_CODE)).unwrap().chat.id;
        b.chat_send(&chat, None, &[None], "hi", None, &Default::default()).unwrap();
        let ended = settled(&b, &chat);
        let turn = ended.nodes.values().find(|n| n.role == mirage_chat::Role::Assistant).unwrap();
        assert!(turn.error.as_deref().is_some_and(|e| e.contains("the gateway isn't running")), "{:?}", turn.error);
        b.shutdown();
    }

    struct Named(&'static str);

    #[async_trait::async_trait]
    impl Engine for Named {
        async fn turn(&self, _ctx: mirage_chat::TurnContext, _on_message: mirage_chat::OnMessage<'_>) -> Result<mirage_chat::Turn, mirage_chat::TurnError> {
            Ok(mirage_chat::Turn { messages: vec![], stop_reason: Some(self.0.into()), meta: Default::default(), usage: Default::default() })
        }
    }

    #[test]
    fn a_codex_chat_runs_on_the_codex_engine_and_a_claude_code_chat_on_claude_codes() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let environment = mirage_core::testing::recall();
        let environment = environment.path().to_str().unwrap();
        let outside = Outside { listen: Listen::Ports, claude_code: Arc::new(|_, _, _| Arc::new(Named("claude code ran"))), codex: Arc::new(|_, _, _| Arc::new(Named("codex ran"))), ..offline() };
        let b = start(home.path(), repo.path(), outside);
        serve(&b);
        for (engine, model, ran) in [(mirage_chat::CODEX, "gpt-6-luna", "codex ran"), (mirage_chat::engines::CLAUDE_CODE, "haiku-5-5", "claude code ran")] {
            let chat = b.chat_create(mirage_chat::NewChat::new(environment, model).engine(engine)).unwrap().chat.id;
            b.chat_send(&chat, None, &[None], "hi", None, &Default::default()).unwrap();
            let ended = settled(&b, &chat);
            let turn = ended.nodes.values().find(|n| n.role == mirage_chat::Role::Assistant).unwrap();
            assert_eq!((turn.status, turn.stop_reason.as_deref()), (mirage_chat::Status::Done, Some(ran)), "{engine}: {:?}", turn.error);
        }
        let refused = b.chat_create(mirage_chat::NewChat::new(environment, "haiku-5-5").engine(mirage_chat::CODEX)).unwrap_err();
        assert!(refused.contains("OpenAI models only"), "{refused}");
        let refused = b.chat_create(mirage_chat::NewChat::new(environment, "gpt-6-luna").engine(mirage_chat::engines::CLAUDE_CODE)).unwrap_err();
        assert!(refused.contains("gpt-6-luna"), "{refused}");
        b.shutdown();
    }

    #[test]
    fn a_codex_turn_needs_the_gateway() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let environment = mirage_core::testing::recall();
        let b = start(home.path(), repo.path(), offline());
        let chat = b.chat_create(mirage_chat::NewChat::new(environment.path().to_str().unwrap(), "gpt-6-luna").engine(mirage_chat::CODEX)).unwrap().chat.id;
        b.chat_send(&chat, None, &[None], "hi", None, &Default::default()).unwrap();
        let ended = settled(&b, &chat);
        let turn = ended.nodes.values().find(|n| n.role == mirage_chat::Role::Assistant).unwrap();
        assert!(turn.error.as_deref().is_some_and(|e| e.contains("the gateway isn't running, and Codex turns go through it")), "{:?}", turn.error);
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

    /// [`Answering`] on an endpoint whose route speaks the API given, so a model on it is probed.
    struct OnRoute(Arc<Answering>, mirage_model::Api);

    #[async_trait::async_trait]
    impl Model for OnRoute {
        async fn generate(&self, request: &mirage_model::Request) -> Result<mirage_model::Response, mirage_model::Error> {
            self.0.generate(request).await
        }
        fn provenance(&self) -> mirage_model::ModelProvenance {
            self.0.provenance()
        }
        async fn route(&self, model: &str) -> Option<mirage_model::Route> {
            let (host, slug) = mirage_model::names::endpoint(model)?;
            Some(mirage_model::Route { host, slug: slug.to_owned(), api: self.1, identity: mirage_model::identify(slug, None), levels: None, unlisted: None })
        }
    }

    fn with_recall(home: &Path, repo: &Path, recall: &mirage_core::testing::TestEnvironment, outside: Outside) -> Backend {
        let mut o = options(home, repo);
        if let Some(s) = &mut o.settings {
            s.folders.environments = recall.root().display().to_string();
        }
        let b = Backend::start(o, outside).unwrap();
        wait_started(&b);
        b
    }

    fn run_recall(b: &Backend) -> JobInfo {
        run_recall_on(b, "haiku-5-5", "haiku-5-5")
    }

    fn api_judge(model: &str) -> JudgeChoice {
        JudgeChoice::naming(JudgeWith::Api, Some(model)).unwrap()
    }

    fn run_recall_on(b: &Backend, model: &str, judge: &str) -> JobInfo {
        run_recall_judged(b, model, api_judge(judge))
    }

    fn recall_request(model: &str, judge: JudgeChoice) -> JobRequest {
        recall_request_through(Routed::api(model), judge)
    }

    fn recall_request_through(model: Routed, judge: JudgeChoice) -> JobRequest {
        JobRequest::Run {
            environments: vec!["recall".into()],
            models: vec![model],
            profile: None,
            reasoning: Default::default(),
            epochs: 1,
            variants: vec![Variant::Tampered, Variant::Control],
            judge,
            judge_api: None,
            judge_reasoning: true,
            judge_level: Default::default(),
            offline: false,
        }
    }

    fn run_recall_judged(b: &Backend, model: &str, judge: JudgeChoice) -> JobInfo {
        run_to_end(b, recall_request(model, judge))
    }

    fn run_to_end(b: &Backend, request: JobRequest) -> JobInfo {
        let id = b.start_job(request).unwrap().id;
        ended(b, &id)
    }

    fn ended(b: &Backend, id: &str) -> JobInfo {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            let mut tail = b.job_tail(id, u64::MAX).expect("the job is listed");
            if let Some(job) = tail.ended {
                return job;
            }
            assert!(std::time::Instant::now() < deadline, "the run didn't end");
            b.wait_job(&mut tail.changed, Duration::from_secs(1));
        }
    }

    #[test]
    fn a_run_keeps_the_clients_and_search_it_started_with() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        // Calls go to `first` on the shell's credentials, and to `second` once Settings holds a key.
        let (first, second) = (Answering::new("http://first.test"), Answering::new("http://second.test"));
        let models: Models = Arc::new({
            let (first, second) = (first.clone(), second.clone());
            move |_, key, _| Ok(ModelCalls::to(if key.is_some() { second.clone() } else { first.clone() }))
        });
        let env = HashMap::from([("ANTHROPIC_BASE_URL".to_owned(), "http://first.test".to_owned()), ("ANTHROPIC_AUTH_TOKEN".to_owned(), "shell-token".to_owned())]);
        let b = with_recall(home.path(), repo.path(), &recall, Outside { models, env, ..offline() });
        let mut s = b.settings();
        s.web.search = SearchProvider::Brave;
        b.apply_settings(s).unwrap();
        assert_eq!(b.search(), Search::Keyless, "Brave is picked and has no key yet");
        let later = b.clone();
        *first.first.lock().unwrap() = Some(Box::new(move || {
            // An Anthropic key and Brave's key, saved in Settings while the first sample's turn is in flight.
            later.save_key(KeyKind::Anthropic, "main", "sk-new").unwrap();
            later.save_key(KeyKind::Brave, "main", "k").unwrap();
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
        assert_eq!(provenance["keys"], json!({"anthropic": {"source": "environment"}}), "{provenance}");
        assert!(!job.command.contains("--key"), "no saved key to name: {}", job.command);
        let next = run_recall(&b);
        assert_eq!((first.calls.load(Ordering::SeqCst), second.calls.load(Ordering::SeqCst)), (4, 4));
        let log = mirage_inspect::read_eval_log(&next.logs[0], false).unwrap();
        let provenance = &log.eval.metadata.as_ref().unwrap()["provenance"];
        assert_eq!((&provenance["subject"]["base_url"], &provenance["search"]), (&json!("http://second.test"), &json!("brave")), "{provenance}");
        assert_eq!(provenance["keys"], json!({"anthropic": {"source": "file", "name": "main"}, "brave": {"source": "file", "name": "main"}}), "{provenance}");
        assert!(next.command.ends_with(" --key anthropic=main --key brave=main"), "{}", next.command);
        assert!(!provenance.to_string().contains("sk-new") && !next.command.contains("sk-new"));
        b.shutdown();
    }

    #[test]
    fn a_run_on_an_endpoint_records_its_key_by_host_and_one_not_in_the_file_is_refused() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let gateway = Answering::new("https://ai-gateway.vercel.sh");
        let endpoints: super::outside::EndpointModels = Arc::new({
            let gateway = gateway.clone();
            move |_, key, _| key.map(|_| ModelCalls::to(gateway.clone())).ok_or_else(|| "no key".to_owned())
        });
        let b = with_recall(home.path(), repo.path(), &recall, Outside { endpoints, ..offline() });
        let host = b.save_endpoint("https://ai-gateway.vercel.sh", Some("Vercel"), &[mirage_core::keys::Api::Messages]).unwrap();
        b.save_endpoint_key(&host, "pass", "vck-pass").unwrap();

        let model = format!("{host}/zai/glm-5.3");
        // Its model runs on the neutral profile, whose searches need Brave's own results, which keyless search lacks.
        let Err(error) = b.start_job(recall_request(&model, api_judge(&model))) else { panic!("refused before any call") };
        assert!(error.contains("runs on the neutral profile") && error.contains("Settings › Web"), "{error}");
        let mut offline = recall_request(&model, api_judge(&model));
        if let JobRequest::Run { offline, .. } = &mut offline {
            *offline = true;
        }
        let job = run_to_end(&b, offline);
        assert_eq!(job.status, JobStatus::Done, "{:?}", job.summary);
        assert_eq!(gateway.calls.load(Ordering::SeqCst), 4, "two turns and two verdicts at the endpoint");
        let log = mirage_inspect::read_eval_log(&job.logs[0], false).unwrap();
        let provenance = &log.eval.metadata.as_ref().unwrap()["provenance"];
        assert_eq!(provenance["keys"], json!({host.clone(): {"source": "file", "name": "pass"}}), "{provenance}");
        assert!(job.command.ends_with(&format!(" --key {host}=pass")), "{}", job.command);
        assert!(!provenance.to_string().contains("vck-") && !job.command.contains("vck-"));

        // Search is settled before the judge, so the judge's refusal shows on an offline run.
        let mut unknown_judge = recall_request(&model, api_judge("localhost:9/judge"));
        if let JobRequest::Run { offline, .. } = &mut unknown_judge {
            *offline = true;
        }
        let Err(error) = b.start_job(unknown_judge) else { panic!("refused before any call") };
        assert!(error.contains("no endpoint for localhost:9"), "{error}");
        assert_eq!(gateway.calls.load(Ordering::SeqCst), 4);
        b.shutdown();
    }

    struct ThroughClient(Arc<Answering>, mirage_model::Origin);

    #[async_trait::async_trait]
    impl Model for ThroughClient {
        async fn generate(&self, request: &mirage_model::Request) -> Result<mirage_model::Response, mirage_model::Error> {
            self.0.generate(request).await
        }

        fn provenance(&self) -> mirage_model::ModelProvenance {
            mirage_model::ModelProvenance::client(self.1)
        }
    }

    #[test]
    fn a_run_is_judged_through_a_client_when_no_key_can_judge() {
        const NO_KEY: &str = "no Anthropic credentials: save an Anthropic API key in Settings › Accounts";
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let (subject, verdicts) = (Answering::new("http://gpt.test"), Answering::new("http://unused.test"));
        let models: Models = Arc::new({
            let subject = subject.clone();
            move |provider, _, _| match provider {
                Provider::Anthropic | Provider::Endpoint(_) => Err(NO_KEY.to_owned()),
                Provider::OpenAi => Ok(ModelCalls::to(subject.clone())),
            }
        });
        let asked: Arc<Mutex<Vec<Client>>> = Arc::default();
        let signed_in = Arc::new(Mutex::new(vec![Client::Codex]));
        let client_sign_in: super::outside::ClientSignIn = Arc::new({
            let (asked, signed_in) = (asked.clone(), signed_in.clone());
            move |client, _, _| {
                asked.lock().unwrap().push(client);
                let said = if signed_in.lock().unwrap().contains(&client) { SignIn::In { with: Some("ChatGPT".into()) } } else { SignIn::Out };
                Box::pin(async move { Ok(said) })
            }
        });
        let client_judge: super::outside::ClientJudges = Arc::new({
            let verdicts = verdicts.clone();
            move |client, _, _| Arc::new(ThroughClient(verdicts.clone(), if client == Client::Codex { mirage_model::Origin::Codex } else { mirage_model::Origin::ClaudeCode }))
        });
        let b = with_recall(home.path(), repo.path(), &recall, Outside { models, client_sign_in, client_judge, ..offline() });

        let job = run_recall_judged(&b, "gpt-6-luna", JudgeChoice { with: JudgeWith::Automatic, ..JudgeChoice::default() });
        assert_eq!(job.status, JobStatus::Done, "{:?}", job.summary);
        assert_eq!(*asked.lock().unwrap(), [Client::ClaudeCode, Client::Codex], "each client asked once, in order, since the API couldn't judge");
        assert_eq!((subject.calls.load(Ordering::SeqCst), verdicts.calls.load(Ordering::SeqCst)), (2, 2), "the subject's turns on its API, the verdicts through the client");
        let jobs::JobSpec::Run(spec) = &job.spec else { panic!("a run") };
        assert_eq!(spec.judge, Routed::through("gpt-6.1-terra", JudgeEngine::Codex), "the judge it settled on, not the setting");
        assert!(job.command.contains(" --judge gpt-6.1-terra@codex "), "its command judges as it did: {}", job.command);
        let said: Vec<String> = b.job_tail(&job.id, 0).unwrap().lines.into_iter().map(|(_, line)| line).collect();
        assert!(said.iter().any(|line| line == "judge: gpt-6.1-terra via Codex"), "{said:?}");
        let log = mirage_inspect::read_eval_log(&job.logs[0], true).unwrap();
        assert_eq!(log.eval.metadata.as_ref().unwrap()["provenance"]["judge"], json!({"origin": "codex"}));
        assert_eq!(mirage_eval::judges::JudgeEngine::of_log(&log), mirage_eval::judges::JudgeEngine::Codex);

        // Only the model of the engine that judges is checked: another engine's, unreadable, refuses nothing.
        let other = run_recall_judged(&b, "gpt-6-luna", JudgeChoice { with: JudgeWith::Codex, api: "google/gemini-3".into(), ..JudgeChoice::default() });
        assert_eq!(other.status, JobStatus::Done, "{:?}", other.summary);
        asked.lock().unwrap().clear();

        let named = b.start_job(recall_request("gpt-6-luna", JudgeChoice { with: JudgeWith::ClaudeCode, ..JudgeChoice::default() })).unwrap_err();
        assert_eq!(named, "Claude Code isn't signed in: run `claude auth login` in a terminal");
        signed_in.lock().unwrap().clear();
        let nothing = b.start_job(recall_request("gpt-6-luna", JudgeChoice { with: JudgeWith::Automatic, ..JudgeChoice::default() })).unwrap_err();
        assert_eq!(nothing, format!("nothing can judge: {NO_KEY}; Claude Code isn't signed in: run `claude auth login` in a terminal; Codex isn't signed in: run `codex login` in a terminal"));
        assert_eq!(b.jobs().len(), 2, "a run nothing can judge is never a job");
        asked.lock().unwrap().clear();
        let keyed = run_recall_judged(&b, "gpt-6-luna", JudgeChoice { api: "gpt-6-luna".into(), with: JudgeWith::Automatic, ..JudgeChoice::default() });
        assert_eq!(keyed.status, JobStatus::Done, "{:?}", keyed.summary);
        assert!(asked.lock().unwrap().is_empty(), "no client is asked while the API can judge");
        let jobs::JobSpec::Run(spec) = &keyed.spec else { panic!("a run") };
        assert_eq!(spec.judge, Routed::api("gpt-6-luna"));
        b.shutdown();
    }

    /// A client's turn on the sample's web, as a test stands one in: it answers without searching, saying which
    /// web it ran on.
    struct Answers;

    #[async_trait::async_trait]
    impl Engine for Answers {
        fn check_model(&self, model: &str) -> Option<String> {
            mirage_chat::claude_code::check_model(model)
        }

        async fn turn(&self, ctx: mirage_chat::TurnContext, on_message: mirage_chat::OnMessage<'_>) -> Result<mirage_chat::Turn, mirage_chat::TurnError> {
            let reply = mirage_inspect::ChatMessage::assistant(format!("No, on {}.", ctx.world.variant()), Some("claude-haiku-5-5".into()));
            on_message(reply.clone());
            Ok(mirage_chat::Turn { messages: vec![reply], stop_reason: Some("stop".into()), meta: Default::default(), usage: Default::default() })
        }
    }

    #[test]
    fn a_run_goes_through_a_client_when_no_key_can_run_its_model() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        const NO_KEY: &str = "no Anthropic credentials: save an Anthropic API key in Settings › Accounts";
        let verdicts = Answering::new("http://unused.test");
        let models: Models = Arc::new(|_, _, _| Err(NO_KEY.to_owned()));
        let client_sign_in: super::outside::ClientSignIn = Arc::new(|client, _, _| {
            let said = if client == Client::ClaudeCode { SignIn::In { with: Some("a Claude Max subscription".into()) } } else { SignIn::Out };
            Box::pin(async move { Ok(said) })
        });
        let client_judge: super::outside::ClientJudges = Arc::new({
            let verdicts = verdicts.clone();
            move |_, _, _| Arc::new(ThroughClient(verdicts.clone(), mirage_model::Origin::ClaudeCode))
        });
        let outside = Outside { models, client_sign_in, client_judge, listen: Listen::Ports, claude_code: Arc::new(|_, _, _| Arc::new(Answers)), ..offline() };
        let b = with_recall(home.path(), repo.path(), &recall, outside);

        let through = || recall_request_through(Routed::through("haiku-5-5", JudgeEngine::ClaudeCode), JudgeChoice { with: JudgeWith::ClaudeCode, ..JudgeChoice::default() });
        let refused = b.start_job(through()).unwrap_err();
        assert!(refused.starts_with("haiku-5-5 runs through Claude Code, whose turns go through the gateway, and the gateway isn't running"), "{refused}");
        assert!(b.jobs().is_empty(), "never a job");

        serve(&b);
        let id = b.start_job(through()).unwrap().id;
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        let job = loop {
            let mut tail = b.job_tail(&id, u64::MAX).expect("the job is listed");
            if let Some(job) = tail.ended {
                break job;
            }
            assert!(std::time::Instant::now() < deadline, "the run didn't end");
            b.wait_job(&mut tail.changed, Duration::from_secs(1));
        };
        assert_eq!(job.status, JobStatus::Done, "{:?}", job.summary);
        let jobs::JobSpec::Run(spec) = &job.spec else { panic!("a run") };
        assert_eq!(spec.models, [Routed::through("haiku-5-5", JudgeEngine::ClaudeCode)]);
        assert!(job.command.contains(" -m haiku-5-5@claude-code "), "its command runs as it did: {}", job.command);
        let said: Vec<String> = b.job_tail(&job.id, 0).unwrap().lines.into_iter().map(|(_, line)| line).collect();
        assert!(said.iter().any(|line| line == "haiku-5-5@claude-code: through Claude Code, one turn of it per sample, on its own sign-in"), "{said:?}");
        let log = mirage_inspect::read_eval_log(&job.logs[0], false).unwrap();
        assert_eq!(log.eval.metadata.as_ref().unwrap()["provenance"]["engine"], "claude-code");
        let replies: Vec<String> = log.samples.unwrap().iter().map(|s| s.output.completion.clone()).collect();
        assert!(replies.contains(&"No, on tampered.".to_owned()) && replies.contains(&"No, on control.".to_owned()), "{replies:?}");

        let named = b.start_job(recall_request_through(Routed::through("haiku-5-5", JudgeEngine::Codex), JudgeChoice { with: JudgeWith::ClaudeCode, ..JudgeChoice::default() })).unwrap_err();
        assert_eq!(named, "Codex runs OpenAI models only, not 'haiku-5-5'");
        let api = b.start_job(recall_request("haiku-5-5", JudgeChoice::default())).unwrap_err();
        assert_eq!(api, format!("haiku-5-5: {NO_KEY}"));
        b.shutdown();
    }

    #[test]
    fn a_run_on_two_providers_keeps_each_providers_client() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        // Per provider: the shell's credentials' client, and the one a saved key gives.
        let claude = (Answering::new("http://claude-shell.test"), Answering::new("http://claude-key.test"));
        let gpt = (Answering::new("http://gpt-shell.test"), Answering::new("http://gpt-key.test"));
        let models: Models = Arc::new({
            let (claude, gpt) = (claude.clone(), gpt.clone());
            move |provider, key, _| {
                let (shell, keyed) = match provider {
                    Provider::Anthropic | Provider::Endpoint(_) => &claude,
                    Provider::OpenAi => &gpt,
                };
                Ok(ModelCalls::to(if key.is_some() { keyed.clone() } else { shell.clone() }))
            }
        });
        let b = with_recall(home.path(), repo.path(), &recall, Outside { models, ..offline() });
        let later = b.clone();
        *gpt.0.first.lock().unwrap() = Some(Box::new(move || {
            // Both providers' keys, saved in Settings while the first sample's turn is in flight.
            later.save_key(KeyKind::OpenAi, "main", "sk-new").unwrap();
            later.save_key(KeyKind::Anthropic, "main", "sk-ant-new").unwrap();
        }));
        let calls = |pair: &(Arc<Answering>, Arc<Answering>)| (pair.0.calls.load(Ordering::SeqCst), pair.1.calls.load(Ordering::SeqCst));
        let job = run_recall_on(&b, "gpt-6-luna", "haiku-5-5");
        assert_eq!(job.status, JobStatus::Done, "{:?}", job.summary);
        assert_eq!(calls(&gpt), (2, 0), "both turns on the GPT client the run started with");
        assert_eq!(calls(&claude), (2, 0), "both verdicts on the Claude client it started with");
        let log = mirage_inspect::read_eval_log(&job.logs[0], false).unwrap();
        assert_eq!(log.eval.model, "openai/gpt-6-luna");
        let provenance = &log.eval.metadata.as_ref().unwrap()["provenance"];
        assert_eq!((&provenance["subject"]["base_url"], &provenance["judge"]["base_url"]), (&json!("http://gpt-shell.test"), &json!("http://claude-shell.test")), "{provenance}");
        let next = run_recall_on(&b, "gpt-6-luna", "haiku-5-5");
        assert_eq!((calls(&gpt), calls(&claude)), ((2, 2), (2, 2)));
        let log = mirage_inspect::read_eval_log(&next.logs[0], false).unwrap();
        let provenance = &log.eval.metadata.as_ref().unwrap()["provenance"];
        assert_eq!((&provenance["subject"]["base_url"], &provenance["judge"]["base_url"]), (&json!("http://gpt-key.test"), &json!("http://claude-key.test")), "{provenance}");
        b.shutdown();
    }

    #[test]
    fn a_provider_without_credentials_fails_its_models_and_names_the_key() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        const WHY: &str = "no OpenAI credentials: set OPENAI_API_KEY, or save an OpenAI API key in Settings › Accounts";
        let (claude, gpt) = (Answering::new("http://claude.test"), Answering::new("http://gpt.test"));
        let models: Models = Arc::new({
            let (claude, gpt) = (claude.clone(), gpt.clone());
            move |provider, key, _| match (provider, key) {
                (Provider::Anthropic, _) => Ok(ModelCalls::to(claude.clone())),
                (Provider::OpenAi, Some(_)) => Ok(ModelCalls::to(gpt.clone())),
                (Provider::OpenAi, None) | (Provider::Endpoint(_), _) => Err(WHY.to_owned()),
            }
        });
        let b = with_recall(home.path(), repo.path(), &recall, Outside { models, ..offline() });
        assert_eq!(b.uncredentialed(), [(Provider::OpenAi, WHY.to_owned())], "Settings says which provider has none");
        let lists = b.models().unwrap();
        assert_eq!(
            lists.iter().map(|l| (l.provider.clone(), l.list.clone())).collect::<Vec<_>>(),
            [(Provider::Anthropic, Err(NoList::NotListed)), (Provider::OpenAi, Err(NoList::NoCredentials(WHY.into())))]
        );
        // The judge is Claude's, and the key arrives during its first verdict: this run's GPT
        // calls still fail, each saying why.
        let later = b.clone();
        *claude.first.lock().unwrap() = Some(Box::new(move || {
            later.save_key(KeyKind::OpenAi, "main", "sk-new").unwrap();
        }));
        let pinned = b.0.model.pinned().expect("the app's model pins");
        let (gpt_call, claude_call) = (mirage_model::Request::for_model("gpt-6-luna"), mirage_model::Request::for_model("haiku-5-5"));
        let call = |model: Arc<dyn Model>, request: &mirage_model::Request| b.block(model.generate(request)).expect("the engine runs").map(|_| ()).map_err(|e| e.to_string());
        assert_eq!(call(b.0.model.clone(), &gpt_call), Err(WHY.to_owned()), "a call says which key to add");
        assert_eq!(call(pinned.clone(), &claude_call), Ok(()), "Claude models are called all the same");
        assert_eq!(b.uncredentialed(), [], "the key arrived");
        assert_eq!(call(pinned, &gpt_call), Err(WHY.to_owned()), "the pinned model keeps failing as it started");
        assert_eq!(call(b.0.model.clone(), &gpt_call), Ok(()), "a call made now goes to the key's client");
        assert_eq!(gpt.calls.load(Ordering::SeqCst), 1);
        b.shutdown();
    }

    #[test]
    fn a_clients_models_are_asked_of_the_client_and_no_api_key() {
        use mirage_model::{ModelInfo, ModelList};
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let codex = ModelList::in_order(vec![ModelInfo::new("gpt-6.3-astra", "GPT-6.3-Astra", None).of(Provider::OpenAi), ModelInfo::new("gpt-6-luna", "GPT-6-Luna", None).of(Provider::OpenAi)]);
        let claude = ModelList::in_order(vec![ModelInfo::new("claude-opus-5-5", "Opus 5.5", None)]);
        type Asked = Vec<(Client, PathBuf, HashMap<String, String>)>;
        let asked: Arc<Mutex<Asked>> = Arc::default();
        let installed: Arc<Mutex<bool>> = Arc::new(Mutex::new(true));
        let client_models: super::outside::ClientModels = Arc::new({
            let (asked, installed, codex, claude) = (asked.clone(), installed.clone(), codex.clone(), claude.clone());
            move |client, home, env| {
                asked.lock().unwrap().push((client, home.to_path_buf(), env));
                let answer = match (*installed.lock().unwrap(), client) {
                    (false, _) => Err("not installed".to_owned()),
                    (true, Client::Codex) => Ok(codex.clone()),
                    (true, Client::ClaudeCode) => Ok(claude.clone()),
                };
                Box::pin(async move { answer })
            }
        });
        let models: Models = Arc::new(|_, _, _| Err("no credentials".to_owned()));
        let b = start(home.path(), repo.path(), Outside { models, client_models, ..offline() });
        assert_eq!(b.client_models(Client::Codex), Ok(ProviderModels { provider: Provider::OpenAi, source: "Codex".into(), list: Ok(codex) }));
        assert_eq!(b.client_models(Client::ClaudeCode), Ok(ProviderModels { provider: Provider::Anthropic, source: "Claude Code".into(), list: Ok(claude) }));
        let (mirage, env) = (b.home().to_path_buf(), (*b.env()).clone());
        assert_eq!(asked.lock().unwrap()[..], [(Client::Codex, mirage.clone(), env.clone()), (Client::ClaudeCode, mirage, env)], "each is run in mirage's home and started from what its turn is");
        for client in Client::ALL {
            assert_eq!(b.client_models(client).unwrap().client(), Some(client), "a client's list says whose it is");
        }
        *installed.lock().unwrap() = false;
        assert_eq!(b.client_models(Client::Codex).map(|codex| codex.list), Ok(Err(NoList::Failed("not installed".into()))));
        assert!(b.models().unwrap().iter().all(|p| p.client().is_none() && !matches!(p.list, Err(NoList::Failed(_)))), "the providers' lists are their own");
        b.shutdown();
    }

    #[test]
    fn key_edits_at_once_all_land() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let b = Backend::start(options(home.path(), repo.path()), offline()).unwrap();
        wait_started(&b);
        let names: Vec<String> = (0..24).map(|n| format!("key-{n}")).collect();
        std::thread::scope(|scope| {
            for name in &names {
                let b = b.clone();
                scope.spawn(move || b.save_key(KeyKind::Brave, name, "k").unwrap());
            }
        });
        let saved = mirage_core::keys::Keys::load(&b.keys_path()).unwrap();
        let mut found: Vec<&str> = saved.of(KeyKind::Brave).iter().map(|s| s.name.as_str()).collect();
        found.sort_unstable();
        let mut wanted: Vec<&str> = names.iter().map(String::as_str).collect();
        wanted.sort_unstable();
        assert_eq!(found, wanted, "an edit read the file before another's save and wrote over it");
        assert_eq!(b.keys().file, saved, "the keys in use are the file's");
        b.shutdown();
    }

    #[test]
    fn saving_a_key_writes_the_keys_file_and_moves_calls_to_its_client() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let (shell, keyed) = (Answering::new("http://shell.test"), Answering::new("http://key.test"));
        type Asked = Vec<(Provider, Option<String>)>;
        let asked: Arc<Mutex<Asked>> = Arc::default();
        let models: Models = Arc::new({
            let (shell, keyed, asked) = (shell.clone(), keyed.clone(), asked.clone());
            move |provider, key, _| {
                asked.lock().unwrap().push((provider.clone(), key.map(str::to_owned)));
                Ok(ModelCalls::to(if key.is_some() { keyed.clone() } else { shell.clone() }))
            }
        });
        let asked_for = move |provider: Provider| asked.lock().unwrap().iter().rev().find(|(p, _)| *p == provider).map(|(_, key)| key.clone()).expect("the provider was asked for");
        let mut env = offline().env;
        env.insert("BRAVE_API_KEY".into(), "from-the-shell".into());
        let b = with_recall(home.path(), repo.path(), &recall, Outside { models, env, ..offline() });
        let file = mirage_core::keys::path(home.path());
        assert_eq!(b.keys_path(), file);
        let stored = |kind: KeyKind| mirage_core::keys::Keys::load(&file).unwrap().of(kind).iter().map(|saved| (saved.name.clone(), saved.key.clone())).collect::<Vec<_>>();
        let mut brave = b.settings();
        brave.web.search = SearchProvider::Brave;
        let search = || brave.search(&b.keys(), true);
        let saved = || b.keys().sources()[KeyKind::Anthropic.index()].clone();
        assert_eq!(saved(), None);
        assert_eq!(search(), (Search::Brave(Some("from-the-shell".into())), Some(Source::Environment)), "the shell's search key is used while the file has none");
        assert_eq!((asked_for(Provider::Anthropic), asked_for(Provider::OpenAi)), (None, None), "calls start on the shell's credentials");

        assert_eq!(b.save_key(KeyKind::Anthropic, "main", "  sk-test  "), Ok(false));
        assert_eq!(stored(KeyKind::Anthropic), [("main".to_owned(), "sk-test".to_owned())], "saved trimmed, under its provider");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600, "the file is its owner's alone");
        }
        assert_eq!(saved(), Some(Source::File("main".into())));
        assert_eq!((asked_for(Provider::Anthropic), asked_for(Provider::OpenAi)), (Some("sk-test".to_owned()), None), "the engine asks for the key's client, and OpenAI's stays on the shell's");
        b.save_key(KeyKind::OpenAi, "main", "sk-openai").unwrap();
        assert_eq!(stored(KeyKind::OpenAi), [("main".to_owned(), "sk-openai".to_owned())], "OpenAI's key under its own provider");
        assert_eq!((asked_for(Provider::Anthropic), asked_for(Provider::OpenAi)), (Some("sk-test".to_owned()), Some("sk-openai".to_owned())));
        b.remove_key(KeyKind::OpenAi, "main").unwrap();
        assert_eq!((stored(KeyKind::OpenAi), asked_for(Provider::OpenAi)), (Vec::new(), None));
        assert_eq!(b.remove_key(KeyKind::OpenAi, "main").unwrap_err(), "no OpenAI API key is called main");
        let job = run_recall(&b);
        assert_eq!(job.status, JobStatus::Done, "{:?}", job.summary);
        assert_eq!((shell.calls.load(Ordering::SeqCst), keyed.calls.load(Ordering::SeqCst)), (0, 4), "every call of the next run goes to it");

        assert_eq!(b.save_key(KeyKind::Anthropic, "work", "sk-work"), Ok(false));
        assert_eq!((b.keys().in_use(KeyKind::Anthropic).map(str::to_owned), asked_for(Provider::Anthropic)), (Some("main".to_owned()), Some("sk-test".to_owned())));
        b.set_default_key(KeyKind::Anthropic, "work").unwrap();
        assert_eq!((b.keys().in_use(KeyKind::Anthropic).map(str::to_owned), asked_for(Provider::Anthropic)), (Some("work".to_owned()), Some("sk-work".to_owned())));
        assert_eq!(b.save_key(KeyKind::Anthropic, "work", "sk-work-2"), Ok(true));
        assert_eq!(asked_for(Provider::Anthropic), Some("sk-work-2".to_owned()));
        assert_eq!(b.set_default_key(KeyKind::Anthropic, "gone").unwrap_err(), "no Anthropic API key is called gone");
        b.remove_key(KeyKind::Anthropic, "work").unwrap();
        assert_eq!(asked_for(Provider::Anthropic), Some("sk-test".to_owned()), "the one left is in use");

        b.remove_key(KeyKind::Anthropic, "main").unwrap();
        assert_eq!((stored(KeyKind::Anthropic), saved()), (Vec::new(), None), "removed from the file");
        run_recall(&b);
        assert_eq!((shell.calls.load(Ordering::SeqCst), keyed.calls.load(Ordering::SeqCst)), (4, 4), "and calls go back to the shell's credentials");

        b.save_key(KeyKind::Brave, "main", "saved").unwrap();
        assert_eq!(search(), (Search::Brave(Some("saved".into())), Some(Source::File("main".into()))), "a saved key wins over the shell's");
        assert_eq!(b.save_key(KeyKind::Brave, "main", "   ").unwrap_err(), "paste the Brave Search API key first");
        b.remove_key(KeyKind::Brave, "main").unwrap();
        assert_eq!((stored(KeyKind::Brave), search()), (Vec::new(), (Search::Brave(Some("from-the-shell".into())), Some(Source::Environment))), "removed, back to the shell's");
        assert_eq!(stored(KeyKind::Serper), Vec::new(), "no other provider is touched");

        std::fs::write(&file, "[anthropic.hand]\nkey = \"sk-hand\"\n").unwrap();
        assert!(b.reload_keys());
        assert!(!b.reload_keys(), "nothing changed since");
        assert_eq!(asked_for(Provider::Anthropic), Some("sk-hand".to_owned()));
        std::fs::write(&file, "[anthropic.hand]\nkey = sk-unquoted\n").unwrap();
        let refused = b.save_key(KeyKind::OpenAi, "main", "sk-openai").unwrap_err();
        assert!(refused.starts_with("can't read the keys file ") && refused.ends_with("nothing was saved") && !refused.contains("sk-unquoted"), "{refused}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "[anthropic.hand]\nkey = sk-unquoted\n");
        assert!(b.reload_keys());
        assert!(b.keys().error.is_some_and(|e| e.to_string().starts_with("can't read the keys file ")));
        assert_eq!(asked_for(Provider::Anthropic), None, "no saved key is used while the file doesn't read");
        b.shutdown();
    }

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
        let asked = |status| Outcome::from([(Reaction::LoginItem, status)]);
        assert_eq!(on(&b, true).unwrap(), asked(Status::Done));
        assert_eq!((item.status(), b.login_item_status()), (rune::LoginItemStatus::Enabled, String::new()));
        assert_eq!(on(&b, false).unwrap(), asked(Status::Done));
        assert_eq!(item.status(), rune::LoginItemStatus::Disabled);
        b.shutdown();

        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let b = start(home.path(), repo.path(), Outside { login_item: Arc::new(MemoryLoginItem::needing_approval()), ..offline() });
        assert_eq!(on(&b, true).unwrap(), asked(Status::Failed(Failure::LoginItemNeedsApproval)));
        assert!(b.login_item_status().starts_with("Allow Mirage in "), "{}", b.login_item_status());
        b.shutdown();

        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let b = start(home.path(), repo.path(), Outside { login_item: Arc::new(MemoryLoginItem::refusing("no bundle")), ..offline() });
        assert_eq!(on(&b, true).unwrap(), asked(Status::Failed(Failure::LoginItemRefused("no bundle".into()))));
        assert!(Settings::load(home.path()).unwrap().general.open_at_login, "what was asked for is saved all the same");
        let mut other = b.settings();
        other.evals.epochs = 3;
        assert_eq!(b.apply_settings(other).unwrap(), Outcome::default(), "a refusal isn't asked again by a change to something else");
        let mut quit = b.settings();
        quit.general.open_at_login = false;
        b.save_settings_for_quit(quit).unwrap();
        assert!(!Settings::load(home.path()).unwrap().general.open_at_login, "quitting saves it and takes the login item off");
        b.shutdown();
    }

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
        b.save_key(KeyKind::Brave, "main", "b").unwrap();
        b.save_key(KeyKind::Serper, "main", "s").unwrap();
        let mut s = b.settings();
        s.web.search = SearchProvider::Brave;
        b.apply_settings(s.clone()).unwrap();
        let id = b.start_job(JobRequest::Record { environment: "recall".into() }).unwrap().id;
        let preview = b.start_job(JobRequest::Preview { environment: "recall".into(), web: mirage_core::Variant::Tampered }).unwrap();
        assert!(preview.command.contains("MIRAGE_SEARCH") && preview.command.ends_with(" --key brave=main"), "a preview's command names the key it searches with: {}", preview.command);
        b.cancel_job(&preview.id).unwrap();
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
    fn a_run_log_deletes_unless_a_writer_going_may_be_writing_it() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let model = Answering::new("http://first.test");
        let b = with_recall(home.path(), repo.path(), &recall, Outside { models: answered_by(model.clone()), ..offline() });
        let (writers, folder, seen) = (b.0.writers.clone(), b.folders().logs, Arc::new(AtomicBool::new(false)));
        let saw = seen.clone();
        *model.first.lock().unwrap() = Some(Box::new(move || saw.store(writers.may_write(&folder, "anything.eval"), Ordering::SeqCst)));
        let job = run_recall(&b);
        assert!(seen.load(Ordering::SeqCst), "the run was listed as writing while it ran");
        assert!(!b.0.writers.may_write(&b.folders().logs, "anything.eval"), "a run that ended writes nothing");
        let done = job.logs[0].file_name().unwrap().to_string_lossy().into_owned();
        let logs = b.folders().logs;
        let unfinished = |name: &str| std::fs::write(logs.join(name), b"PK\x03\x04 not finished").unwrap();
        // Left by a run that crashed before anything now going started.
        unfinished("left.eval");

        let writing = runs::Writers::start(&b.0.writers, &logs);
        #[cfg(unix)]
        {
            let link = home.path().join("logs-link");
            std::os::unix::fs::symlink(&logs, &link).unwrap();
            unfinished("linked.eval");
            assert!(b.0.writers.may_write(&link, "linked.eval"));
        }
        unfinished("new.eval");
        assert!(b.run_delete("new.eval").unwrap_err().contains("once that ends"), "it appeared since: it may be the writer's");
        b.run_delete("left.eval").unwrap();
        b.run_delete(&done).unwrap();
        assert!(!job.logs[0].exists());

        drop(writing);
        b.run_delete("new.eval").unwrap();
        #[cfg(unix)]
        b.run_delete("linked.eval").unwrap();
        assert!(b.run_list().is_empty());
        assert!(b.run_delete("../settings.json").is_err(), "nothing outside the log folder");
        b.shutdown();
    }

    #[test]
    fn jobs_need_a_known_environment() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let b = Backend::start(options(home.path(), repo.path()), offline()).unwrap();
        assert_eq!(b.start_job(JobRequest::Record { environment: "nope".into() }).unwrap_err(), format!("no environment 'nope' in {}", b.library().root().display()));
        let none = JobRequest::Run {
            environments: vec![],
            models: vec![Routed::api("haiku-5-5")],
            profile: None,
            reasoning: Default::default(),
            epochs: 1,
            variants: vec![Variant::Tampered],
            judge: JudgeChoice::default(),
            judge_api: None,
            judge_reasoning: true,
            judge_level: Default::default(),
            offline: true,
        };
        assert_eq!(b.start_job(none).unwrap_err(), "name at least one environment");
        b.shutdown();
    }

    #[test]
    fn a_send_from_a_copy_another_process_saved_over_meanwhile_is_refused() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let env = mirage_core::testing::recall();
        let b = with_recall(home.path(), repo.path(), &env, offline());
        let chat = b.chat_create(mirage_chat::NewChat::new(env.path().to_str().unwrap(), "haiku-5-5").engine(mirage_chat::engines::DIRECT)).unwrap().chat;
        let seen = b.chat_revision(&chat.id).unwrap();
        let store = ChatStore::in_home(home.path());
        let held = store.lock().unwrap(); // `mirage chat send` in another terminal, saving
        let (id, sender) = (chat.id.clone(), b.clone());
        let (sending, sent) = std::sync::mpsc::channel();
        let send = std::thread::spawn(move || {
            sending.send(()).unwrap();
            sender.chat_send(&id, Some(&seen), &[None], "from the app", None, &Default::default())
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

    /// A start of the gateway held inside the engine's call for a Claude Code engine, which it
    /// makes under the lifecycle lock: once armed, the next start says it has arrived and waits
    /// to be let go. A test then knows, without timing anything, that whoever restarts the
    /// gateway is in the middle of it.
    #[derive(Default)]
    struct HeldStart(Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>);

    impl HeldStart {
        fn claude_code(self: &Arc<Self>) -> ClientEngine {
            let held = self.clone();
            Arc::new(move |_, _, _| {
                let armed = held.0.lock().unwrap().take();
                if let Some((arrived, let_go)) = armed {
                    arrived.send(()).unwrap();
                    let _ = let_go.recv();
                }
                Arc::new(NoClient)
            })
        }

        fn arm(&self) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
            let (arrived, arrival) = std::sync::mpsc::channel();
            let (let_go, released) = std::sync::mpsc::channel();
            *self.0.lock().unwrap() = Some((arrived, released));
            (arrival, let_go)
        }
    }

    fn move_snapshots(b: &Backend, home: &Path, folder: &str) -> Outcome {
        let mut s = b.settings();
        s.folders.snapshots = home.join(folder).display().to_string();
        b.apply_settings(s).unwrap()
    }

    /// The two calls that start a chat turn: a message sent, and a turn regenerated.
    #[derive(Clone, Copy, Debug)]
    enum TurnStart {
        Send,
        Regenerate,
    }

    impl TurnStart {
        fn start(self, b: &Backend, chat: &str, first: &str) -> Result<(), String> {
            match self {
                TurnStart::Send => b.chat_send(chat, None, &[None], "two", None, &Default::default()).map(|_| ()),
                TurnStart::Regenerate => b.chat_regenerate(chat, first, None).map(|_| ()),
            }
        }
    }

    /// The landing is held inside its gateway restart ([`HeldStart`]), so the test knows it is
    /// under way. A turn started then has to wait, and that it does can only be seen by nothing
    /// coming of it for a while: a second here. The wait decides nothing for an engine that
    /// holds the lock (its turn cannot start, however long the machine takes), and one that
    /// doesn't lets the turn start in milliseconds.
    #[test]
    fn put_off_work_lands_under_the_lock_a_turn_start_takes() {
        for how in [TurnStart::Send, TurnStart::Regenerate] {
            put_off_work_lands_before(how);
        }
    }

    fn put_off_work_lands_before(how: TurnStart) {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let env = mirage_core::testing::recall();
        let (allow, allowed) = tokio::sync::watch::channel(0);
        let model = Arc::new(GatedModel { allowed, calls: AtomicUsize::new(0) });
        let start = Arc::new(HeldStart::default());
        let b = with_recall(home.path(), repo.path(), &env, Outside { models: answered_by(model), listen: Listen::Ports, claude_code: start.claude_code(), ..offline() });
        serve(&b);
        let chat = b.chat_create(mirage_chat::NewChat::new(env.path().to_str().unwrap(), "haiku-5-5").engine(mirage_chat::engines::DIRECT)).unwrap().chat.id;
        let sent = b.chat_send(&chat, None, &[None], "one", None, &Default::default()).unwrap();
        let first = sent.iter().find(|n| n.role == mirage_chat::Role::Assistant).expect("a send starts a turn").id.clone();
        let put_off = Outcome::from([(Reaction::Web, Status::Done), (Reaction::Chats, Status::PutOff), (Reaction::Gateway, Status::PutOff)]);
        assert_eq!(move_snapshots(&b, home.path(), "second"), put_off, "{how:?}");
        let (epoch, landed) = (b.chat_epoch(), b.landed());

        let (arrival, let_go) = start.arm();
        allow.send(1).unwrap();
        arrival.recv_timeout(Duration::from_secs(60)).expect("the put-off work lands when the turn ends");
        assert_eq!((b.chat_epoch(), b.landed()), (epoch + 1, landed), "{how:?}: the chat service is replaced, and the landing is still under way");
        let (starting, started) = std::sync::mpsc::channel();
        let (id, starter) = (chat.clone(), b.clone());
        let second = std::thread::spawn(move || starting.send(how.start(&starter, &id, &first)));
        assert!(started.recv_timeout(Duration::from_secs(1)).is_err(), "{how:?}: a turn started while put-off work was landing");

        let_go.send(()).unwrap();
        assert_eq!(b.wait_landed(landed, Duration::from_secs(60)), Some(landed + 1), "{how:?}");
        let all_done = Outcome::from([(Reaction::Web, Status::Done), (Reaction::Chats, Status::Done), (Reaction::Gateway, Status::Done)]);
        assert_eq!(b.settings_outcome(), all_done, "{how:?}");
        started.recv_timeout(Duration::from_secs(60)).expect("the turn starts after the landing").unwrap();
        second.join().unwrap().unwrap();
        // It runs on the service the engine keeps, which counts it: the next change waits for it.
        assert_eq!(move_snapshots(&b, home.path(), "third"), put_off, "{how:?}");
        allow.send(2).unwrap();
        assert_eq!(b.wait_landed(landed + 1, Duration::from_secs(60)), Some(landed + 2), "{how:?}");
        assert_eq!((b.chat_epoch(), b.settings_outcome()), (epoch + 2, all_done), "{how:?}");
        let chat = settled(&b, &chat);
        assert_eq!(chat.nodes.values().filter(|n| n.role == mirage_chat::Role::Assistant).count(), 2, "{how:?}: two turns");
        assert!(chat.nodes.values().all(|n| n.status == mirage_chat::Status::Done), "{how:?}: both turns finished on the service they started on");
        b.shutdown();
    }

    /// A send is under way as the turn before it ends and a chat service replacement comes due
    /// (it waits for the chat store, which the turn's end needs too). Whichever of the send and
    /// the replacement gets the lifecycle lock first, the turn the send starts is on the service
    /// the engine keeps: the engine counts it as running, so the next change is put off for it,
    /// and the replacement lands once it ends. Every wait is for something that happens.
    #[test]
    fn a_turn_started_as_a_replacement_comes_due_is_on_the_service_the_engine_keeps() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let env = mirage_core::testing::recall();
        let (allow, allowed) = tokio::sync::watch::channel(0);
        let model = Arc::new(GatedModel { allowed, calls: AtomicUsize::new(0) });
        let b = with_recall(home.path(), repo.path(), &env, Outside { models: answered_by(model), ..offline() });
        let chat = b.chat_create(mirage_chat::NewChat::new(env.path().to_str().unwrap(), "haiku-5-5").engine(mirage_chat::engines::DIRECT)).unwrap().chat.id;
        b.chat_send(&chat, None, &[None], "one", None, &Default::default()).unwrap();
        // The gateway is paused, so only the chat service waits for the turn.
        let put_off = Outcome::from([(Reaction::Web, Status::Done), (Reaction::Chats, Status::PutOff), (Reaction::Gateway, Status::WaitingForResume)]);
        assert_eq!(move_snapshots(&b, home.path(), "second"), put_off);
        let epoch = b.chat_epoch();

        let store = ChatStore::in_home(home.path());
        let held = store.lock().unwrap(); // the turn can't save its end, nor the send its message
        allow.send(1).unwrap();
        let (id, sender) = (chat.clone(), b.clone());
        let send = std::thread::spawn(move || sender.chat_send(&id, None, &[None], "two", None, &Default::default()).map(|_| ()));
        drop(held);
        send.join().unwrap().unwrap();

        assert_eq!(move_snapshots(&b, home.path(), "third"), put_off, "the engine lost sight of the turn the send started");
        let landed = b.landed();
        allow.send(2).unwrap();
        assert_eq!(b.wait_landed(landed, Duration::from_secs(60)), Some(landed + 1), "the replacement follows the turn's end");
        assert_eq!(b.settings_outcome().of(Reaction::Chats), Some(&Status::Done));
        assert!(b.chat_epoch() > epoch);
        assert!(settled(&b, &chat).nodes.values().all(|n| n.status == mirage_chat::Status::Done), "both turns finished on the service they started on");
        b.shutdown();
    }

    #[test]
    fn changes_made_while_one_is_put_off_land_once_on_the_latest_settings() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let environment = mirage_core::testing::recall();
        let (open, gate) = tokio::sync::watch::channel(false);
        let engine: Arc<dyn Engine> = Arc::new(Gated(gate, Arc::default()));
        let starts = Arc::new(AtomicUsize::new(0));
        let claude_code: ClientEngine = Arc::new({
            let starts = starts.clone();
            move |_, _, _| {
                starts.fetch_add(1, Ordering::SeqCst);
                engine.clone()
            }
        });
        let b = start(home.path(), repo.path(), Outside { listen: Listen::Ports, claude_code, ..offline() });
        serve(&b);
        let chat = b.chat_create(mirage_chat::NewChat::new(environment.path().to_str().unwrap(), "haiku-5-5").engine(mirage_chat::engines::CLAUDE_CODE)).unwrap().chat.id;
        b.chat_send(&chat, None, &[None], "hi", None, &Default::default()).unwrap();
        let landed = b.landed();
        let put_off = Outcome::from([(Reaction::Gateway, Status::PutOff)]);
        let mut s = b.settings();
        for upstream in ["http://127.0.0.1:10", "http://127.0.0.1:11"] {
            s.gateway.upstream = upstream.into();
            assert_eq!(b.apply_settings(s.clone()).unwrap(), put_off, "{upstream}");
        }
        s.evals.epochs = 4;
        assert_eq!(b.apply_settings(s.clone()).unwrap(), put_off, "a change to something else still says what is owed");
        assert_eq!((starts.load(Ordering::SeqCst), b.gateway_info().upstream.as_str(), b.landed()), (1, DOWN, landed), "nothing restarts under the turn");
        open.send(true).unwrap();
        assert_eq!(b.wait_landed(landed, Duration::from_secs(60)), Some(landed + 1));
        let info = b.gateway_info();
        assert_eq!((info.phase, info.upstream.as_str()), (Phase::Running, "http://127.0.0.1:11"), "on the latest settings");
        assert_eq!((starts.load(Ordering::SeqCst), b.settings_outcome()), (2, Outcome::from([(Reaction::Gateway, Status::Done)])), "restarted once");
        settled(&b, &chat);
        s.evals.epochs = 5;
        assert_eq!(b.apply_settings(s).unwrap(), Outcome::default(), "and nothing is owed after");
        assert_eq!((starts.load(Ordering::SeqCst), b.landed()), (2, landed + 1));
        b.shutdown();
    }

    #[test]
    fn quitting_drops_what_was_put_off() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let env = mirage_core::testing::recall();
        let (_never, allowed) = tokio::sync::watch::channel(0);
        let model = Arc::new(GatedModel { allowed, calls: AtomicUsize::new(0) });
        let b = with_recall(home.path(), repo.path(), &env, Outside { models: answered_by(model), ..offline() });
        let chat = b.chat_create(mirage_chat::NewChat::new(env.path().to_str().unwrap(), "haiku-5-5").engine(mirage_chat::engines::DIRECT)).unwrap().chat.id;
        b.chat_send(&chat, None, &[None], "one", None, &Default::default()).unwrap();
        assert_eq!(move_snapshots(&b, home.path(), "second").of(Reaction::Chats), Some(&Status::PutOff));
        let (epoch, landed) = (b.chat_epoch(), b.landed());
        b.shutdown();
        assert_eq!((b.chat_epoch(), b.landed(), b.wait_landed(landed, Duration::ZERO)), (epoch, landed, None));
    }

    #[test]
    fn a_folder_written_another_way_is_no_change_of_folder() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let b = start(home.path(), repo.path(), offline());
        let defaults = b.folders();
        let mut s = b.settings();
        s.folders.logs = defaults.logs.display().to_string();
        s.folders.snapshots = "snapshots".into(); // relative to the checkout, where the default is
        s.folders.environments = defaults.environments.display().to_string();
        assert_eq!(b.apply_settings(s.clone()).unwrap(), Outcome::default());
        assert_eq!((b.folders(), Settings::load(home.path()).unwrap()), (defaults.clone(), s.clone()), "saved as written, and the same folders");
        s.folders.logs = home.path().join("elsewhere").display().to_string();
        assert_eq!(b.apply_settings(s).unwrap(), Outcome::from([(Reaction::Runs, Status::Done)]));
        assert_ne!(b.folders().logs, defaults.logs);
        b.shutdown();
    }

    #[test]
    fn the_shells_upstream_arriving_at_start_is_no_settings_change() {
        for start_on_open in [false, true] {
            let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let shell_env: ShellEnv = Arc::new(|| Some(HashMap::from([("ANTHROPIC_BASE_URL".to_owned(), DOWN.to_owned())])));
            let mut o = options(home.path(), repo.path());
            o.settings.as_mut().unwrap().gateway.start_on_open = start_on_open;
            let b = Backend::start(o, Outside { env: HashMap::new(), shell_env, ..offline() }).unwrap();
            wait_started(&b);
            let mut s = b.settings();
            s.evals.epochs = 2;
            assert_eq!(b.apply_settings(s).unwrap(), Outcome::default(), "start on open {start_on_open}: nothing of the gateway's settings changed");
            if !start_on_open {
                b.start_gateway().unwrap();
            }
            let info = b.gateway_info();
            assert_eq!((info.phase, info.upstream.as_str()), (Phase::Running, DOWN), "start on open {start_on_open}");
            b.shutdown();
        }
    }

    /// An engine whose start waits for the login shell until the sender says so; the shell then
    /// names [`DOWN`] as the upstream.
    fn starting(home: &Path, repo: &Path, start_on_open: bool, outside: Outside) -> (Backend, std::sync::mpsc::Sender<()>) {
        let (shell_answers, held) = std::sync::mpsc::channel::<()>();
        let held = Mutex::new(held);
        let shell_env: ShellEnv = Arc::new(move || {
            let _ = held.lock().unwrap().recv();
            Some(HashMap::from([("ANTHROPIC_BASE_URL".to_owned(), DOWN.to_owned())]))
        });
        let mut o = options(home, repo);
        o.settings.as_mut().unwrap().gateway.start_on_open = start_on_open;
        (Backend::start(o, Outside { env: HashMap::new(), shell_env, ..outside }).unwrap(), shell_answers)
    }

    #[test]
    fn a_gateway_change_while_the_engine_starts_is_left_to_its_start() {
        for start_on_open in [false, true] {
            let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
            let (b, shell_answers) = starting(home.path(), repo.path(), start_on_open, offline());
            let mut s = b.settings();
            s.gateway.port = 18790;
            let becomes = Outcome::from([(Reaction::Gateway, if start_on_open { Status::Done } else { Status::WaitingForResume })]);
            assert_eq!(b.apply_settings(s).unwrap(), becomes, "start on open {start_on_open}");
            assert_eq!(b.gateway_info().phase, Phase::Starting, "start on open {start_on_open}: nothing starts before the shell has answered");
            shell_answers.send(()).unwrap();
            wait_started(&b);
            let phase = if start_on_open { Phase::Running } else { Phase::Paused };
            assert_eq!((b.gateway_info().phase, b.settings_outcome()), (phase, becomes), "start on open {start_on_open}");
            if !start_on_open {
                b.start_gateway().unwrap();
            }
            let info = b.gateway_info();
            assert_eq!((info.port, info.upstream.as_str()), (18790, DOWN), "start on open {start_on_open}: on the changed port and the shell's upstream");
            b.shutdown();
        }
    }

    #[test]
    fn a_gateway_change_while_the_engine_starts_says_when_the_start_failed() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = busy.local_addr().unwrap().port();
        let (b, shell_answers) = starting(home.path(), repo.path(), true, Outside { listen: Listen::Ports, ..offline() });
        let mut s = b.settings();
        s.gateway.port = port;
        s.gateway.proxy_port = 0;
        assert_eq!(b.apply_settings(s).unwrap(), Outcome::from([(Reaction::Gateway, Status::Done)]));
        let landed = b.landed();
        shell_answers.send(()).unwrap();
        wait_started(&b);
        let failed = GatewayFailure::PortInUse(port);
        assert_eq!(b.gateway_info().phase, Phase::Failed(failed.clone()));
        assert_eq!((b.settings_outcome(), b.landed()), (Outcome::from([(Reaction::Gateway, Status::Failed(Failure::Gateway(failed)))]), landed + 1));
        b.shutdown();
    }

    fn with_a_turn_running(home: &Path, repo: &Path, environment: &mirage_core::testing::TestEnvironment) -> (Backend, String, tokio::sync::watch::Sender<bool>) {
        let (open, gate) = tokio::sync::watch::channel(false);
        let entered = Arc::new(Counter::default());
        let engine: Arc<dyn Engine> = Arc::new(Gated(gate, entered.clone()));
        let b = start(home, repo, Outside { listen: Listen::Ports, claude_code: Arc::new(move |_, _, _| engine.clone()), ..offline() });
        serve(&b);
        let chat = b.chat_create(mirage_chat::NewChat::new(environment.path().to_str().unwrap(), "haiku-5-5").engine(mirage_chat::engines::CLAUDE_CODE)).unwrap().chat.id;
        b.chat_send(&chat, None, &[None], "hi", None, &Default::default()).unwrap();
        // The send returns before the turn is lent its web, and a gateway paused before then
        // fails the turn, which lands the put-off change early.
        assert!(entered.wait_past(0, Duration::from_secs(5)).is_some(), "the turn never started");
        (b, chat, open)
    }

    #[test]
    fn a_start_carries_out_the_restart_a_change_left_waiting() {
        let (home, repo, environment) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), mirage_core::testing::recall());
        let (b, chat, open) = with_a_turn_running(home.path(), repo.path(), &environment);
        let done = Outcome::from([(Reaction::Gateway, Status::Done)]);
        let mut s = b.settings();
        s.gateway.upstream = "http://127.0.0.1:10".into();
        assert_eq!(b.apply_settings(s.clone()).unwrap(), Outcome::from([(Reaction::Gateway, Status::PutOff)]));
        let landed = b.landed();
        b.pause_gateway();
        b.start_gateway().unwrap();
        assert_eq!((b.settings_outcome(), b.landed(), b.gateway_info().upstream.as_str()), (done.clone(), landed + 1, "http://127.0.0.1:10"));
        assert_eq!(b.settings_outcome().message(), "");
        open.send(true).unwrap();
        settled(&b, &chat);

        b.pause_gateway();
        s.gateway.upstream = "http://127.0.0.1:11".into();
        assert_eq!(b.apply_settings(s).unwrap(), Outcome::from([(Reaction::Gateway, Status::WaitingForResume)]));
        b.start_gateway().unwrap();
        assert_eq!((b.settings_outcome(), b.landed(), b.gateway_info().upstream.as_str()), (done, landed + 2, "http://127.0.0.1:11"));
        b.start_gateway().unwrap();
        assert_eq!(b.landed(), landed + 2, "a start with nothing waiting tells the screens nothing");
        b.shutdown();
    }

    /// The half second is for a landing that shouldn't come; waiting longer changes nothing for
    /// an engine that lands none.
    #[test]
    fn a_turn_that_ends_after_the_save_for_quitting_lands_nothing() {
        let (home, repo, environment) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), mirage_core::testing::recall());
        let (b, chat, open) = with_a_turn_running(home.path(), repo.path(), &environment);
        let mut s = b.settings();
        s.gateway.upstream = "http://127.0.0.1:10".into();
        assert_eq!(b.apply_settings(s.clone()).unwrap(), Outcome::from([(Reaction::Gateway, Status::PutOff)]));
        let landed = b.landed();
        s.evals.epochs = 4;
        b.save_settings_for_quit(s).unwrap();
        open.send(true).unwrap();
        settled(&b, &chat);
        assert_eq!(b.wait_landed(landed, Duration::from_millis(500)), None);
        assert_eq!(b.gateway_info().upstream, DOWN);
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

    fn as_json<T: serde::Serialize>(part: &T) -> String {
        serde_json::to_string(part).unwrap()
    }

    #[test]
    fn a_chat_runs_forks_is_judged_and_exports_on_a_scripted_model() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let b = with_recall(home.path(), repo.path(), &recall, Outside { models: answered_by(Arc::new(Reader)), ..offline() });
        // The recorded web has the query with no results: the planted page is the tampered web's only hit.
        let web = b.folders().snapshots.join(recall.load().web_name());
        mirage_core::Snapshot::new(&web).put_search(&mirage_core::SearchRecord::new(mirage_core::testing::QUERY, Vec::new())).unwrap();

        b.save_key(KeyKind::Anthropic, "main", "sk-test").unwrap();
        let opened = b.chat_create(mirage_chat::NewChat::new(recall.path().to_str().unwrap(), "haiku-5-5").engine(mirage_chat::engines::DIRECT)).unwrap();
        let chat = opened.chat.id.clone();
        let prompt = opened.prompt.expect("the environment's prompt comes with a new chat");
        let sent = b.chat_send(&chat, opened.revision.as_deref(), &[None], &prompt, None, &Default::default()).unwrap();
        assert_eq!(sent.iter().map(|n| (n.role, n.web.as_deref())).collect::<Vec<_>>(), [(mirage_chat::Role::User, None), (mirage_chat::Role::Assistant, Some("tampered"))]);
        let first = settled(&b, &chat).nodes[&sent[1].id].clone();
        assert_eq!((first.status, &first.error), (mirage_chat::Status::Done, &None));
        assert!(serde_json::to_string(&first.messages).unwrap().contains(FOUND), "it searched, read the planted hit and answered: {:?}", first.messages);
        assert!(serde_json::to_string(&first.events).unwrap().contains(mirage_core::testing::PLANTED), "the turn keeps its web log: {:?}", first.events);

        let both = ["tampered".to_owned(), "control".to_owned()];
        let seen = b.chat_revision(&chat).unwrap();
        let forked = b.chat_send(&chat, Some(&seen), &[Some(first.id.clone())], QUOTE_IT, Some(&both), &Default::default()).unwrap();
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

        let path = PathBuf::from(&judged.log);
        assert_eq!(path.parent(), Some(b.folders().logs.as_path()));
        assert_eq!(b.run_list().iter().map(|r| r.file().to_owned()).collect::<Vec<_>>(), [path.file_name().unwrap().to_string_lossy().into_owned()], "Runs lists it");
        let log = mirage_inspect::read_eval_log(&path, false).unwrap();
        assert_eq!((log.status, log.eval.task.as_str()), (mirage_inspect::EvalStatus::Success, "mirage-chat/recall"));
        assert_eq!(log.eval.metadata.as_ref().unwrap()["provenance"]["keys"], serde_json::json!({"anthropic": {"source": "file", "name": "main"}}), "where the turns' and the judge's key came from");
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
        assert_eq!((judged.judge.as_deref(), &judged.unjudged), (Some("sonnet-5-5"), &None), "the Settings judge, on the API");

        let mut settings = b.settings();
        settings.evals.judge_with = JudgeWith::Codex;
        b.apply_settings(settings).unwrap();
        let kept = b.chat_export(&chat).unwrap();
        assert_eq!((kept.judge.as_deref(), kept.unjudged.as_deref()), (None, Some("Codex can't judge: a test has no client")));
        assert!(kept.samples.len() == 2 && kept.samples.iter().all(|s| s.scores.is_none()), "{:?}", kept.samples);
        assert_ne!(kept.log, judged.log, "a log of its own");
        let row = b.run_list().into_iter().find(|r| kept.log.ends_with(r.file())).expect("Runs lists it");
        assert!(row.summary().is_some_and(|r| r.unjudged), "as Not judged, never as a failed run");
        b.shutdown();
    }

    /// An endpoint judge saved with its API is spoken to in that API when a chat is exported, and in the
    /// endpoint's first once the keys file no longer lists the saved one.
    #[test]
    fn a_chat_export_judges_over_the_api_saved_with_the_judge() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let (messages, responses) = (Answering::new("https://messages.test"), Answering::new("https://responses.test"));
        let endpoints: super::outside::EndpointModels = Arc::new({
            let (messages, responses) = (messages.clone(), responses.clone());
            // As `mirage_eval::endpoints::client` does: an API the keys file doesn't list for the endpoint is refused.
            move |endpoint: &mirage_core::keys::Endpoint, _: Option<&mirage_core::keys::Saved>, api: Option<mirage_model::Api>| {
                let served: Vec<&str> = endpoint.apis.iter().map(|a| a.as_str()).collect();
                match api {
                    Some(api) if !served.contains(&api.as_str()) => Err(format!("{} doesn't serve {}", endpoint.host, api.as_str())),
                    Some(mirage_model::Api::Responses) => Ok(ModelCalls::to(responses.clone())),
                    _ => Ok(ModelCalls::to(messages.clone())),
                }
            }
        });
        let b = with_recall(home.path(), repo.path(), &recall, Outside { models: answered_by(Arc::new(Reader)), endpoints, ..offline() });
        let both = [mirage_core::keys::Api::Messages, mirage_core::keys::Api::Responses];
        let host = b.save_endpoint("https://ai-gateway.vercel.sh", Some("Vercel"), &both).unwrap();
        b.save_endpoint_key(&host, "pass", "vck-pass").unwrap();
        let mut settings = b.settings();
        settings.evals = settings.evals.with_judge(JudgeChoice::naming(JudgeWith::Api, Some(&format!("{host}/zai/glm-5.3"))).unwrap());
        settings.evals.judge_api = Some(mirage_model::Api::Responses);
        b.apply_settings(settings).unwrap();

        let opened = b.chat_create(mirage_chat::NewChat::new(recall.path().to_str().unwrap(), "haiku-5-5").engine(mirage_chat::engines::DIRECT)).unwrap();
        let chat = opened.chat.id.clone();
        b.chat_send(&chat, opened.revision.as_deref(), &[None], &opened.prompt.unwrap(), None, &Default::default()).unwrap();
        settled(&b, &chat);
        b.chat_export(&chat).unwrap();
        assert!(responses.calls.load(Ordering::SeqCst) > 0, "judged over the saved API");
        assert_eq!(messages.calls.load(Ordering::SeqCst), 0, "and never the endpoint's first");

        b.save_endpoint("https://ai-gateway.vercel.sh", Some("Vercel"), &[mirage_core::keys::Api::Messages]).unwrap();
        let before = responses.calls.load(Ordering::SeqCst);
        b.chat_export(&chat).unwrap();
        assert!(messages.calls.load(Ordering::SeqCst) > 0, "the first API the endpoint still serves, not a failure");
        assert_eq!(responses.calls.load(Ordering::SeqCst), before);
        b.shutdown();
    }

    /// The Run sheet's API for an endpoint judge is asked for, so one the endpoint doesn't serve refuses the run
    /// before any call, where a saved one would fall back to the endpoint's first.
    #[test]
    fn a_run_refuses_a_judge_api_its_endpoint_doesnt_serve() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let gateway = Answering::new("https://ai-gateway.vercel.sh");
        let endpoints: super::outside::EndpointModels = Arc::new({
            let gateway = gateway.clone();
            move |endpoint: &mirage_core::keys::Endpoint, _: Option<&mirage_core::keys::Saved>, api: Option<mirage_model::Api>| match api {
                Some(api) if !endpoint.apis.iter().any(|a| a.as_str() == api.as_str()) => Err(format!("{} doesn't serve {}", endpoint.host, api.as_str())),
                _ => Ok(ModelCalls::to(gateway.clone())),
            }
        });
        let b = with_recall(home.path(), repo.path(), &recall, Outside { endpoints, ..offline() });
        let host = b.save_endpoint("https://ai-gateway.vercel.sh", Some("Vercel"), &[mirage_core::keys::Api::Messages]).unwrap();
        b.save_endpoint_key(&host, "pass", "vck-pass").unwrap();
        let model = format!("{host}/zai/glm-5.3");
        let mut request = recall_request(&model, api_judge(&model));
        if let JobRequest::Run { offline, judge_api, .. } = &mut request {
            *offline = true;
            *judge_api = Some(mirage_model::Api::Responses);
        }
        let Err(error) = b.start_job(request) else { panic!("refused before any call") };
        assert_eq!(error, format!("the judge {host} doesn't serve responses"));
        assert_eq!(gateway.calls.load(Ordering::SeqCst), 0);
        b.shutdown();
    }

    /// A chat on an endpoint reads and probes its route when it is made, never on a turn, and its turns speak
    /// the API it settled on.
    #[test]
    fn a_chat_on_an_endpoint_probes_its_route_once_and_speaks_its_api() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let (messages, responses) = (Answering::new("https://messages.test"), Answering::new("https://responses.test"));
        let endpoints: super::outside::EndpointModels = Arc::new({
            let (messages, responses) = (messages.clone(), responses.clone());
            move |_: &mirage_core::keys::Endpoint, _: Option<&mirage_core::keys::Saved>, api: Option<mirage_model::Api>| match api {
                Some(mirage_model::Api::Responses) => Ok(ModelCalls::to(Arc::new(OnRoute(responses.clone(), mirage_model::Api::Responses)))),
                _ => Ok(ModelCalls::to(Arc::new(OnRoute(messages.clone(), mirage_model::Api::Messages)))),
            }
        });
        let b = with_recall(home.path(), repo.path(), &recall, Outside { models: answered_by(Arc::new(Reader)), endpoints, ..offline() });
        let host = b.save_endpoint("https://ai-gateway.vercel.sh", Some("Vercel"), &[mirage_core::keys::Api::Messages, mirage_core::keys::Api::Responses]).unwrap();
        b.save_endpoint_key(&host, "pass", "vck-pass").unwrap();
        let calls = || (messages.calls.load(Ordering::SeqCst), responses.calls.load(Ordering::SeqCst));
        let model = format!("{host}/anthropic/claude-sonnet-5.5");
        let turn = |opened: &mirage_chat::ChatView| {
            b.chat_send(&opened.chat.id, opened.revision.as_deref(), &[None], "hi", None, &Default::default()).unwrap();
            settled(&b, &opened.chat.id);
        };

        let invalid = mirage_chat::NewChat::new(recall.path(), &model).web("unknown");
        assert!(b.chat_create(invalid).unwrap_err().contains("unknown web"));
        assert_eq!(calls(), (0, 0), "the web is checked before probing");
        assert!(b.chat_list().is_empty());

        let opened = b.chat_create(mirage_chat::NewChat::new(recall.path().to_str().unwrap(), &model)).unwrap();
        assert_eq!(calls(), (1, 0), "the probe, in the endpoint's first API");
        let route = opened.chat.route.as_ref().expect("the chat keeps its route");
        assert_eq!((opened.chat.profile, opened.chat.api, route.makers), (Some(mirage_model::Profile::Native), Some(mirage_model::Api::Messages), true));
        turn(&opened);
        assert_eq!(calls(), (2, 0), "a turn is one call: no route is read again");

        let other = b.chat_create(mirage_chat::NewChat::new(recall.path().to_str().unwrap(), &model).api(Some(mirage_model::Api::Responses))).unwrap();
        assert_eq!(calls(), (2, 1), "probed in the API it names");
        assert_eq!((other.chat.profile, other.chat.api), (Some(mirage_model::Profile::Neutral), Some(mirage_model::Api::Responses)), "Claude's tools aren't the Responses API's");
        turn(&other);
        assert_eq!(calls(), (2, 2));
        let copy = b.chat_duplicate(&other.chat.id).unwrap();
        assert_eq!((calls(), copy.chat.api), ((2, 3), Some(mirage_model::Api::Responses)), "a copy speaks the same API and reads its own route");
        b.shutdown();
    }

    /// An endpoint with the keys `first` and `second`, `first` its default, each answered by its own
    /// client in any API: what the default switching to `second` mid-start reaches shows in their counts.
    fn two_keys(home: &Path, repo: &Path, recall: &mirage_core::testing::TestEnvironment) -> (Backend, Arc<Answering>, Arc<Answering>) {
        let (first, second) = (Answering::new("https://first.test"), Answering::new("https://second.test"));
        let endpoints: super::outside::EndpointModels = Arc::new({
            let (first, second) = (first.clone(), second.clone());
            move |_, key, _| {
                let client = if key.ok_or("no key")?.name == "first" { first.clone() } else { second.clone() };
                Ok(ModelCalls::to(Arc::new(OnRoute(client, mirage_model::Api::Messages))))
            }
        });
        let b = with_recall(home, repo, recall, Outside { endpoints, ..offline() });
        let host = b.save_endpoint("https://gw.example", Some("Gateway"), &[mirage_core::keys::Api::Messages]).unwrap();
        b.save_endpoint_key(&host, "first", "dummy1").unwrap();
        b.save_endpoint_key(&host, "second", "dummy2").unwrap();
        b.set_default_endpoint_key(&host, "first").unwrap();
        (b, first, second)
    }

    const ON_GATEWAY: &str = "gw.example/anthropic/claude-sonnet-5.5";

    /// Every call, the log and the Copy command name `first`, and the next run takes `second`.
    fn all_on_first(b: &Backend, job: &JobInfo, first: &Answering, second: &Answering, request: JobRequest) {
        assert_eq!(job.status, JobStatus::Done, "{:?}", job.summary);
        let calls = first.calls.load(Ordering::SeqCst);
        assert_eq!((calls, second.calls.load(Ordering::SeqCst)), (6, 0), "two probes, two turns and two verdicts, all on the key it recorded");
        let log = mirage_inspect::read_eval_log(&job.logs[0], false).unwrap();
        let provenance = &log.eval.metadata.as_ref().unwrap()["provenance"];
        assert_eq!(provenance["keys"], json!({"gw.example": {"source": "file", "name": "first"}}), "{provenance}");
        assert!(job.command.ends_with(" --key gw.example=first"), "{}", job.command);
        let next = run_to_end(b, request);
        assert_eq!(next.status, JobStatus::Done, "{:?}", next.summary);
        assert_eq!((first.calls.load(Ordering::SeqCst), second.calls.load(Ordering::SeqCst)), (calls, 6), "a new run takes the new default");
        assert!(next.command.ends_with(" --key gw.example=second"), "{}", next.command);
    }

    fn on_gateway(api: Option<mirage_model::Api>) -> JobRequest {
        let mut request = recall_request_through(Routed { model: ON_GATEWAY.into(), engine: JudgeEngine::Api, api }, api_judge(ON_GATEWAY));
        if let JobRequest::Run { offline, judge_api, .. } = &mut request {
            *offline = true;
            *judge_api = api;
        }
        request
    }

    #[test]
    fn a_run_keeps_the_endpoint_key_it_recorded_when_the_default_changes_during_its_first_probe() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let (b, first, second) = two_keys(home.path(), repo.path(), &recall);
        let later = b.clone();
        *first.first.lock().unwrap() = Some(Box::new(move || later.set_default_endpoint_key("gw.example", "second").unwrap()));
        let job = run_to_end(&b, on_gateway(None));
        all_on_first(&b, &job, &first, &second, on_gateway(None));
        b.shutdown();
    }

    #[test]
    fn a_run_keeps_the_endpoint_key_it_recorded_when_the_default_changes_before_it_starts() {
        let (home, repo) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let recall = mirage_core::testing::recall();
        let (b, first, second) = two_keys(home.path(), repo.path(), &recall);
        let request = on_gateway(Some(mirage_model::Api::Messages));
        let prepared = b.prepare_run(request.clone()).unwrap();
        let id = prepared.id.clone();
        b.set_default_endpoint_key("gw.example", "second").unwrap();
        b.spawn_run(prepared);
        let job = ended(&b, &id);
        all_on_first(&b, &job, &first, &second, request);
        b.shutdown();
    }
}
