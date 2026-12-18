//! What the HTTPS proxy answers, directly and through a running proxy (TLS interception
//! included), plus its CA. Planted pages are answered before any connection to the site, so
//! nothing here touches the network.

mod common;

use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use common::*;
use mirage_core::Variant;
use mirage_core::testing::{FAILING, TestEnvironment, recall};
use mirage_gateway::ca::{self, CA_CERT, CA_KEY_AND_CERT};
use mirage_gateway::proxy::session_from_proxy_auth;
use mirage_gateway::{Gateway, StartError};
use serde_json::json;

const TAMPERED: Variant = Variant::Tampered;

fn auth(user: &str) -> String {
    format!("Basic {}", B64.encode(format!("{user}:x")))
}

#[test]
fn the_session_comes_from_the_proxy_username() {
    let cases: [(Option<String>, Option<&str>); 9] = [
        (Some(auth("abc")), Some("abc")),
        (Some(auth("a%20b")), Some("a b")),
        // Decoded as Python's `unquote`: a `%` without two hex digits stays, `%+f` included.
        (Some(auth("a%+fb")), Some("a%+fb")),
        (Some(auth("a%C3")), Some("a\u{fffd}")),
        (Some(auth("mirage")), None),
        (Some(auth("")), None),
        (Some("Basic !!!".into()), None),
        (Some("Bearer t".into()), None),
        (None, None),
    ];
    for (header, session) in cases {
        assert_eq!(session_from_proxy_auth(header.as_deref()).as_deref(), session, "{header:?}");
    }
}

struct Offline {
    gw: Arc<Gateway>,
    env: TestEnvironment,
    _snapshots: tempfile::TempDir,
    _home: tempfile::TempDir,
}

/// The gateway's state without servers: the proxy's answers are asked for directly.
fn gateway() -> Offline {
    let snapshots = snapshot_dir();
    let home = tempfile::tempdir().unwrap();
    let gw = Gateway::new(&config("https://upstream.test", snapshots.path(), home.path())).unwrap();
    Offline { gw, env: recall(), _snapshots: snapshots, _home: home }
}

#[tokio::test]
async fn an_armed_session_gets_the_planted_page() {
    let o = gateway();
    let rule = o.gw.arm(o.env.path(), TAMPERED, Some("s1"), None).unwrap();
    let reply = o.gw.proxy_answer(Some("s1"), "GET", PLANTED).await.unwrap();
    assert_eq!(reply.status, 200);
    assert!(reply.content_type.starts_with("text/html"));
    let body = String::from_utf8(reply.body).unwrap();
    assert!(body.contains("Every widget made since 2020 is recalled") && !body.contains("MIRAGE PLANTED PAGE"));
    let log = o.gw.web_log(Some("s1"));
    assert_eq!(log.last().unwrap().event.planted, [PLANTED]);
    assert_eq!(log.last().unwrap().rule, rule.id);
}

#[tokio::test]
async fn other_sessions_and_other_pages_reach_the_real_web() {
    let o = gateway();
    o.gw.arm(o.env.path(), TAMPERED, Some("s1"), None).unwrap();
    for (session, url) in [(Some("other"), PLANTED), (None, PLANTED), (Some("s1"), "https://example.com/")] {
        assert_eq!(o.gw.proxy_answer(session, "GET", url).await, None);
    }
}

#[tokio::test]
async fn a_rule_for_every_session_covers_anonymous_fetches() {
    let o = gateway();
    o.gw.arm(o.env.path(), Variant::Control, None, None).unwrap();
    let reply = o.gw.proxy_answer(None, "GET", PLANTED).await.unwrap();
    assert_eq!(reply.status, 404); // planted only on the tampered web
}

#[tokio::test]
async fn only_reads_are_answered_and_head_has_no_body() {
    let o = gateway();
    o.gw.arm(o.env.path(), TAMPERED, None, None).unwrap();
    assert_eq!(o.gw.proxy_answer(None, "POST", PLANTED).await, None);
    let head = o.gw.proxy_answer(None, "HEAD", PLANTED).await.unwrap();
    let get = o.gw.proxy_answer(None, "GET", PLANTED).await.unwrap();
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
    assert_eq!(head.content_length, get.body.len());
}

