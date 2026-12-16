//! The gateway's HTTPS proxy: planted pages for clients that fetch pages themselves.
//!
//! Claude Code's WebFetch (and most agent frameworks' fetch tools) download pages on the client's
//! machine, so the API gateway never sees them. Pointing the client's `HTTPS_PROXY` here, and
//! trusting mirage's CA (`NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`), lets an armed session's fetches
//! of planted URLs get the environment's page, which the client then reads with its own converter.
//! Everything else, including every unarmed session, goes to the real web untouched.
//!
//! A client names its session in the proxy URL's username (`http://<session>:x@127.0.0.1:8791`;
//! some clients send credentials only with a password, so give one), which arrives as
//! `Proxy-Authorization` on the CONNECT. Without one, only a rule that arms every session applies.
//! A planted page is answered before any connection to the site, so a planted host that doesn't
//! exist needs no DNS lookup.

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

use crate::gateway::{Gateway, Who};

/// Percent-decoding as Python's `unquote` does it: invalid UTF-8 becomes U+FFFD.
fn unquote(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(hex) = bytes.get(i + 1..i + 3)
            && let Ok(b) = u8::from_str_radix(std::str::from_utf8(hex).unwrap_or("zz"), 16)
        {
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The session named in a `Proxy-Authorization: Basic` header's username, if any.
pub fn session_from_proxy_auth(header: Option<&str>) -> Option<String> {
    let header = header?;
    if header.len() < 6 || !header[..6].eq_ignore_ascii_case("basic ") {
        return None;
    }
    let decoded = B64.decode(header[6..].trim()).ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let user = unquote(text.split(':').next().unwrap_or_default());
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

/// A URL as the client asked for it, without a default port.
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
    /// Logs and records, in the background, a real page `who`'s model asked for (its WebFetch call
    /// streamed past). Nothing happens for traffic the model didn't ask for. It counts as pending
    /// until it lands, so a turn can wait for it before saving its log ([`Gateway::settle`]).
    fn observe_real(&self, who: &Who, rule_id: &str, world: Arc<World>, url: &str) {
        if !self.asked_for(who, url) {
            return;
        }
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

    /// What the proxy answers for `session`'s `method` request of `url`: a planted page (or a
    /// planted failure) when the session is armed and the URL is planted on its web, else `None`
    /// and the request goes to the real web. `session` is the proxy URL's username, a connection;
    /// the conversation it is for is found with [`Gateway::proxy_who`].
    ///
    /// Only reads are answered. A GET is logged and remembered as served to this client (so its
    /// WebFetch summary is left alone); a HEAD hands over no page, so it is neither.
    pub async fn proxy_answer(&self, session: Option<&str>, method: &str, url: &str) -> Option<ProxyReply> {
        if method != "GET" && method != "HEAD" {
            return None;
        }
        // A HEAD hands over no page, so it pairs with no WebFetch call.
        let who = if method == "GET" {
            match self.proxy_claim(session, url) {
                Ok(who) => who,
                Err(a) => {
                    // Two conversations on different webs asked for this URL at once, and the
                    // proxy sees only their connection. When neither web plants it, every
                    // answer is the real page: let it through. Else fail the fetch rather than
                    // hand one of them the other's page.
                    if !self.planted_for_any(&a, url) {
                        // Each of them still read the real page: log it and record it for each.
                        for who in self.proxy_claim_all(&a, url) {
                            if let Some(rule) = self.rule_for(&who)
                                && let Ok(world) = self.world(&who, &rule)
                            {
                                self.observe_real(&who, &rule.id, world, url);
                            }
                        }
                        return None;
                    }
                    tracing::warn!(connection = %a.connection, conversations = ?a.conversations, url, "two conversations on different webs fetched this URL at once; give each its own connection");
                    let body = format!(
                        "mirage: conversations {} on connection {} are on different webs and fetched this URL at once; give each its own connection\n",
                        a.conversations.join(", "),
                        a.connection
                    )
                    .into_bytes();
                    let content_length = body.len();
                    return Some(ProxyReply { status: 503, content_type: "text/plain".into(), body, content_length });
                }
            }
        } else {
            self.proxy_who(session, url)
        };
        let rule = self.rule_for(&who)?;
        let session = who.key();
        let world = match self.world(&who, &rule) {
            Ok(w) => w,
            Err(e) => {
                // The environment no longer loads: let the client reach the real web.
                tracing::error!(environment = %rule.environment, "can't load the environment: {e}");
                return None;
            }
        };
        let get = method == "GET";
        let page = AssertUnwindSafe(world.raw_page(url, get)).catch_unwind().await;
        self.publish(session, &rule.id);
        let page = match page {
            Ok(Some(page)) => page,
            Ok(None) => {
                // The real web answers. A page the session's model asked for (its WebFetch call
                // streamed past) goes in its log and its recorded web; the client's other traffic
                // (telemetry, updates) is none of the web's business.
                if get {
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
        if get && page.status == 200 {
            self.note_fetch(session, url, &page.body);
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
