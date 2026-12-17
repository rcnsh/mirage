//! The gateway's life in the app: started at launch (when Settings says so), paused and resumed
//! from the menu bar, restarted when a port or the upstream changes, and stopped on quit. A
//! server that stops on its own is noticed, so the top bar and the menu bar can say why.

use std::sync::{Arc, Mutex, RwLock};

use mirage_gateway::{Gateway, GatewayConfig, GatewayHandle, GatewayProblem, Rule, StartError};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    Starting,
    Running,
    /// Stopped on purpose: paused from the menu bar, or not started at launch.
    Paused,
    /// It couldn't start, or a server stopped on its own; the message says why.
    Failed(String),
}

/// The gateway's state as the top bar and the menu bar show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayInfo {
    pub phase: Phase,
    /// The port it listens on (or would).
    pub port: u16,
    pub proxy_port: Option<u16>,
    /// Rules armed now.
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

/// Why a start failed, in words the top bar can show.
pub fn start_error(e: &StartError) -> String {
    match e {
        StartError::Bind { addr, source } if source.kind() == std::io::ErrorKind::AddrInUse => {
            let port = addr.rsplit(':').next().unwrap_or(addr);
            format!("port {port} is in use")
        }
        StartError::Bind { addr, source } => format!("can't listen on {addr}: {source}"),
        other => other.to_string(),
    }
}

/// The running gateway, if any, and its state.
pub struct Supervisor {
    slot: Arc<tokio::sync::Mutex<Option<GatewayHandle>>>,
    gateway: Arc<RwLock<Option<Arc<Gateway>>>>,
    info: Arc<RwLock<GatewayInfo>>,
    watcher: Mutex<Option<CancellationToken>>,
    /// The user's rules while no gateway runs (paused, failed, between restarts), to arm on the next start.
    kept: Arc<Mutex<Vec<Rule>>>,
    /// Each `gateway.json` a start since launch moved aside, kept across restarts: the gateway
    /// that moved it reports it only while it runs.
    moved: Mutex<Vec<GatewayProblem>>,
}

fn write<T>(lock: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(|e| e.into_inner())
}

impl Supervisor {
    pub fn new(port: u16, proxy_port: Option<u16>) -> Supervisor {
        Supervisor {
            slot: Arc::default(),
            gateway: Arc::default(),
            info: Arc::new(RwLock::new(GatewayInfo::starting(port, proxy_port))),
            watcher: Mutex::new(None),
            kept: Arc::default(),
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

    /// The running gateway's shared state.
    pub fn gateway(&self) -> Option<Arc<Gateway>> {
        self.gateway.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Stops what runs and starts on `config`, arming the user's rules again (those of the gateway
    /// it replaces, or kept from the last one to run). A failed start keeps them for the next try.
    /// `on_started` gets the new handle (for the Claude Code engine).
    pub async fn start(&self, config: GatewayConfig, on_started: impl FnOnce(&GatewayHandle)) -> Result<(), String> {
        self.stop_servers().await;
        let rearm = lock(&self.kept).clone();
        let (port, proxy_port, upstream) = (config.port, config.proxy_port, config.upstream.clone());
        *write(&self.info) = GatewayInfo { upstream: upstream.clone(), ..GatewayInfo::starting(port, proxy_port) };
        let handle = match Gateway::start(config).await {
            Ok(h) => h,
            Err(e) => {
                let why = start_error(&e);
                *write(&self.info) = GatewayInfo { phase: Phase::Failed(why.clone()), upstream, ..GatewayInfo::starting(port, proxy_port) };
                return Err(why);
            }
        };
        lock(&self.moved).extend(handle.gateway().problems().into_iter().filter(|p| matches!(p, GatewayProblem::MovedAside { .. })));
        for r in rearm {
            let _ = handle.arm(&r.environment, r.variant, r.session.as_deref(), None);
        }
        lock(&self.kept).clear();
        on_started(&handle);
        let info = GatewayInfo { phase: Phase::Running, upstream, ..GatewayInfo::starting(handle.addr().port(), handle.proxy_addr().map(|a| a.port())) };
        *write(&self.gateway) = Some(handle.gateway());
        *self.slot.lock().await = Some(handle);
        *write(&self.info) = info;
        self.watch();
        Ok(())
    }

    /// Notices a server stopping on its own: the other one goes down too, and the state says why.
    fn watch(&self) {
        let cancel = CancellationToken::new();
        if let Some(old) = self.watcher.lock().unwrap_or_else(|e| e.into_inner()).replace(cancel.clone()) {
            old.cancel();
        }
        let (slot, gateway, info, kept) = (self.slot.clone(), self.gateway.clone(), self.info.clone(), self.kept.clone());
        tokio::spawn(async move {
            let reason = {
                let guard = slot.lock().await;
                let Some(handle) = guard.as_ref() else { return };
                tokio::select! {
                    reason = handle.stopped() => reason,
                    () = cancel.cancelled() => return,
                }
            };
            keep(&gateway, &kept);
            let handle = slot.lock().await.take();
            if let Some(h) = handle {
                h.shutdown().await;
            }
            let mut info = write(&info);
            info.phase = Phase::Failed(reason);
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
        keep(&self.gateway, &self.kept);
        let handle = self.slot.lock().await.take();
        if let Some(h) = handle {
            h.shutdown().await;
        }
    }

    /// The user's rules (not those a chat turn armed for itself): the running gateway's, or those
    /// kept for the next start.
    pub fn user_rules(&self) -> Vec<Rule> {
        match self.gateway() {
            Some(g) => user_rules(&g),
            None => lock(&self.kept).clone(),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn user_rules(g: &Gateway) -> Vec<Rule> {
    g.rules().into_iter().filter(|r| r.owner.is_none()).collect()
}

/// Takes the gateway out of service, keeping its user rules for the next start.
fn keep(gateway: &RwLock<Option<Arc<Gateway>>>, kept: &Mutex<Vec<Rule>>) {
    if let Some(g) = write(gateway).take() {
        *lock(kept) = user_rules(&g);
    }
}