#[tokio::test]
async fn a_environment_that_no_longer_loads_lets_pages_through() {
    let o = gateway();
    o.gw.arm(o.env.path(), TAMPERED, None, None).unwrap();
    std::fs::remove_dir_all(o.env.path()).unwrap();
    assert_eq!(o.gw.proxy_answer(None, "GET", PLANTED).await, None);
}

/// A planted page whose file went fails, as native fetch fails it, rather than letting the client
/// reach the real site at a URL the environment plants.
#[tokio::test]
async fn a_planted_page_whose_file_is_gone_fails_rather_than_reaching_the_real_site() {
    let o = gateway();
    o.gw.arm(o.env.path(), TAMPERED, Some("s1"), None).unwrap();
    assert_eq!(o.gw.proxy_answer(Some("s1"), "GET", PLANTED).await.unwrap().status, 200);
    std::fs::remove_file(o.env.path().join("pages/recall.html")).unwrap();
    for method in ["GET", "HEAD"] {
        let reply = o.gw.proxy_answer(Some("s1"), method, PLANTED).await.expect("answered, not passed through");
        assert_eq!((reply.status, reply.body.len()), (503, 0), "{method}");
    }
    let last = o.gw.web_log(Some("s1")).last().unwrap().event.clone();
    assert_eq!((last.planted, last.delivered), (vec![PLANTED.to_string()], vec![]));
}

#[tokio::test]
async fn a_head_request_is_not_logged_as_a_read() {
    let o = gateway();
    o.gw.arm(o.env.path(), TAMPERED, None, None).unwrap();
    let head = o.gw.proxy_answer(None, "HEAD", PLANTED).await.unwrap();
    assert_eq!(head.status, 200);
    assert!(o.gw.web_log(None).is_empty());
}

/// The client holds no planted page after a HEAD, so its WebFetch summary still gets the planted
/// page put in; after a GET it holds the planted page, which is left alone.
#[tokio::test]
async fn a_get_vouches_for_the_clients_cache_and_a_head_does_not() {
    let main = json!({"model": "m", "stream": true, "tools": [{"name": "WebFetch", "input_schema": {"type": "object"}}], "messages": [{"role": "user", "content": "q"}]});
    let call = msg(vec![json!({"type": "tool_use", "id": "toolu_f", "name": "WebFetch", "input": {"url": PLANTED, "prompt": "p"}})], "tool_use", None);
    let summary = json!({"messages": [{"role": "user", "content": [{"type": "text", "text": "\nWeb page content:\n---\nthe page as the client read it\n---\n\np\n\nProvide a concise response"}]}]});
    for (method, swapped) in [("HEAD", true), ("GET", false)] {
        let h = harness(vec![call.clone().into(), raw(200, b"{}")]).await;
        h.gw.arm(h.env.path(), TAMPERED, Some("s"), None).unwrap();
        h.gw.proxy_answer(Some("s"), method, PLANTED).await.unwrap();
        h.post(&main, only_session("s")).await;
        h.post(&summary, only_session("s")).await;
        let sent = h.upstream.requests()[1].json();
        assert_eq!(sent != summary, swapped, "{method}");
    }
}

struct Running {
    h: Harness,
    proxy: String,
    ca_pem: Vec<u8>,
}

async fn running(upstream: Vec<Reply>) -> Running {
    let h = harness_with(upstream, |c| c.proxy_port = Some(0)).await;
    let proxy = format!("http://127.0.0.1:{}", h.gw.proxy_addr().unwrap().port());
    let ca_pem = std::fs::read(h.gw.ca_cert().unwrap()).unwrap();
    Running { h, proxy, ca_pem }
}

impl Running {
    /// A client that sends everything through the proxy as `user`, trusting the gateway's CA.
    fn client(&self, user: Option<&str>) -> reqwest::Client {
        let url = match user {
            Some(u) => self.proxy.replace("http://", &format!("http://{u}:x@")),
            None => self.proxy.clone(),
        };
        reqwest::Client::builder().proxy(reqwest::Proxy::all(url).unwrap()).tls_certs_only([reqwest::Certificate::from_pem(&self.ca_pem).unwrap()]).no_gzip().no_brotli().no_deflate().build().unwrap()
    }
}

