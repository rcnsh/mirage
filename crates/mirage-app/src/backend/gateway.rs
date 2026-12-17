//! The gateway's life in the app: started at launch (when Settings says so), paused and resumed
//! from the menu bar, restarted when a port or the upstream changes, and stopped on quit. A
//! server that stops on its own is noticed, so the top bar and the menu bar can say why.
//!
//! Whether it binds ports is the engine's [`Listen`]: the app's gateway serves its API and proxy,
//! and a test that needs no HTTP starts one in process, with the same connections, rules and
//! `gateway.json` and no server.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use mirage_gateway::{Gateway, GatewayConfig, GatewayHandle, GatewayProblem, Rule, StartError};
use tokio_util::sync::CancellationToken;

use super::outside::Listen;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Starting,
    Running,
    /// Stopped on purpose: paused from the menu bar, or not started at launch.
    Paused,
    /// It couldn't start, or a server stopped on its own.
    Failed(GatewayFailure),
}

/// Why the gateway isn't running though it should be. The top bar, the menu bar and a settings
/// change's outcome say it in its `Display` words, and pick their advice by its kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GatewayFailure {
    /// Another program listens on this port, the gateway's or the proxy's.
    PortInUse(u16),
    /// Anything else, in the words of whoever met it: the gateway's [`StartError`], the engine
    /// when it can't make the gateway's configuration, or a server that stopped on its own.
    Other(String),
}

impl std::fmt::Display for GatewayFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GatewayFailure::PortInUse(port) => write!(f, "port {port} is in use"),
            GatewayFailure::Other(why) => f.write_str(why),
        }
    }
}

/// A start's error as the app keeps it: a port another program holds by its number, the rest in
/// the gateway's words. [`StartError`] itself can't be kept, compared or copied into each view
/// of the gateway's state: it holds the I/O error.
impl From<&StartError> for GatewayFailure {
    fn from(e: &StartError) -> Self {
        match e {
            StartError::Bind { addr, source } if source.kind() == std::io::ErrorKind::AddrInUse => match addr.rsplit(':').next().and_then(|port| port.parse().ok()) {
                Some(port) => GatewayFailure::PortInUse(port),
                None => GatewayFailure::Other(e.to_string()),
            },
            other => GatewayFailure::Other(other.to_string()),
        }
    }
}

/// The gateway's state as the top bar and the menu bar show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayInfo {
    pub phase: Phase,
    /// The port it listens on (or would: while it isn't running, or for one started in process).
    pub port: u16,
    pub proxy_port: Option<u16>,
    /// Rules armed on the running gateway, the user's and chat turns' own; 0 while none runs
    /// (the user's are in `gateway.json` then: [`Supervisor::user_rules`]).
    pub armed: usize,
    pub upstream: String,
    /// What went wrong with `gateway.json`: every file a start since launch moved aside (each is
    /// over once it happened, so the bar lets the user dismiss it), then what the running gateway
    /// reports now (saving off, a failed save), which lasts while it is so.
    pub problems: Vec<GatewayProblem>,
}

impl GatewayInfo {
    pub fn starting(port: u16, proxy_port: Option<u16>) -> GatewayInfo {
        GatewayInfo { phase: Phase::Starting, port, proxy_port, armed: 0, upstream: String::new(), problems: Vec::new() }
    }

    pub fn running(&self) -> bool {
        self.phase == Phase::Running
    }

    /// One line: "running on :8790 · proxy :8791 · 2 armed", or why not.
    pub fn summary(&self) -> String {
        let proxy = self.proxy_port.map(|p| format!(" · proxy :{p}")).unwrap_or_else(|| " · no proxy".into());
        match &self.phase {
            Phase::Starting => "starting…".into(),
            Phase::Running => {
                let armed = match self.armed {
                    0 => String::new(),
                    1 => " · 1 rule armed".into(),
                    n => format!(" · {n} rules armed"),
                };
                format!("running on :{}{proxy}{armed}", self.port)
            }
            Phase::Paused => "paused".into(),
            Phase::Failed(why) => format!("failed: {why}"),
        }
    }
}

/// The running gateway, if any, and its state.
///
/// It keeps no rules of its own: `gateway.json` in mirage's home is the only copy of the user's,
/// which each gateway saves as they change and the next one to start reads back, each with its id
/// and its connection.
pub struct Supervisor {
    /// Mirage's home, where the gateway keeps `gateway.json`.
    home: PathBuf,
    listen: Listen,
    /// The running gateway's servers; `None` too while one runs in process.
    slot: Arc<tokio::sync::Mutex<Option<GatewayHandle>>>,
    gateway: Arc<RwLock<Option<Arc<Gateway>>>>,
    info: Arc<RwLock<GatewayInfo>>,
    watcher: Mutex<Option<CancellationToken>>,
    /// Each `gateway.json` a start since launch moved aside, kept across restarts: the gateway
    /// that moved it reports it only while it runs.
    moved: Mutex<Vec<GatewayProblem>>,
}

fn write<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|e| e.into_inner())
}

