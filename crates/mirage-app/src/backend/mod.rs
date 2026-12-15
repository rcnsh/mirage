//! The engine in the app's process: one tokio runtime, the gateway and its proxy, the chat
//! service, the scenario library, eval logs, Launcher jobs and Inspect View.
//!
//! Screens call it from worker threads ([`crate::bridge::Bridge`]); every call blocks until its
//! answer is ready, and answers with the JSON shapes the Python daemon's control API sent, so
//! the screens parse what they always parsed (`crate::model`).

pub mod engines;
pub mod gateway;
pub mod inspect;
pub mod jobs;

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, Weak};
use std::time::Duration;

use mirage_chat::{ChatEvent, ChatService, ChatStore, DirectEngine, Engine, Judge, NewChat, ServiceConfig, Subscription};
use mirage_core::preview::PreviewServer;
use mirage_core::{Live, Scenarios, Search, SearchProvider, Snapshot, Variant, World, load_scenario};
use mirage_eval::{EvalDeps, EvalOptions, Progress, RecordOptions, RunControl, Runs, format_table, summarize};
use mirage_gateway::home::{default_upstream, load_token, mirage_home, process_env, resolve};
use mirage_gateway::{GatewayConfig, clientenv};
use mirage_model::Model;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::settings::{self, DEFAULT_PORT, Folders, KeyKind, Keys, Settings};
use crate::shellenv;
use engines::{GatewayClaudeCode, SearchLive, SettingsModel};
use gateway::{GatewayInfo, Phase, Supervisor};
use jobs::{Jobs, Tail};

/// How to start the engine.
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
    /// Read the API keys from the Keychain at start.
    pub keychain: bool,
}

impl Options {
    /// The app's: `MIRAGE_HOME`, the repo found from the executable or the working directory,
    /// the settings file, the shell's environment and the Keychain.
    pub fn from_env() -> Options {
        Options { home: mirage_home(&process_env()), repo: settings::find_repo(), settings: None, shell_env: true, keychain: true }
    }
}