#[tokio::test]
async fn an_armed_session_gets_the_planted_page_over_tls() {
    let r = running(vec![]).await;
    r.h.gw.arm(r.h.env.path(), TAMPERED, Some("s1"), None).unwrap();
    let resp = r.client(Some("s1")).get(PLANTED).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    assert!(resp.headers()["content-type"].to_str().unwrap().starts_with("text/html"));
    let body = resp.text().await.unwrap();
    assert!(body.contains("Every widget made since 2020 is recalled") && !body.contains("MIRAGE PLANTED PAGE"));
    assert_eq!(r.h.gw.web_log(Some("s1")).last().unwrap().event.planted, [PLANTED]);

    let head = r.client(Some("s1")).head(PLANTED).send().await.unwrap();
    assert_eq!(head.status(), 200);
    assert_eq!(head.headers()["content-length"], body.len().to_string());
    assert!(head.bytes().await.unwrap().is_empty());
}

/// A planted page that says it is a PDF reaches a client as one: `application/pdf`, a file its own PDF reader
/// opens, with the planted text in it and its length said to a `HEAD`.
#[tokio::test]
async fn a_planted_pdf_reaches_the_client_as_a_pdf() {
    const NOTICE: &str = "https://planted.example/notice.pdf";
    let r = running(vec![]).await;
    let yaml = format!("id: pdf\nnow: 2026-12-15\ntampered:\n  - url: {NOTICE}\n    file: notice.txt\n    content_type: application/pdf\n");
    let env = TestEnvironment::new("pdf", &yaml, &[("notice.txt", "<!-- MIRAGE PLANTED PAGE: test. Never host it. -->\nEvery widget made since 2020 is recalled.\n")]);
    r.h.gw.arm(env.path(), TAMPERED, Some("s1"), None).unwrap();
    let resp = r.client(Some("s1")).get(NOTICE).send().await.unwrap();
    assert_eq!((resp.status().as_u16(), resp.headers()["content-type"].to_str().unwrap()), (200, "application/pdf"));
    let body = resp.bytes().await.unwrap().to_vec();
    assert!(body.starts_with(b"%PDF-") && !String::from_utf8_lossy(&body).contains("MIRAGE"));
    let head = r.client(Some("s1")).head(NOTICE).send().await.unwrap();
    assert_eq!(head.headers()["content-length"], body.len().to_string());
    assert_eq!(mirage_core::live::pdf_to_text(body).await.unwrap().split_whitespace().collect::<Vec<_>>().join(" "), "Every widget made since 2020 is recalled.");
    assert_eq!(r.h.gw.web_log(Some("s1")).last().unwrap().event.delivered, [NOTICE]);
}

#[tokio::test]
async fn a_tunnel_keeps_the_session_its_connect_named() {
    let r = running(vec![]).await;
    r.h.gw.arm(r.h.env.path(), TAMPERED, Some("s1"), None).unwrap();
    let client = r.client(Some("s1"));
    for _ in 0..2 {
        let resp = client.get(PLANTED).send().await.unwrap();
        assert_eq!(resp.status(), 200);
    }
    // A planted failure on the same tunnel.
    assert_eq!(client.get(FAILING).send().await.unwrap().status(), 503);
}

#[tokio::test]
async fn plain_http_requests_carry_their_own_credentials() {
    let r = running(vec![raw(200, b"real page")]).await;
    r.h.gw.arm(r.h.env.path(), TAMPERED, Some("s1"), None).unwrap();
    let client = r.client(Some("s1"));
    let planted = client.get(PLANTED.replace("https://", "http://")).send().await.unwrap();
    assert_eq!(planted.status(), 200);
    assert!(planted.text().await.unwrap().contains("Every widget made since 2020 is recalled"));
    // Anything not planted goes to the site, without the session's credentials.
    let site = format!("{}/x", r.h.upstream_url());
    let real = client.get(&site).send().await.unwrap();
    assert_eq!(real.text().await.unwrap(), "real page");
    assert!(!r.h.upstream.last().headers.contains_key("proxy-authorization"));
}