impl Supervisor {
    pub fn new(home: impl Into<PathBuf>, port: u16, proxy_port: Option<u16>, listen: Listen) -> Supervisor {
        Supervisor {
            home: home.into(),
            listen,
            slot: Arc::default(),
            gateway: Arc::default(),
            info: Arc::new(RwLock::new(GatewayInfo::starting(port, proxy_port))),
            watcher: Mutex::new(None),
            moved: Mutex::default(),
        }
    }

    /// The state now; `armed`, `upstream` and the problems that last are read from the gateway.
    pub fn info(&self) -> GatewayInfo {
        let mut info = self.info.read().unwrap_or_else(|e| e.into_inner()).clone();
        info.problems = lock(&self.moved).clone();
        if let Some(g) = self.gateway() {
            info.armed = g.rules().len();
            info.upstream = g.upstream();
            info.problems.extend(g.problems().into_iter().filter(|p| !matches!(p, GatewayProblem::MovedAside { .. })));
        }
        info
    }

    /// Whether it is starting, running, paused or failed, without reading the gateway.
    pub fn phase(&self) -> Phase {
        self.info.read().unwrap_or_else(|e| e.into_inner()).phase.clone()
    }

    /// The running gateway's shared state.
    pub fn gateway(&self) -> Option<Arc<Gateway>> {
        self.gateway.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Stops what runs and starts on `config`. The new gateway has the user's connections and
    /// rules as the one before it saved them, and a failed start leaves them saved for the next
    /// try. `on_served` gets the new handle once its servers listen (for the Claude Code engine);
    /// a gateway started in process ([`Listen::InProcess`]) has no servers, so it isn't called,
    /// and the state names the port it would listen on and no proxy.
    pub async fn start(&self, config: GatewayConfig, on_served: impl FnOnce(&GatewayHandle)) -> Result<(), GatewayFailure> {
        self.stop_servers().await;
        let (port, proxy_port, upstream) = (config.port, config.proxy_port, config.upstream.clone());
        *write(&self.info) = GatewayInfo { upstream: upstream.clone(), ..GatewayInfo::starting(port, proxy_port) };
        let started = match self.listen {
            Listen::Ports => Gateway::start(config).await.map(|handle| (handle.gateway(), Some(handle))),
            Listen::InProcess => Gateway::new(&config).map(|gateway| (gateway, None)),
        };
        let (gateway, handle) = match started {
            Ok(started) => started,
            Err(e) => {
                let why = GatewayFailure::from(&e);
                *write(&self.info) = GatewayInfo { phase: Phase::Failed(why.clone()), upstream, ..GatewayInfo::starting(port, proxy_port) };
                return Err(why);
            }
        };
        lock(&self.moved).extend(gateway.problems().into_iter().filter(|p| matches!(p, GatewayProblem::MovedAside { .. })));
        let (port, proxy_port) = match &handle {
            Some(handle) => {
                on_served(handle);
                (handle.addr().port(), handle.proxy_addr().map(|a| a.port()))
            }
            None => (port, None),
        };
        let info = GatewayInfo { phase: Phase::Running, upstream, ..GatewayInfo::starting(port, proxy_port) };
        *write(&self.gateway) = Some(gateway);
        let served = handle.is_some();
        *self.slot.lock().await = handle;
        *write(&self.info) = info;
        if served {
            self.watch();
        }
        Ok(())
    }

    /// Notices a server stopping on its own: the other one goes down too, and the state says why.
    fn watch(&self) {
        let cancel = CancellationToken::new();
        if let Some(old) = self.watcher.lock().unwrap_or_else(|e| e.into_inner()).replace(cancel.clone()) {
            old.cancel();
        }
        let (slot, gateway, info) = (self.slot.clone(), self.gateway.clone(), self.info.clone());
        tokio::spawn(async move {
            let reason = {
                let guard = slot.lock().await;
                let Some(handle) = guard.as_ref() else { return };
                tokio::select! {
                    reason = handle.stopped() => reason,
                    () = cancel.cancelled() => return,
                }
            };
            write(&gateway).take();
            let handle = slot.lock().await.take();
            if let Some(h) = handle {
                h.shutdown().await;
            }
            let mut info = write(&info);
            info.phase = Phase::Failed(GatewayFailure::Other(reason));
            info.armed = 0;
        });
    }

    /// Takes the gateway down and records `phase` (paused, or why it stopped).
    pub async fn stop(&self, phase: Phase) {
        self.stop_servers().await;
        let mut info = write(&self.info);
        info.phase = phase;
        info.armed = 0;
    }

    async fn stop_servers(&self) {
        if let Some(w) = self.watcher.lock().unwrap_or_else(|e| e.into_inner()).take() {
            w.cancel();
        }
        write(&self.gateway).take();
        let handle = self.slot.lock().await.take();
        if let Some(h) = handle {
            h.shutdown().await;
        }
    }

    /// The user's rules (not those a chat turn armed for itself): the running gateway's, or,
    /// while none runs (paused, failed, between restarts), the ones `gateway.json` holds, which
    /// the next start brings back. Reads the file then, so not for a caller that polls.
    pub fn user_rules(&self) -> Vec<Rule> {
        match self.gateway() {
            Some(g) => g.user_rules(),
            None => mirage_gateway::saved_rules(&self.home),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