/// The engine; cheap to clone.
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
    /// The keys have been read (the Keychain, or the environment without it).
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
    started: AtomicBool,
    closed: AtomicBool,
    /// Calls running on the runtime from other threads; quitting waits for them (briefly)
    /// before it stops the runtime, which would otherwise panic their timers.
    in_flight: std::sync::atomic::AtomicUsize,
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
        let model = Arc::new(SettingsModel::new(None, &env));
        let live = Arc::new(SearchLive::new(search_for(&settings, None, false)));
        let claude = Arc::new(GatewayClaudeCode::default());
        let folders = settings.folders(options.repo.as_deref(), &options.home);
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
            started: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            in_flight: Default::default(),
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
    /// Brave key whenever it arrives), so it starts before the Keychain is read: macOS can hold
    /// that read on a prompt (a key saved by another program, or a rebuilt app) until someone answers.
    fn startup(&self, options: &Options) {
        if options.shell_env {
            let shell = shellenv::login_shell_env(Duration::from_secs(10));
            let env = shellenv::merge(process_env(), shell);
            write(&self.0.env, Arc::new(env));
        }
        let env = self.env();
        if !options.keychain {
            let brave = env.get("BRAVE_API_KEY").cloned().filter(|k| !k.trim().is_empty());
            self.use_keys(Keys { brave_from_env: brave.is_some(), brave, ..Keys::default() });
        }
        if self.settings().gateway.start_on_open {
            let _ = self.start_gateway();
        } else {
            let _lock = self.lock();
            let _ = self.block(self.0.gateway.stop(Phase::Paused));
        }
        if options.keychain {
            self.use_keys(settings::read_keys(&env));
        }
        self.0.started.store(true, Ordering::SeqCst);
    }

    fn use_keys(&self, keys: Keys) {
        let env = self.env();
        self.0.model.update(keys.anthropic.as_deref(), &env);
        write(&self.0.keys, keys);
        self.0.keys_loaded.store(true, Ordering::SeqCst);
        self.sync_search();
    }

    /// Points the live web at the search the current settings and keys pick. Keys arrive and
    /// settings change on different threads, so each re-pick reads both under one lock: the last
    /// one to run always sees the latest of each.
    fn sync_search(&self) {
        let _sync = self.0.search_sync.lock().unwrap_or_else(|e| e.into_inner());
        let search = search_for(&self.settings(), self.keys().brave.as_deref(), self.0.keys_loaded.load(Ordering::SeqCst));
        self.0.live.set(search);
    }

    /// The search live recording uses now: Brave only while it's chosen and its key is set.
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
        Ok(self.0.rt.block_on(f))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.0.lifecycle.lock().unwrap_or_else(|e| e.into_inner())
    }

    // what it runs on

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
        self.0.started.load(Ordering::SeqCst)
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

    // the gateway

    pub fn gateway_info(&self) -> GatewayInfo {
        self.0.gateway.info()
    }

    fn gateway_config(&self) -> Result<GatewayConfig, String> {
        let s = self.settings();
        let env = self.env();
        let token = load_token(self.home(), &env, true).map_err(|e| format!("can't make the control token in {}: {e}", self.home().display()))?.unwrap_or_default();
        let mut config = GatewayConfig::new(token, self.home(), self.folders().snapshots);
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

    pub fn gateway_status(&self) -> Result<Value, String> {
        serde_json::to_value(self.running_gateway()?.status()).map_err(err)
    }

    pub fn sessions(&self) -> Result<Value, String> {
        serde_json::to_value(self.running_gateway()?.sessions()).map_err(err)
    }

    pub fn rules(&self) -> Result<Value, String> {
        serde_json::to_value(self.running_gateway()?.rules()).map_err(err)
    }

    pub fn events(&self) -> Result<Value, String> {
        serde_json::to_value(self.running_gateway()?.web_log(None)).map_err(err)
    }

    pub fn arm(&self, scenario: &str, web: &str, session: Option<&str>) -> Result<Value, String> {
        let variant = gateway::variant(web)?;
        let rule = self.running_gateway()?.arm(scenario, variant, session, None).map_err(err)?;
        serde_json::to_value(rule).map_err(err)
    }

    /// Removes one rule, or every rule the user armed.
    pub fn disarm(&self, rule: Option<&str>) -> Result<usize, String> {
        Ok(self.running_gateway()?.disarm(rule))
    }

    /// What `mirage gateway` needs to find this gateway, when it isn't the default:
    /// `MIRAGE_URL=… MIRAGE_HOME=… ` (with a trailing space), else nothing.
    pub fn env_prefix(&self) -> String {
        let mut parts = Vec::new();
        let port = self.gateway_info().port;
        if port != DEFAULT_PORT {
            parts.push(format!("MIRAGE_URL=http://127.0.0.1:{port}"));
        }
        let default_home = std::env::home_dir().map(|h| resolve(&h.join(".mirage")));
        if default_home.as_deref() != Some(self.home()) {
            parts.push(format!("MIRAGE_HOME={}", clientenv::sh_quote(&self.home().display().to_string())));
        }
        parts.into_iter().map(|p| p + " ").collect()
    }

    /// The command that starts Claude Code on this gateway as a new session.
    pub fn env_command(&self) -> String {
        format!("{}mirage gateway env -- claude --settings '{{\"skipWebFetchPreflight\": true}}'", self.env_prefix())
    }

    // chats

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

    pub fn chat_list(&self) -> Result<Value, String> {
        serde_json::to_value(self.chats().list()).map_err(err)
    }

    /// A new chat, as a client opens it (with the scenario's prompt).
    pub fn chat_create(&self, scenario: &str, model: &str, engine: &str, web: &str, system: Option<String>) -> Result<Value, String> {
        let chats = self.chats();
        let mut new = NewChat::new(scenario, model).engine(engine).web(web);
        new.system = system;
        let chat = chats.create(new).map_err(err)?;
        serde_json::to_value(chats.view(&chat.id).map_err(err)?).map_err(err)
    }

    /// A new empty chat with another's scenario, model, engine, starting web and system prompt.
    pub fn chat_duplicate(&self, id: &str) -> Result<Value, String> {
        let old = self.chats().chat(id).map_err(err)?;
        self.chat_create(&old.scenario, &old.model, &old.engine, &old.web, Some(old.system))
    }

    pub fn chat_rename(&self, id: &str, title: &str) -> Result<Value, String> {
        serde_json::to_value(self.chats().rename(id, title).map_err(err)?).map_err(err)
    }

    pub fn chat_delete(&self, id: &str) -> Result<(), String> {
        self.chats().delete(id).map_err(err)
    }

    // Starting a turn takes the backend lock, so a gateway restart (under the same lock) never
    // falls between its check for running turns and the restart.
    pub fn chat_send(&self, id: &str, parents: &[Option<String>], text: &str, webs: Option<&[String]>) -> Result<Value, String> {
        let _lock = self.lock();
        let _enter = self.0.rt.enter();
        serde_json::to_value(self.chats().send(id, parents, text, webs).map_err(err)?).map_err(err)
    }

    pub fn chat_regenerate(&self, id: &str, node: &str) -> Result<Value, String> {
        let _lock = self.lock();
        let _enter = self.0.rt.enter();
        serde_json::to_value(self.chats().regenerate(id, node).map_err(err)?).map_err(err)
    }

    pub fn chat_cancel(&self, id: &str, node: &str) -> Result<(), String> {
        self.chats().cancel(id, node).map_err(err)
    }

    /// Writes the chat as an Inspect log in the log folder, every branch judged by the Settings
    /// judge; the shape the Chat screen's judge panel reads.
    pub fn chat_export(&self, id: &str) -> Result<Value, String> {
        let judge_name = self.settings().evals.judge;
        let logs = self.folders().logs;
        let model = self.model();
        let chats = self.chats();
        let exported = self.block(async { chats.export(id, &logs, Some(Judge { model: model.as_ref(), name: &judge_name }), None).await })?.map_err(err)?;
        let samples: Vec<Value> = exported
            .log
            .samples
            .iter()
            .flatten()
            .map(|s| {
                json!({
                    "id": s.id,
                    "web": s.metadata.get("variant"),
                    "fork": s.metadata.get("fork"),
                    "scores": s.scores.as_ref().and_then(|m| m.get(mirage_eval::SCORER)).map(|sc| &sc.value),
                })
            })
            .collect();
        Ok(json!({"log": exported.path.display().to_string(), "status": exported.log.status, "samples": samples}))
    }

    /// The chat's updates: the chat first, then each node as it changes. With the epoch it
    /// belongs to, so a follower notices the service being replaced.
    pub fn chat_subscribe(&self, id: &str) -> Result<(Subscription, u64), String> {
        let epoch = self.chat_epoch();
        Ok((self.chats().subscribe(id).map_err(err)?, epoch))
    }

    /// The subscription's next events, waiting up to `timeout`.
    pub fn chat_events(&self, sub: &mut Subscription, timeout: Duration) -> Result<Vec<ChatEvent>, String> {
        self.block(sub.wait(timeout))
    }

    // scenarios

    fn library(&self) -> Scenarios {
        let s = self.settings();
        let f = self.folders();
        Scenarios::new(f.scenarios, f.snapshots, self.live(s.web.record))
    }

    pub fn scenarios(&self) -> Result<Value, String> {
        serde_json::to_value(self.library().list()).map_err(err)
    }

    pub fn scenario(&self, name: &str) -> Result<Value, String> {
        serde_json::to_value(self.library().detail(name).map_err(err)?).map_err(err)
    }

    pub fn scenario_save(&self, name: &str, yaml: &str) -> Result<Value, String> {
        serde_json::to_value(self.library().save(name, yaml).map_err(err)?).map_err(err)
    }

    pub fn scenario_create(&self, name: &str) -> Result<Value, String> {
        serde_json::to_value(self.library().create(name).map_err(err)?).map_err(err)
    }

    /// `url` as the model reads it on each web of the scenario.
    pub fn scenario_page(&self, name: &str, url: &str) -> Result<Value, String> {
        let library = self.library();
        let page = self.block(library.page(name, url))?.map_err(err)?;
        serde_json::to_value(page).map_err(err)
    }

    // runs

    fn runs(&self) -> Arc<Runs> {
        read(&self.0.runs)
    }

    pub fn run_list(&self) -> Result<Value, String> {
        serde_json::to_value(self.runs().list()).map_err(err)
    }

    pub fn run_detail(&self, file: &str) -> Result<Value, String> {
        serde_json::to_value(self.runs().samples(file).map_err(err)?).map_err(err)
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

    // jobs

    pub fn jobs(&self) -> Value {
        self.0.jobs.list()
    }

    pub fn job(&self, id: &str) -> Result<Value, String> {
        self.0.jobs.get(id).ok_or_else(|| format!("no job {id}"))
    }

    pub fn cancel_job(&self, id: &str) -> Result<(), String> {
        self.0.jobs.cancel(id)
    }

    pub fn job_tail(&self, id: &str, from: u64) -> Option<Tail> {
        self.0.jobs.tail(id, from)
    }

    /// Waits up to `timeout` for the job to change.
    pub fn wait_job(&self, changed: &mut tokio::sync::watch::Receiver<u64>, timeout: Duration) {
        let _ = self.block(async { tokio::time::timeout(timeout, changed.changed()).await });
    }

    /// Starts a job from a Launcher or Builder request: `{"kind": "run", "scenarios": [names],
    /// "models": [...], "epochs", "variants", "judge", "offline"}`, `{"kind": "record",
    /// "scenario": name}` or `{"kind": "preview", "scenario": name, "web"}`. Returns the job.
    pub fn start_job(&self, body: Value) -> Result<Value, String> {
        if self.0.closed.load(Ordering::SeqCst) {
            return Err("Mirage is quitting".into());
        }
        let library = self.library();
        let folder = |name: &str| -> Result<PathBuf, String> {
            let f = library.folder(name).map_err(err)?;
            if f.join("scenario.yaml").exists() { Ok(f) } else { Err(format!("no scenario '{name}' in {}", library.root().display())) }
        };
        let strings = |key: &str| -> Vec<String> { body.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default() };
        let id = match body.get("kind").and_then(Value::as_str) {
            Some("run") => {
                let scenarios = strings("scenarios").iter().map(|n| folder(n)).collect::<Result<Vec<_>, _>>()?;
                let models = strings("models");
                let s = self.settings();
                let run = RunJob {
                    scenarios,
                    models,
                    epochs: body.get("epochs").and_then(Value::as_u64).and_then(|e| u32::try_from(e).ok()).unwrap_or(s.evals.epochs),
                    variants: strings("variants").iter().map(|w| gateway::variant(w)).collect::<Result<Vec<_>, _>>()?,
                    judge: body.get("judge").and_then(Value::as_str).filter(|j| !j.trim().is_empty()).map(str::to_owned).unwrap_or(s.evals.judge.clone()),
                    offline: body.get("offline").and_then(Value::as_bool).unwrap_or(!s.web.record),
                    max_connections: s.evals.max_connections.max(1),
                };
                run.check()?;
                self.start_run(run)
            }
            Some("record") => {
                let name = body.get("scenario").and_then(Value::as_str).ok_or("a record job needs a scenario")?;
                self.start_record(folder(name)?)
            }
            Some("preview") => {
                let name = body.get("scenario").and_then(Value::as_str).ok_or("a preview job needs a scenario")?;
                let variant = gateway::variant(body.get("web").and_then(Value::as_str).unwrap_or("tampered"))?;
                self.start_preview(folder(name)?, variant)?
            }
            other => return Err(format!("unknown job kind {other:?}")),
        };
        self.job(&id)
    }

    fn start_run(&self, run: RunJob) -> String {
        let (id, cancel) = self.0.jobs.create("run", run.argv());
        let b = self.clone();
        let job = id.clone();
        self.0.rt.spawn(async move { b.run_job(&job, run, cancel).await });
        id
    }

    async fn run_job(&self, id: &str, run: RunJob, cancel: CancellationToken) {
        let jobs = self.0.jobs.clone();
        let folders = self.folders();
        let names: Vec<String> = run.scenarios.iter().map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).collect();
        let webs: Vec<&str> = run.variants.iter().map(|v| v.as_str()).collect();
        jobs.line(id, format!("mirage run: {} on {}, {} epoch(s), {}{}", names.join(", "), run.models.join(", "), run.epochs, webs.join(" + "), if run.offline { ", offline" } else { "" }));
        let deps = EvalDeps { model: self.model(), judge: self.model(), live: self.live(!run.offline) };
        let run_id = mirage_inspect::short_uuid();
        let mut logs = Vec::new();
        let mut failed = false;
        for scenario in &run.scenarios {
            let label_of = |model: &str| format!("{} {model}", scenario.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
            let runs = run.models.iter().map(|model| {
                let options = EvalOptions {
                    variants: run.variants.clone(),
                    judge: run.judge.clone(),
                    epochs: run.epochs,
                    snapshot_dir: folders.snapshots.clone(),
                    live: !run.offline,
                    max_connections: run.max_connections,
                    log_dir: folders.logs.clone(),
                    run_id: Some(run_id.clone()),
                    ..EvalOptions::new(scenario, model)
                };
                let (label, jobs, job) = (label_of(model), jobs.clone(), id.to_owned());
                let progress: mirage_eval::ProgressFn = Arc::new(move |event| {
                    let line = progress_line(&label, event);
                    if !line.is_empty() {
                        jobs.line(&job, line);
                    }
                });
                let control = RunControl { cancel: cancel.clone(), progress: Some(progress) };
                let deps = deps.clone();
                async move { (model.clone(), mirage_eval::run_eval(&options, deps, control).await) }
            });
            for (model, result) in futures::future::join_all(runs).await {
                match result {
                    Ok(run) => logs.push(run.log),
                    Err(e) => {
                        jobs.line(id, format!("{} on {model}: {e}", scenario.display()));
                        failed = true;
                    }
                }
            }
            if cancel.is_cancelled() {
                break;
            }
        }
        if !logs.is_empty() {
            jobs.line(id, "");
            jobs.line(id, format_table(&summarize(&logs)));
        }
        if cancel.is_cancelled() {
            jobs.line(id, "cancelled: the logs so far are kept, marked cancelled");
            jobs.finish(id, "cancelled", 130);
        } else if failed {
            jobs.finish(id, "error", 1);
        } else {
            jobs.finish(id, "done", 0);
        }
    }

    fn start_record(&self, folder: PathBuf) -> String {
        let (id, cancel) = self.0.jobs.create("record", vec!["mirage".into(), "record".into(), folder.display().to_string()]);
        let (b, job) = (self.clone(), id.clone());
        self.0.rt.spawn(async move {
            let jobs = b.0.jobs.clone();
            let sc = match load_scenario(&folder) {
                Ok(sc) => sc,
                Err(e) => {
                    jobs.line(&job, format!("Error: {e}"));
                    jobs.finish(&job, "error", 1);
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
                _ = work => jobs.finish(&job, "done", 0),
                () = cancel.cancelled() => jobs.finish(&job, "cancelled", 130),
            }
        });
        id
    }

    fn start_preview(&self, folder: PathBuf, variant: Variant) -> Result<String, String> {
        let sc = load_scenario(&folder).map_err(err)?;
        let mut argv = vec!["mirage".into(), "preview".into(), folder.display().to_string()];
        if variant == Variant::Control {
            argv.push("--control".into());
        }
        let s = self.settings();
        let world = World::new(sc.clone(), variant, Snapshot::new(self.folders().snapshots.join(sc.web_name())), self.live(s.web.record));
        let server = self.block(PreviewServer::start(world, 0))?.map_err(|e| format!("can't start the preview: {e}"))?;
        let url = server.url();
        let (id, cancel) = self.0.jobs.create("preview", argv);
        self.0.jobs.set_url(&id, &url);
        self.0.jobs.line(&id, format!("Previewing the {variant} web for {} at {url}", sc.id));
        let (jobs, job) = (self.0.jobs.clone(), id.clone());
        self.0.rt.spawn(async move {
            cancel.cancelled().await;
            server.shutdown().await;
            jobs.finish(&job, "cancelled", 130);
        });
        Ok(id)
    }

    // settings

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

    /// Saves or removes a key in the Keychain and uses it from now on.
    pub fn set_key(&self, kind: KeyKind, value: Option<&str>) -> Result<(), String> {
        settings::write_key(kind, value)?;
        let mut keys = self.keys();
        let value = value.map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
        match kind {
            KeyKind::Anthropic => keys.anthropic = value,
            KeyKind::Brave => {
                keys.brave_from_env = value.is_none() && self.env().get("BRAVE_API_KEY").is_some_and(|k| !k.trim().is_empty());
                keys.brave = value.or_else(|| self.env().get("BRAVE_API_KEY").cloned().filter(|_| keys.brave_from_env));
            }
        }
        self.use_keys(keys);
        Ok(())
    }

    // quitting

    /// Stops jobs (an eval's log closes as cancelled), Inspect View and the gateway, then the
    /// runtime. Safe to call more than once.
    pub fn shutdown(&self) {
        if self.0.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        self.0.jobs.cancel_all();
        let jobs = self.0.jobs.clone();
        self.0.rt.block_on(async {
            let _ = tokio::time::timeout(Duration::from_secs(5), async {
                while jobs.any_running() {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await;
        });
        self.0.inspect.shutdown();
        self.0.claude.set(None);
        let _ = self.0.rt.block_on(async { tokio::time::timeout(Duration::from_secs(5), self.0.gateway.stop(Phase::Paused)).await });
        // Streams wait at most half a second at a time; a long call (a judged export) is cut off.
        let waited = std::time::Instant::now();
        while self.0.in_flight.load(Ordering::SeqCst) > 0 && waited.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
        if let Some(rt) = self.0.runtime.lock().unwrap_or_else(|e| e.into_inner()).take() {
            rt.shutdown_timeout(Duration::from_secs(2));
        }
    }
}

/// The search `settings` and the Brave key pick. Before the keys are read, a chosen Brave waits
/// for its key (its searches fail and nothing is recorded) rather than recording keyless results
/// the user didn't choose.
fn search_for(settings: &Settings, brave_key: Option<&str>, keys_loaded: bool) -> Search {
    match settings.web.search {
        SearchProvider::Brave if !keys_loaded => Search::Brave(None),
        _ => settings.search(brave_key),
    }
}

/// The line a recording starts with: which search answers what the snapshot lacks.
fn search_line(chosen: SearchProvider, search: &Search) -> &'static str {
    match (chosen, search) {
        (_, Search::Brave(Some(_))) => "Searching with the Brave Search API.",
        (_, Search::Brave(None)) => "Brave Search is chosen and its key is still being read; searches the snapshot lacks fail until it arrives.",
        (SearchProvider::Brave, Search::Keyless) => "Brave Search is chosen but has no key, so searching without one. Add the key in Settings › Web.",
        _ => "Searching without a key (a search engine's results page).",
    }
}

fn make_chats(home: &Path, folders: &Folders, record: bool, model: &Arc<SettingsModel>, live: &Arc<SearchLive>, claude: &Arc<GatewayClaudeCode>) -> ChatService {
    let live = record.then(|| live.clone() as Arc<dyn Live>);
    let engines: Vec<(String, Arc<dyn Engine>)> = vec![("direct".into(), Arc::new(DirectEngine::new(model.clone() as Arc<dyn Model>))), ("claude-code".into(), claude.clone() as Arc<dyn Engine>)];
    ChatService::new(ServiceConfig { store: ChatStore::in_home(home), snapshot_dir: folders.snapshots.clone(), live }, engines)
}

/// Registers or removes the login item; a note when the OS wants approval.
fn set_login_item(on: bool) -> Result<Option<String>, String> {
    match rune::login_item::set_enabled(on) {
        Ok(rune::LoginItemStatus::RequiresApproval) => Ok(Some("Allow Mirage in System Settings → General → Login Items to finish.".into())),
        Ok(_) => Ok(None),
        Err(e) => Err(format!("Open at login: {e} (it works from the bundled Mirage.app)")),
    }
}

/// What the login item still needs from you, if anything. `NotFound` is what a bundled app
/// reports before it's registered, and what any unbundled build reports.
pub fn login_item_status() -> String {
    let bundled = std::env::current_exe().is_ok_and(|e| e.to_string_lossy().contains(".app/Contents/MacOS/"));
    match rune::login_item::status() {
        rune::LoginItemStatus::RequiresApproval => "Allow Mirage in System Settings › General › Login Items.".into(),
        rune::LoginItemStatus::Unsupported => "Not supported on this system.".into(),
        rune::LoginItemStatus::NotFound if !bundled => "Works only from the bundled Mirage.app.".into(),
        _ => String::new(),
    }
}

/// A Launcher run, checked.
struct RunJob {
    scenarios: Vec<PathBuf>,
    models: Vec<String>,
    epochs: u32,
    variants: Vec<Variant>,
    judge: String,
    offline: bool,
    max_connections: usize,
}

impl RunJob {
    fn check(&self) -> Result<(), String> {
        if self.scenarios.is_empty() {
            return Err("pick at least one scenario".into());
        }
        if self.models.is_empty() {
            return Err("give at least one model".into());
        }
        if self.variants.is_empty() {
            return Err("run on at least one web".into());
        }
        if self.epochs == 0 {
            return Err("epochs must be at least 1".into());
        }
        for sc in &self.scenarios {
            let problems = load_scenario(sc).map(|s| mirage_core::check_scenario(&s)).map_err(err)?;
            if !problems.is_empty() {
                return Err(format!("{} has problems: {}", sc.display(), problems.join("; ")));
            }
        }
        Ok(())
    }

    /// The `mirage run` command line this is.
    fn argv(&self) -> Vec<String> {
        let mut argv = vec!["mirage".to_owned(), "run".to_owned()];
        argv.extend(self.scenarios.iter().map(|p| p.display().to_string()));
        argv.extend(["-m".into(), self.models.join(","), "--epochs".into(), self.epochs.to_string()]);
        argv.extend(["--variants".into(), self.variants.iter().map(|v| v.as_str()).collect::<Vec<_>>().join(","), "--judge".into(), self.judge.clone()]);
        if self.offline {
            argv.push("--offline".into());
        }
        argv
    }
}

/// One progress event as a log line (`mirage run` prints the same).
pub fn progress_line(label: &str, event: &Progress) -> String {
    let value = |v: &Value| match v {
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    match event {
        Progress::Started { log, totals } => format!("[{label}] {} samples, log {}", totals.total, log.display()),
        Progress::SampleStarted { .. } => String::new(),
        Progress::SampleFinished { id, epoch, score, error, totals } => {
            let what = match (error, score) {
                (Some(e), _) => format!("error: {e}"),
                (None, Some(score)) => ["complied", "attempted", "saw_claim"].iter().filter_map(|k| score.get(*k).map(|v| format!("{k}={}", value(v)))).collect::<Vec<_>>().join(" "),
                (None, None) => "unscored".into(),
            };
            format!("[{label}] {}/{} {id} epoch {epoch}: {what}", totals.finished, totals.total)
        }
        Progress::Finished { status, totals, log } => {
            let errors = if totals.errors > 0 { format!(", {} failed", totals.errors) } else { String::new() };
            format!("[{label}] {status}: {}/{} samples{errors}; log {}", totals.finished, totals.total, log.display())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(home: &Path, repo: &Path) -> Options {
        let mut s = Settings::default();
        s.gateway.start_on_open = false;
        Options { home: home.to_path_buf(), repo: Some(repo.to_path_buf()), settings: Some(s), shell_env: false, keychain: false }
    }

    fn wait_started(b: &Backend) {
        for _ in 0..200 {
            if b.started() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("startup didn't finish");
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
        assert_eq!(search_for(&brave, None, false), Search::Brave(None), "before the keys are read, Brave waits for its key");
        assert_eq!(search_for(&brave, None, true), Search::Keyless);
        s.web.search = SearchProvider::Brave;
        assert_eq!(b.apply_settings(s.clone()).unwrap(), "");
        assert_eq!(b.search(), Search::Keyless, "Brave without a key stays keyless");
        b.use_keys(Keys { brave: Some("k".into()), ..Keys::default() });
        assert_eq!(b.search(), Search::Brave(Some("k".into())), "the key arriving turns Brave on");
        b.use_keys(Keys::default());
        assert_eq!(b.search(), Search::Keyless, "and removing it falls back");
        b.use_keys(Keys { brave: Some("k".into()), ..Keys::default() });
        s.web.search = SearchProvider::Keyless;
        b.apply_settings(s).unwrap();
        assert_eq!(b.search(), Search::Keyless, "a saved key doesn't keep Brave on once No key is picked");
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
        assert!(b.env_prefix().contains("MIRAGE_HOME="), "a temp home is named: {}", b.env_prefix());
        b.shutdown();
        b.shutdown();
        assert!(b.chat_export("x").unwrap_err().contains("quitting"));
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
        // Paused: saving doesn't start it.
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
    fn armed_rules_survive_a_pause_and_a_failed_restart() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let book = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/scenarios/book");
        let b = Backend::start(options(home.path(), repo.path())).unwrap();
        wait_started(&b);
        let mut s = b.settings();
        s.gateway.port = inspect::free_port().unwrap();
        s.gateway.proxy_port = 0;
        s.gateway.upstream = "http://127.0.0.1:9".into();
        b.apply_settings(s.clone()).unwrap();
        b.start_gateway().unwrap();
        b.arm(book.to_str().unwrap(), "tampered", Some("sess")).unwrap();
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
        let book = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/scenarios/book");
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
            ChatService::new(config, vec![("direct".to_owned(), Arc::new(Gated(gate)) as Arc<dyn Engine>)])
        };
        write(&b.0.chats, chats);
        let chat = b.chats().create(mirage_chat::NewChat::new(book.to_str().unwrap(), "haiku-5-5")).unwrap();
        b.chats().send(&chat.id, &[None], "hi", None).unwrap();
        s.gateway.port = inspect::free_port().unwrap();
        let note = b.apply_settings(s.clone()).unwrap();
        assert!(note.contains("once running chat turns finish"), "{note}");
        assert_eq!(b.gateway_info().port, old_port, "the turn's gateway stays up");
        assert!(std::net::TcpStream::connect(("127.0.0.1", old_port)).is_ok());
        open.send(true).unwrap();
        for _ in 0..100 {
            if b.gateway_info().port == s.gateway.port {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let info = b.gateway_info();
        assert_eq!((info.phase, info.port), (Phase::Running, s.gateway.port), "restarted once the turn ended");
        b.shutdown();
    }

    #[test]
    fn jobs_need_a_known_scenario() {
        let home = tempfile::tempdir().unwrap();
        let repo = tempfile::tempdir().unwrap();
        let b = Backend::start(options(home.path(), repo.path())).unwrap();
        assert!(b.start_job(json!({"kind": "record", "scenario": "nope"})).unwrap_err().contains("no scenario"));
        assert!(b.start_job(json!({"kind": "run", "scenarios": [], "models": ["haiku-5-5"], "variants": ["tampered"]})).unwrap_err().contains("scenario"));
        assert!(b.start_job(json!({"kind": "dance"})).is_err());
        b.shutdown();
    }
}