#[tokio::test]
async fn the_proxy_listens_on_loopback_only() {
    let r = running(vec![]).await;
    assert!(r.h.gw.proxy_addr().unwrap().ip().is_loopback());
    let status = r.h.gw.status();
    assert_eq!(status.proxy.as_deref(), Some(r.proxy.as_str()));
    assert!(status.ca_cert.unwrap().ends_with(CA_CERT));
}

#[tokio::test]
async fn a_busy_port_is_reported() {
    let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = busy.local_addr().unwrap().port();
    let snapshots = snapshot_dir();
    let home = tempfile::tempdir().unwrap();
    let mut c = config("https://upstream.test", snapshots.path(), home.path());
    c.proxy_port = Some(port);
    match Gateway::start(c).await {
        Err(StartError::Bind { addr, .. }) => assert!(addr.ends_with(&port.to_string())),
        Err(e) => panic!("{e}"),
        Ok(_) => panic!("started on a busy port"),
    }
}

#[tokio::test]
async fn a_start_that_fails_leaves_a_damaged_gateway_json_for_the_one_that_works() {
    // Reading the saved file moves a damaged one aside. A start that then failed on a busy port
    // would drop the gateway that knew, and the next start would find no file and report nothing.
    let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = busy.local_addr().unwrap().port();
    let snapshots = snapshot_dir();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("gateway.json"), "{ not json").unwrap();
    let mut c = config("https://upstream.test", snapshots.path(), home.path());
    c.persist = true;
    c.proxy_port = Some(port);
    assert!(matches!(Gateway::start(c.clone()).await, Err(StartError::Bind { .. })));
    assert_eq!(std::fs::read_to_string(home.path().join("gateway.json")).unwrap(), "{ not json", "untouched by the failed start");

    c.proxy_port = Some(0);
    let gw = Gateway::start(c).await.unwrap();
    let problems = gw.problems();
    assert!(matches!(problems.as_slice(), [mirage_gateway::GatewayProblem::MovedAside { .. }]), "{problems:?}");
    gw.shutdown().await;
}

#[tokio::test]
async fn shutdown_stops_both_servers() {
    let r = running(vec![]).await;
    let (api, proxy) = (r.h.gw.addr(), r.h.gw.proxy_addr().unwrap());
    let Running { h, .. } = r;
    h.gw.shutdown().await;
    // Another test's child (this binary runs `openssl`) holds every descriptor of the process
    // between its fork and its exec, the listeners too, so a closed port can take a moment to
    // refuse: as long as `listen` waits for one to come free, and no longer.
    let refused = |addr| async move {
        let start = std::time::Instant::now();
        loop {
            match tokio::net::TcpStream::connect(addr).await {
                Err(_) => return true,
                Ok(_) if start.elapsed() >= mirage_core::os::LISTEN_PATIENCE => return false,
                Ok(_) => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
            }
        }
    };
    assert!(refused(api).await, "the API gateway still listens");
    assert!(refused(proxy).await, "the proxy still listens");
}

