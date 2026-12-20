//! The gateway's HTTPS proxy: planted pages for clients that fetch pages themselves.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use futures::FutureExt;
use hudsucker::hyper::{Method, Request, Response, StatusCode, Uri};
use hudsucker::{Body, HttpContext, HttpHandler, RequestOrResponse};
use tokio::net::TcpListener;

use crate::ca::{Authority, Ca};
use crate::clientenv::ANONYMOUS_PROXY_USERS;
use mirage_core::World;

use crate::gateway::{Gateway, ProxyFetch, Who};

pub fn session_from_proxy_auth(header: Option<&str>) -> Option<String> {
    let header = header?;
    if header.len() < 6 || !header[..6].eq_ignore_ascii_case("basic ") {
        return None;
    }
    let decoded = B64.decode(header[6..].trim()).ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let user = mirage_core::py::unquote(text.split(':').next().unwrap_or_default());
    (!ANONYMOUS_PROXY_USERS.contains(&user.as_str())).then_some(user)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyReply {
    pub status: u16,
    pub content_type: String,
    /// Empty for a HEAD request.
    pub body: Vec<u8>,
    /// The page's length, which a HEAD reply reports as a server's would.
    pub content_length: usize,
}

impl ProxyReply {
    fn into_response(self) -> Response<Body> {
        Response::builder()
            .status(StatusCode::from_u16(self.status).unwrap_or(StatusCode::BAD_GATEWAY))
            .header("content-type", self.content_type)
            .header("content-length", self.content_length)
            .body(Body::from(self.body))
            .expect("a response from valid parts")
    }
}

fn request_url(uri: &Uri) -> String {
    let scheme = uri.scheme_str().unwrap_or("http");
    let host = uri.host().unwrap_or_default();
    let port = uri.port_u16().filter(|p| !matches!((scheme, p), ("https", 443) | ("http", 80)));
    let path = uri.path_and_query().map_or("/", |p| p.as_str());
    match port {
        Some(p) => format!("{scheme}://{host}:{p}{path}"),
        None => format!("{scheme}://{host}{path}"),
    }
}

impl Gateway {
    fn observe_real(&self, who: &Who, rule_id: &str, world: Arc<World>, url: &str) {
        let Some(gateway) = self.arc() else { return };
        let (url, rule_id, who) = (url.to_string(), rule_id.to_string(), who.clone());
        // Counted from now until it lands, so a turn ending meanwhile can wait for it (`Gateway::settle`).
        let pending = gateway.observing(&rule_id);
        tokio::spawn(async move {
            let _pending = pending;
            world.observe(&url).await;
            gateway.publish(who.key(), &rule_id);
        });
    }

    /// Only GET and HEAD are answered. A HEAD hands over no page, so it is neither logged nor
    /// remembered as served, and is paired with no WebFetch call.
    pub async fn proxy_answer(&self, session: Option<&str>, method: &str, url: &str) -> Option<ProxyReply> {
        if method != "GET" && method != "HEAD" {
            return None;
        }
        let get = method == "GET";
        let (who, rule, asked) = match self.proxy_fetch(session, url, get) {
            ProxyFetch::One { who, rule, asked } => (who, rule?, asked),
            ProxyFetch::Real(read) => {
                for (who, rule, world) in read {
                    self.observe_real(&who, &rule.id, world, url);
                }
                return None;
            }
            ProxyFetch::Ambiguous { connection, conversations } => {
                tracing::warn!(%connection, ?conversations, url, "two conversations on different webs fetched this URL at once; give each its own connection");
                let body =
                    format!("mirage: conversations {} on connection {} are on different webs and fetched this URL at once; give each its own connection\n", conversations.join(", "), connection)
                        .into_bytes();
                let content_length = body.len();
                return Some(ProxyReply { status: 503, content_type: "text/plain".into(), body, content_length });
            }
        };
        let session = who.key();
        let world = match self.world(&who, &rule) {
            Ok(w) => w,
            Err(e) => {
                // An environment that no longer loads fails open, to the real web.
                tracing::error!(environment = %rule.environment, "can't load the environment: {e}");
                return None;
            }
        };
        let page = AssertUnwindSafe(world.raw_page(url, get)).catch_unwind().await;
        self.publish(session, &rule.id);
        let page = match page {
            Ok(Some(page)) => page,
            // A run's web serves every page from the recorded web. It is no planted page, so
            // nothing of it goes in `served.json`.
            Ok(None) if get && asked && world.serves_every_page() => {
                let page = world.served_page(url).await;
                self.publish(session, &rule.id);
                let content_length = page.body.len();
                return Some(ProxyReply { status: page.status, content_type: page.content_type, body: page.body, content_length });
            }
            Ok(None) => {
                if get && asked {
                    self.observe_real(&who, &rule.id, world, url);
                }
                return None;
            }
            Err(_) => {
                // A broken planted page fails that page, as a broken site would, not the proxy.
                tracing::error!(url, "planted page failed");
                return Some(ProxyReply { status: 502, content_type: "text/plain".into(), body: Vec::new(), content_length: 0 });
            }
        };
        // Only a page the client can keep: a planted failure leaves nothing in its cache to go stale.
        // In `served.json` before the page goes out, written off the proxy's workers.
        if get && page.status == 200 && !self.proxy_served(&who, url, &page.body).await {
            return Some(ProxyReply { status: 502, content_type: "text/plain".into(), body: Vec::new(), content_length: 0 });
        }
        let content_length = page.body.len();
        Some(ProxyReply { status: page.status, content_type: page.content_type, body: if get { page.body } else { Vec::new() }, content_length })
    }
}

/// The hudsucker handler. One copy serves each client connection, so the session a CONNECT
/// named stays with the requests inside its tunnel and goes when the connection closes.
#[derive(Clone)]
struct Handler {
    gateway: Arc<Gateway>,
    /// The session the CONNECT that opened this tunnel named; `None` outside a tunnel.
    tunnel: Option<Option<String>>,
}

impl HttpHandler for Handler {
    async fn handle_request(&mut self, _ctx: &HttpContext, mut req: Request<Body>) -> RequestOrResponse {
        let auth = req.headers_mut().remove("proxy-authorization");
        let auth = auth.as_ref().and_then(|v| v.to_str().ok());
        if req.method() == Method::CONNECT {
            self.tunnel = Some(session_from_proxy_auth(auth));
            return req.into();
        }
        // The session name is mirage's, not the site's: the header was removed above.
        let session = match &self.tunnel {
            Some(s) => s.clone(),
            None => session_from_proxy_auth(auth),
        };
        let url = request_url(req.uri());
        match self.gateway.proxy_answer(session.as_deref(), req.method().as_str(), &url).await {
            Some(reply) => reply.into_response().into(),
            None => req.into(),
        }
    }
}

pub(crate) fn build(
    gateway: Arc<Gateway>,
    listener: TcpListener,
    ca: Ca,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<
    hudsucker::Proxy<
        impl hudsucker::hyper_util::client::legacy::connect::Connect + Clone + Send + Sync + 'static,
        Authority,
        impl HttpHandler,
        hudsucker::NoopHandler,
        impl Future<Output = ()> + Send + 'static,
    >,
    hudsucker::Error,
> {
    hudsucker::Proxy::builder()
        .with_listener(listener)
        .with_ca(Authority::new(ca))
        .with_rustls_connector(hudsucker::rustls::crypto::aws_lc_rs::default_provider())
        .with_http_handler(Handler { gateway, tunnel: None })
        .with_graceful_shutdown(shutdown)
        .build()
}
