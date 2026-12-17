//! Starting a gateway's two servers and stopping them: [`Gateway::start`] and the
//! [`GatewayHandle`] it returns.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::{oneshot, watch};

use super::{Gateway, GatewayConfig, StartError};

/// A running gateway: the API gateway and (optionally) the HTTPS proxy, sharing one [`Gateway`].
///
/// Derefs to the [`Gateway`], so `handle.arm(…)`, `handle.subscribe()` and the rest work on it.
pub struct GatewayHandle {
    gateway: Arc<Gateway>,
    addr: SocketAddr,
    proxy_addr: Option<SocketAddr>,
    shutdown: watch::Sender<bool>,
    stopped: watch::Receiver<Option<String>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    /// Fires when the proxy's runtime, and every tunnel on it, has ended.
    proxy_done: Option<oneshot::Receiver<()>>,
}

impl std::ops::Deref for GatewayHandle {
    type Target = Gateway;

    fn deref(&self) -> &Gateway {
        &self.gateway
    }
}

impl Gateway {
    /// Start the API gateway on the current tokio runtime, and the HTTPS proxy on a runtime of its
    /// own on the `mirage-proxy` thread (dropping that runtime is what ends its tunnels).
    ///
    /// Both listeners are bound before this returns, so a busy port is an error here (once
    /// `mirage_core::os::listen` has given it half a second to come free). The proxy
    /// listens on loopback only, whatever `host` says: an open forward proxy that decrypts TLS
    /// and serves planted pages must never be reachable from another machine.
    ///
    /// The saved file is read last (`Gateway::new`), once both ports are bound and the CA is loaded:
    /// reading it can move a damaged `gateway.json` aside, and a start that then failed would take
    /// the report of that move with it.
    pub async fn start(config: GatewayConfig) -> Result<GatewayHandle, StartError> {
        if config.token.is_empty() {
            return Err(StartError::NoToken);
        }
        let bind = |addr: String| async move { mirage_core::os::listen(&addr).await.map_err(|source| StartError::Bind { addr, source }) };
        let host = if config.host.contains(':') && !config.host.starts_with('[') { format!("[{}]", config.host) } else { config.host.clone() };
        let listener = bind(format!("{host}:{}", config.port)).await?;
        let addr = listener.local_addr().map_err(|source| StartError::Bind { addr: host.clone(), source })?;
        let proxy = match config.proxy_port {
            Some(port) => {
                let ca = crate::ca::load_or_create(&crate::ca::ca_dir(&config.home))?;
                let at = format!("127.0.0.1:{port}");
                let failed = |source| StartError::Bind { addr: at.clone(), source };
                // Non-blocking already, as the proxy needs it.
                let listener = mirage_core::os::listen(&at).await.and_then(tokio::net::TcpListener::into_std).map_err(failed)?;
                let proxy_addr = listener.local_addr().map_err(failed)?;
                Some((listener, proxy_addr, ca))
            }
            None => None,
        };
        let gateway = Gateway::new(&config)?;
        if let Some((_, proxy_addr, ca)) = &proxy {
            gateway.set_proxy(format!("http://127.0.0.1:{}", proxy_addr.port()), ca.cert_path.clone());
        }

        let (shutdown, signal) = watch::channel(false);
        let (stop_tx, stopped) = watch::channel(None);
        let stop_tx = Arc::new(stop_tx);
        let wait = move |mut rx: watch::Receiver<bool>| async move {
            let _ = rx.wait_for(|stop| *stop).await;
        };
        let mut tasks = Vec::new();

        let app = crate::server::router(gateway.clone());
        let server = axum::serve(listener, app).with_graceful_shutdown(wait(signal.clone()));
        let stop = stop_tx.clone();
        tasks.push(tokio::spawn(async move {
            let reason = match server.await {
                Ok(()) => "the API gateway stopped".to_string(),
                Err(e) => format!("the API gateway stopped: {e}"),
            };
            stop.send_if_modified(|s| s.is_none() && s.replace(reason).is_none());
        }));

        let mut proxy_addr = None;
        let mut proxy_done = None;
        if let Some((listener, at, ca)) = proxy {
            proxy_addr = Some(at);
            let (ready_tx, ready) = oneshot::channel();
            let (done_tx, done) = oneshot::channel();
            let (gw, shutdown_signal, stop) = (gateway.clone(), wait(signal.clone()), stop_tx.clone());
            // The proxy runs on a runtime of its own: hudsucker spawns each CONNECT tunnel as a
            // task it doesn't track, and dropping the runtime is what ends them on shutdown.
            let thread = std::thread::Builder::new().name("mirage-proxy".into()).spawn(move || {
                let reason = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("mirage-proxy").enable_all().build() {
                    Ok(rt) => {
                        let reason = rt.block_on(async move {
                            let built = tokio::net::TcpListener::from_std(listener).map_err(|e| e.to_string()).and_then(|l| crate::proxy::build(gw, l, ca, shutdown_signal).map_err(|e| e.to_string()));
                            let proxy = match built {
                                Ok(p) => {
                                    let _ = ready_tx.send(Ok(()));
                                    p
                                }
                                Err(e) => {
                                    let _ = ready_tx.send(Err(e.clone()));
                                    return format!("the HTTPS proxy stopped: {e}");
                                }
                            };
                            match proxy.start().await {
                                Ok(()) => "the HTTPS proxy stopped".to_string(),
                                Err(e) => format!("the HTTPS proxy stopped: {e}"),
                            }
                        });
                        rt.shutdown_timeout(std::time::Duration::from_secs(1));
                        reason
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.to_string()));
                        format!("the HTTPS proxy stopped: {e}")
                    }
                };
                stop.send_if_modified(|s| s.is_none() && s.replace(reason).is_none());
                let _ = done_tx.send(());
            });
            if let Err(e) = thread {
                return Err(StartError::Proxy(e.to_string()));
            }
            match ready.await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => return Err(StartError::Proxy(e)),
                Err(_) => return Err(StartError::Proxy("the proxy thread ended before it started".into())),
            }
            proxy_done = Some(done);
        }
        Ok(GatewayHandle { gateway, addr, proxy_addr, shutdown, stopped, tasks, proxy_done })
    }
}

impl GatewayHandle {
    /// The shared state, for code that outlives the handle.
    pub fn gateway(&self) -> Arc<Gateway> {
        self.gateway.clone()
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn proxy_addr(&self) -> Option<SocketAddr> {
        self.proxy_addr
    }

    pub fn ca_cert(&self) -> Option<PathBuf> {
        self.gateway.proxy().1
    }

    /// Resolves when a server stops on its own (not through [`GatewayHandle::shutdown`]), with why.
    pub async fn stopped(&self) -> String {
        let mut rx = self.stopped.clone();
        match rx.wait_for(Option::is_some).await {
            Ok(reason) => reason.clone().unwrap_or_default(),
            Err(_) => "the gateway shut down".into(),
        }
    }

    /// Stop both servers: no new connections, API requests in flight finish, and the proxy's
    /// open tunnels close, so nothing planted is served once this returns. Real pages still being
    /// recorded on the side get a few seconds to land in their webs' logs and snapshots first.
    pub async fn shutdown(self) {
        let left = self.gateway.settle(None, std::time::Duration::from_secs(5)).await;
        if left > 0 {
            tracing::warn!("{left} real pages the model read were still being recorded at shutdown; their webs' logs lack them");
        }
        let _ = self.shutdown.send(true);
        for task in self.tasks {
            let _ = task.await;
        }
        if let Some(done) = self.proxy_done {
            let _ = done.await;
        }
    }
}