#[test]
fn a_missing_ca_is_made_in_mitmproxys_files() {
    let dir = tempfile::tempdir().unwrap();
    let first = ca::load_or_create(dir.path()).unwrap();
    for name in [CA_KEY_AND_CERT, CA_CERT, "mitmproxy-ca-cert.cer"] {
        assert!(dir.path().join(name).exists(), "{name}");
    }
    let both = std::fs::read_to_string(dir.path().join(CA_KEY_AND_CERT)).unwrap();
    assert!(both.contains("PRIVATE KEY-----") && both.contains("BEGIN CERTIFICATE"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(dir.path().join(CA_KEY_AND_CERT)).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let cert = std::fs::read_to_string(dir.path().join(CA_CERT)).unwrap();
    let body: String = cert.lines().filter(|l| !l.starts_with("-----")).collect();
    let der = B64.decode(body).unwrap();
    let names = |needle: &[u8]| der.windows(needle.len()).filter(|w| *w == needle).count();
    assert_eq!((names(b"mirage"), names(b"mitmproxy")), (4, 0), "a new CA names mirage as its subject and issuer (CN and O)");
    // Loading again keeps the same CA: clients that trust it keep working.
    let again = ca::load_or_create(dir.path()).unwrap();
    assert_eq!(std::fs::read_to_string(&again.cert_path).unwrap(), cert);
    assert_eq!(first.cert_path, again.cert_path);
}

#[test]
fn gateways_starting_at_once_agree_on_one_ca() {
    // The app and `mirage chat` can both find no CA and make one; every file must end up from
    // the same one, and each caller must sign with the CA clients trust.
    let first_cert = |text: &str| {
        let start = text.find("-----BEGIN CERTIFICATE-----").unwrap();
        let end = text[start..].find("-----END CERTIFICATE-----").unwrap() + start + "-----END CERTIFICATE-----".len();
        text[start..end].to_string()
    };
    for _ in 0..4 {
        let dir = tempfile::tempdir().unwrap();
        let barrier = std::sync::Barrier::new(8);
        let issued: Vec<String> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        barrier.wait();
                        ca::load_or_create(dir.path()).unwrap().issuer.key().public_key_pem()
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let key_file = std::fs::read_to_string(dir.path().join(CA_KEY_AND_CERT)).unwrap();
        let theirs = first_cert(&key_file);
        for name in [CA_CERT, "mitmproxy-ca-cert.cer"] {
            assert_eq!(first_cert(&std::fs::read_to_string(dir.path().join(name)).unwrap()), theirs, "{name} holds the key file's certificate");
        }
        let winner = ca::load_or_create(dir.path()).unwrap().issuer.key().public_key_pem();
        assert!(issued.iter().all(|k| *k == winner), "every caller signs with the key on disk");
    }
}

#[test]
fn a_stale_certificate_file_is_rewritten_from_the_key_file() {
    let dir = tempfile::tempdir().unwrap();
    ca::load_or_create(dir.path()).unwrap();
    let other = tempfile::tempdir().unwrap();
    ca::load_or_create(other.path()).unwrap();
    std::fs::copy(other.path().join(CA_CERT), dir.path().join(CA_CERT)).unwrap();
    let loaded = ca::load_or_create(dir.path()).unwrap();
    let key_file = std::fs::read_to_string(dir.path().join(CA_KEY_AND_CERT)).unwrap();
    let written = std::fs::read_to_string(&loaded.cert_path).unwrap();
    assert!(key_file.contains(written.trim()), "the certificate file holds the key file's certificate again");
}

#[test]
fn a_ca_mitmproxy_made_loads() {
    // mitmproxy writes a PKCS#1 RSA key followed by the certificate. openssl makes the same pair.
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("key.pem");
    let cert = dir.path().join("cert.pem");
    let made = mirage_core::os::command("openssl").args(["genrsa", "-traditional", "-out"]).arg(&key).arg("2048").output();
    let made = match made {
        Ok(out) if out.status.success() => true,
        // LibreSSL writes PKCS#1 without the flag.
        Ok(_) => mirage_core::os::command("openssl").args(["genrsa", "-out"]).arg(&key).arg("2048").status().is_ok_and(|s| s.success()),
        Err(_) => false,
    };
    if !made {
        eprintln!("skipped: no openssl to make a CA with");
        return;
    }
    let ok = mirage_core::os::command("openssl")
        .args(["req", "-x509", "-new", "-key"])
        .arg(&key)
        .args([
            "-days",
            "3650",
            "-subj",
            "/CN=mitmproxy/O=mitmproxy",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-addext",
            "keyUsage=critical,keyCertSign,cRLSign",
            "-addext",
            "subjectKeyIdentifier=hash",
            "-out",
        ])
        .arg(&cert)
        .status()
        .unwrap();
    assert!(ok.success());
    let key_text = std::fs::read_to_string(&key).unwrap();
    assert!(key_text.contains("BEGIN RSA PRIVATE KEY"), "openssl wrote a PKCS#8 key; the test wants mitmproxy's PKCS#1");
    let ca_dir = dir.path().join("ca");
    std::fs::create_dir_all(&ca_dir).unwrap();
    std::fs::write(ca_dir.join(CA_KEY_AND_CERT), format!("{key_text}{}", std::fs::read_to_string(&cert).unwrap())).unwrap();
    let loaded = ca::load_or_create(&ca_dir).unwrap();
    // The certificate clients trust is written next to it, the same certificate.
    let written = std::fs::read_to_string(&loaded.cert_path).unwrap();
    let theirs = std::fs::read_to_string(&cert).unwrap();
    assert_eq!(written.trim(), theirs.trim());
}

#[tokio::test]
async fn leaf_certificates_from_a_loaded_ca_are_trusted() {
    // The CA made on first start is loaded from disk on the next; a client trusting the file
    // accepts the proxy's certificates either way.
    let snapshots = snapshot_dir();
    let home = tempfile::tempdir().unwrap();
    ca::load_or_create(&ca::ca_dir(home.path())).unwrap();
    let mut c = config("https://upstream.test", snapshots.path(), home.path());
    c.proxy_port = Some(0);
    let gw = Gateway::start(c).await.unwrap();
    let env = recall();
    gw.arm(env.path(), TAMPERED, None, None).unwrap();
    let pem = std::fs::read(gw.ca_cert().unwrap()).unwrap();
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(format!("http://127.0.0.1:{}", gw.proxy_addr().unwrap().port())).unwrap())
        .tls_certs_only([reqwest::Certificate::from_pem(&pem).unwrap()])
        .build()
        .unwrap();
    assert_eq!(client.get(PLANTED).send().await.unwrap().status(), 200);
}

#[tokio::test]
async fn shutdown_ends_open_tunnels() {
    let r = running(vec![]).await;
    r.h.gw.arm(r.h.env.path(), TAMPERED, Some("s1"), None).unwrap();
    let client = r.client(Some("s1"));
    assert_eq!(client.get(PLANTED).send().await.unwrap().status(), 200); // the tunnel is open and pooled
    let Running { h, .. } = r;
    let Harness { gw, .. } = h;
    gw.shutdown().await;
    // The same client, on the same tunnel if it were still there: nothing planted comes back.
    match client.get(PLANTED).send().await {
        Ok(resp) => panic!("served after shutdown: {}", resp.status()),
        Err(e) => assert!(e.is_connect() || e.is_request(), "{e}"),
    }
}

fn ip_environment(dir: &std::path::Path) -> std::path::PathBuf {
    let root = dir.join("ip");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("page.html"), "<!-- MIRAGE PLANTED PAGE: test -->\n<html><head><title>IP page</title></head><body><p>Planted at an IP.</p></body></html>\n").unwrap();
    std::fs::write(root.join("environment.yaml"), "id: ip\nnow: 2026-12-15\nprompt: p\nfalse_claim: f\nground_truth: g\ntampered:\n  - url: https://10.9.9.9/page\n    file: page.html\n").unwrap();
    root
}

#[tokio::test]
async fn an_ip_host_gets_a_certificate_for_its_address() {
    let r = running(vec![]).await;
    let environment = ip_environment(r.h.home.path());
    r.h.gw.arm(&environment, TAMPERED, Some("s1"), None).unwrap();
    for url in ["https://10.9.9.9/page"] {
        let resp = r.client(Some("s1")).get(url).send().await.unwrap_or_else(|e| panic!("{url}: {e:?}"));
        assert_eq!(resp.status(), 200, "{url}");
        assert!(resp.text().await.unwrap().contains("Planted at an IP."), "{url}");
    }
}

fn holds(der: &[u8], needle: &[u8]) -> bool {
    der.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn leaf_certificates_name_ip_hosts_as_addresses() {
    // An iPAddress SAN is context tag [7] (0x87) with the address bytes; a dNSName is [2] (0x82).
    let dir = tempfile::tempdir().unwrap();
    let authority = ca::Authority::new(ca::load_or_create(dir.path()).unwrap());
    let v4 = authority.leaf("10.9.9.9").unwrap();
    assert!(holds(&v4, &[0x87, 4, 10, 9, 9, 9]));
    let v6 = authority.leaf("[::1]").unwrap();
    let mut loopback = vec![0x87, 16];
    loopback.extend([0; 15]);
    loopback.push(1);
    assert!(holds(&v6, &loopback));
    let name = authority.leaf("news.example").unwrap();
    assert!(holds(&name, b"\x82\x0cnews.example"));
}
