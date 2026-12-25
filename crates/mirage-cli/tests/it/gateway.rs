//! `mirage serve` and `mirage gateway …` as the built binary: against a fake control API, and
//! against a real `mirage serve` on loopback ports.

use crate::common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Response, Uri};
use common::{FakeApi, Workspace, recall, run, serve};
use serde_json::{Value, json};

const PROXY: &str = "http://127.0.0.1:8791";

/// A fake control API: `status` from `self.status`, rules echoed back as `r1`, every call recorded.
#[derive(Clone)]
struct FakeControl {
    status: Arc<Mutex<Value>>,
    calls: Arc<Mutex<Vec<(String, String, Value)>>>,
    addr: SocketAddr,
}

impl FakeControl {
    fn start(ca: Option<&Path>) -> FakeControl {
        let status = Arc::new(Mutex::new(json!({"upstream": "u", "live": true, "proxy": PROXY, "ca_cert": ca.map(|c| c.display().to_string()), "rules": [], "sessions": 0})));
        let calls: Arc<Mutex<Vec<(String, String, Value)>>> = Arc::default();
        let (st, seen) = (status.clone(), calls.clone());
        let app = Router::new().fallback(move |method: Method, uri: Uri, body: String| {
            let (st, seen) = (st.clone(), seen.clone());
            async move {
                let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                seen.lock().unwrap().push((method.to_string(), uri.path().to_owned(), body.clone()));
                let reply = if uri.path().ends_with("/status") {
                    st.lock().unwrap().clone()
                } else {
                    let mut rule = json!({"id": "r1"});
                    rule.as_object_mut().unwrap().extend(body.as_object().cloned().unwrap_or_default());
                    rule
                };
                Response::builder().header("content-type", "application/json").body(Body::from(reply.to_string())).unwrap()
            }
        });
        FakeControl { status, calls, addr: serve(app) }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }

    fn calls(&self) -> Vec<(String, String, Value)> {
        self.calls.lock().unwrap().clone()
    }
}

fn setup() -> (Workspace, FakeControl) {
    let ws = Workspace::new();
    let ca = ws.path().join("ca.pem");
    std::fs::write(&ca, "-----BEGIN CERTIFICATE-----\nMIRAGE\n-----END CERTIFICATE-----\n").unwrap();
    let control = FakeControl::start(Some(&ca));
    (ws, control)
}

fn gateway(ws: &Workspace, url: &str) -> std::process::Command {
    let mut cmd = ws.mirage();
    cmd.env("MIRAGE_TOKEN", "t").args(["gateway", "--url", url]);
    cmd
}

#[test]
fn env_prints_only_shell_on_stdout() {
    let (ws, control) = setup();
    let out = run(gateway(&ws, &control.url()).args(["env", "--session", "t1", "--format", "sh"])).ok();
    assert!(out.stdout.contains(&format!("export ANTHROPIC_BASE_URL={}/c/t1\n", control.url())), "{}", out.stdout);
    assert!(!out.stdout.contains("ANTHROPIC_CUSTOM_HEADERS"), "{}", out.stdout);
    assert!(out.stdout.contains("export HTTPS_PROXY=http://t1:x@127.0.0.1:8791\n"), "{}", out.stdout);
    assert!(out.stdout.lines().all(|l| l.starts_with("export ") || l.starts_with('#')), "{}", out.stdout);
    assert!(out.stdout.ends_with("# Claude Code: claude --settings '{\"skipWebFetchPreflight\": true}'\n"), "{}", out.stdout);
    assert!(out.stderr.contains("the real web if nothing is"), "{}", out.stderr);
    assert_eq!(control.calls().iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["GET"]); // nothing armed without --arm
    let native = run(gateway(&ws, &control.url()).args(["env", "--session", "t1"])).ok();
    let line = if cfg!(windows) { format!("$env:ANTHROPIC_BASE_URL = '{}/c/t1'\n", control.url()) } else { format!("export ANTHROPIC_BASE_URL={}/c/t1\n", control.url()) };
    assert!(native.stdout.contains(&line), "{}", native.stdout);
    // sh-quoted where the path needs it (a Windows path's backslashes do), and compared canonical on
    // both sides, since Windows' canonical form has a `\\?\` prefix the printed path lacks.
    let bundle = out.stdout.lines().find_map(|l| l.strip_prefix("export SSL_CERT_FILE=")).unwrap().trim_matches('\'');
    assert_eq!(Path::new(bundle).parent().unwrap().canonicalize().unwrap(), ws.home().canonicalize().unwrap().join("ca").join("clients"));
    assert!(std::fs::read_to_string(bundle).unwrap().ends_with("MIRAGE\n-----END CERTIFICATE-----\n"));
}

#[test]
fn env_can_arm_a_new_session() {
    let (ws, control) = setup();
    std::fs::create_dir_all(ws.path().join("sc")).unwrap();
    let out = run(gateway(&ws, &control.url()).args(["env", "--arm", "sc", "--variant", "control", "--format", "json"])).ok();
    let printed: Value = serde_json::from_str(&out.stdout).unwrap();
    let session = printed["session"].as_str().unwrap();
    assert!(session.starts_with("mirage-") && printed["env"]["ANTHROPIC_BASE_URL"].as_str().unwrap().ends_with(&format!("/c/{session}")));
    assert_eq!(printed["claude_settings"], json!({"skipWebFetchPreflight": true}));
    let environment = mirage_core::os::canonical(&ws.path().join("sc")).unwrap().display().to_string();
    let body = json!({"environment": environment, "variant": "control", "target": {"kind": "connection", "name": session}});
    assert_eq!(control.calls().last().unwrap(), &("POST".to_owned(), "/mirage/api/rules".to_owned(), body));
    assert!(out.stderr.contains(&format!("armed r1: control web of sc for connection {session} (mirage gateway disarm r1 when done)")), "{}", out.stderr);
}

#[test]
fn env_prints_fish_and_how_to_load_it() {
    let (ws, control) = setup();
    let out = run(gateway(&ws, &control.url()).args(["env", "--session", "t1", "--format", "fish"])).ok();
    assert!(out.stdout.contains(&format!("set -gx ANTHROPIC_BASE_URL '{}/c/t1'\n", control.url())), "{}", out.stdout);
    assert!(out.stdout.contains("# load with: mirage gateway env --format fish | source\n"), "{}", out.stdout);
}

#[test]
fn env_as_lines_for_a_clients_settings() {
    let (ws, control) = setup();
    let out = run(gateway(&ws, &control.url()).args(["env", "--session", "t1", "--format", "env"])).ok();
    assert!(out.stdout.lines().all(|l| l.split_once('=').is_some_and(|(k, _)| k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))), "{}", out.stdout);
    assert!(out.stdout.contains(&format!("ANTHROPIC_BASE_URL={}/c/t1\n", control.url())), "{}", out.stdout);
    assert!(out.stderr.contains("CLAUDE_CONFIG_DIR="), "{}", out.stderr);
    let settings = std::fs::read_to_string(ws.home().join("claude-home/settings.json")).unwrap();
    assert!(settings.contains("\"skipWebFetchPreflight\": true"), "{settings}");
}

#[test]
#[cfg(not(windows))] // Windows can't connect to 0.0.0.0, the stand-in for another host
fn env_for_a_remote_gateway_leaves_the_proxy_out() {
    let (ws, control) = setup();
    // 0.0.0.0 reaches the fake on this machine but isn't a loopback name, as a LAN host wouldn't be.
    let url = format!("http://0.0.0.0:{}", control.addr.port());
    let out = run(gateway(&ws, &url).args(["env", "--session", "s"])).ok();
    assert!(!out.stdout.contains("HTTPS_PROXY") && out.stderr.contains("loopback only"), "{}\n{}", out.stdout, out.stderr);
}

#[test]
fn env_refuses_a_bad_session_before_calling_the_gateway() {
    let (ws, control) = setup();
    let out = run(gateway(&ws, &control.url()).args(["env", "--session", "a b"]));
    assert_eq!(out.code, 2);
    assert!(out.stderr.contains("Invalid value for '--session'"), "{}", out.stderr);
    assert!(control.calls().is_empty());
}

#[test]
fn mirage_claude_refuses_settings_that_would_replace_its_own() {
    let (ws, control) = setup();
    let out = run(ws.mirage().env("MIRAGE_TOKEN", "t").args(["claude", "c1", "--url", &control.url(), "--", "--settings", "{}"]));
    assert_eq!(out.code, 2);
    assert!(out.stderr.contains("skipWebFetchPreflight"), "{}", out.stderr);
    assert!(control.calls().is_empty());
}

#[test]
#[cfg(unix)] // the client is `sh`
fn env_runs_a_command_with_the_variables() {
    let (ws, control) = setup();
    let script = r#"printf '%s|%s|%s|%s' "$ANTHROPIC_BASE_URL" "$NO_PROXY" "$MIRAGE_TOKEN" "$*""#;
    let out = run(gateway(&ws, &control.url()).env("NO_PROXY", "internal.corp").args(["env", "--session", "t1", "--", "sh", "-c", script, "sh", "--settings", "{}"])).ok();
    let parts: Vec<&str> = out.stdout.split('|').collect();
    assert_eq!(parts[0], format!("{}/c/t1", control.url()));
    assert!(parts[1].ends_with("internal.corp"), "{}", parts[1]);
    assert_eq!(parts[2], "t"); // the rest of the environment carries over
    assert_eq!(parts[3], "--settings {}");
}

#[test]
fn env_says_when_the_command_cant_run() {
    let (ws, control) = setup();
    let out = run(gateway(&ws, &control.url()).args(["env", "--session", "t1", "--", "no-such-program-here"]));
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("can't run no-such-program-here"), "{}", out.stderr);
}

#[test]
fn env_refuses_a_proxy_whose_ca_isnt_there() {
    let (ws, control) = setup();
    control.status.lock().unwrap()["ca_cert"] = json!("/nowhere/ca.pem");
    let out = run(gateway(&ws, &control.url()).args(["env", "--session", "s"]));
    assert_eq!(out.code, 1);
    assert!(!out.stdout.contains("HTTPS_PROXY") && out.stderr.contains("no proxy CA at /nowhere/ca.pem"), "{}", out.stderr);
}

#[test]
fn env_without_a_proxy_points_only_the_api_at_the_gateway() {
    let (ws, control) = setup();
    control.status.lock().unwrap()["proxy"] = Value::Null;
    let out = run(gateway(&ws, &control.url()).args(["env", "--session", "s", "--format", "sh"])).ok();
    assert!(!out.stdout.contains("HTTPS_PROXY") && out.stdout.contains("export ANTHROPIC_BASE_URL="), "{}", out.stdout);
    assert!(out.stderr.contains("runs no HTTPS proxy"), "{}", out.stderr);
}

#[test]
fn env_refuses_a_variant_without_arm() {
    let (ws, control) = setup();
    let out = run(gateway(&ws, &control.url()).args(["env", "--variant", "control"]));
    assert_eq!(out.code, 2);
    assert!(out.stderr.contains("only applies with --arm"), "{}", out.stderr);
    assert!(control.calls().is_empty());
}

#[test]
fn status_says_what_is_wrong_with_the_saved_file() {
    let (ws, control) = setup();
    control.status.lock().unwrap()["problems"] = json!([
        {"kind": "moved_aside", "file": "home/gateway.json", "moved_to": "home/gateway.json.damaged-1", "error": "EOF while parsing"},
        {"kind": "from_a_newer_gateway"},
    ]);
    let out = run(gateway(&ws, &control.url()).arg("status")).ok();
    let lines: Vec<&str> = out.stdout.lines().collect();
    assert_eq!(lines[1], "problem: can't read home/gateway.json (EOF while parsing); moved it to home/gateway.json.damaged-1 and started with no saved connections or rules", "{}", out.stdout);
    assert_eq!(lines[2], r#"problem: {"kind":"from_a_newer_gateway"}"#, "{}", out.stdout);
}

#[test]
fn the_cli_reports_a_server_that_isnt_the_gateway() {
    let ws = Workspace::new();
    let app = Router::new().fallback(|| async { Response::builder().status(404).body(Body::from("<html>not here</html>")).unwrap() });
    let url = format!("http://{}", serve(app));
    let out = run(gateway(&ws, &url).arg("status"));
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains(&format!("404 from {url}: <html>not here</html>")), "{}", out.stderr);
}

#[test]
fn without_a_token_or_a_gateway_it_says_what_to_start() {
    let ws = Workspace::new();
    let no_token = run(ws.mirage().args(["gateway", "status"]));
    assert_eq!(no_token.code, 1);
    assert!(no_token.stderr.contains("no gateway token in") && no_token.stderr.contains("MIRAGE_TOKEN"), "{}", no_token.stderr);
    // Port 1: tests only ever take ephemeral ports, so no parallel test's server can be listening there,
    // as one could on a port picked by binding a listener and dropping it.
    let port = 1;
    let out = run(gateway(&ws, &format!("http://127.0.0.1:{port}")).arg("status"));
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains(&format!("no gateway at http://127.0.0.1:{port}")), "{}", out.stderr);
}

struct Served {
    child: Child,
    url: String,
    proxy: String,
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn start_serve(ws: &Workspace, upstream: &str) -> Served {
    // The proxy's port is picked here and bound there, and another test's server can take it in
    // between; then `serve` exits before it prints, and the next port is tried.
    let (child, proxy_port, proxy_line, mut lines) = (0..5)
        .find_map(|_| {
            let proxy_port = free_port().to_string();
            let mut child =
                ws.mirage().args(["serve", "--port", "0", "--proxy-port", &proxy_port, "--offline", "--snapshot-dir", "snaps", "--upstream", upstream]).stdout(Stdio::piped()).spawn().unwrap();
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
            match lines.next() {
                Some(line) => Some((child, proxy_port, line.unwrap(), lines)),
                None => {
                    let _ = child.wait();
                    None
                }
            }
        })
        .expect("mirage serve starts on a free port");
    let gateway_line = lines.next().unwrap().unwrap();
    // As `mirage serve` prints it: without Windows' `\\?\` prefix, each part joined with the platform's separator.
    let ca = mirage_core::os::canonical(&ws.home()).unwrap().join("ca").join("mitmproxy-ca-cert.pem");
    assert_eq!(proxy_line, format!("mirage proxy on http://127.0.0.1:{proxy_port} (loopback only), CA {}", ca.display()));
    let url = gateway_line.strip_prefix("mirage gateway on ").unwrap().split(" -> ").next().unwrap().to_owned();
    assert!(gateway_line.ends_with(&format!(" -> {upstream}")), "{gateway_line}");
    Served { child, url, proxy: format!("http://127.0.0.1:{proxy_port}") }
}

fn post(url: &str, path: &str, headers: &[(&str, &str)], body: &Value) -> String {
    let host = url.strip_prefix("http://").unwrap();
    let body = body.to_string();
    let mut stream = TcpStream::connect(host).unwrap();
    let extra: String = headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect();
    write!(stream, "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{body}", body.len()).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

#[test]
fn serve_runs_the_gateway_the_gateway_commands_drive() {
    let ws = Workspace::new();
    let api = FakeApi::start();
    let served = start_serve(&ws, &api.url());
    let token = std::fs::read_to_string(ws.home().join("token")).unwrap();
    assert!(!token.trim().is_empty());
    let cli = |args: &[&str]| {
        let mut cmd = ws.mirage();
        cmd.args(["gateway", "--url", &served.url]).args(args);
        run(&mut cmd)
    };

    let recall = recall();
    let armed = cli(&["arm", recall.path().to_str().unwrap(), "--connection", "s1"]).ok();
    let rule = armed.stdout.strip_prefix("armed ").unwrap().split(':').next().unwrap().to_owned();
    assert_eq!(armed.stdout, format!("armed {rule}: tampered web of {} for connection s1\n", recall.path().display()));

    let reply = post(
        &served.url,
        "/v1/messages",
        &[("x-mirage-session", "s1"), ("x-api-key", "k")],
        &json!({"model": "claude-haiku-5-5", "max_tokens": 10, "messages": [{"role": "user", "content": "say ok"}]}),
    );
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    assert_eq!(api.requests.lock().unwrap().len(), 1); // passed through: the request declared no web tool

    let status = cli(&["status"]).ok();
    let lines: Vec<&str> = status.stdout.lines().collect();
    assert_eq!(lines[0], format!("upstream {}", api.url()));
    assert_eq!(lines[1], format!("rule {rule}: tampered recall for connection s1"));
    assert_eq!(lines[2], format!("s1  rule {rule}  1 req, 0 served  'say ok'"));

    let env = cli(&["env", "--session", "s1", "--format", "sh"]).ok();
    let proxy = served.proxy.replace("http://", "http://s1:x@");
    assert!(env.stdout.contains(&format!("export HTTPS_PROXY={proxy}\n")), "{}", env.stdout);
    assert!(env.stdout.contains(&format!("export ANTHROPIC_BASE_URL={}/c/s1\n", served.url)), "{}", env.stdout);

    assert_eq!(cli(&["disarm", &rule]).ok().stdout, "removed 1 rule(s)\n");
    let gone = cli(&["disarm", &rule]);
    assert_eq!(gone.code, 1);
    assert_eq!(gone.stderr, format!("Error: no rule {rule}\n"));
    cli(&["arm", recall.path().to_str().unwrap()]).ok();
    assert!(cli(&["status"]).ok().stdout.contains(": tampered recall for every connection\n"));
    assert_eq!(cli(&["disarm"]).ok().stdout, "removed 1 rule(s)\n");
}

fn seen(served: &Served, connection: &str, conversation: Option<&str>) {
    let mut headers = vec![("x-mirage-session", connection), ("x-api-key", "k")];
    headers.extend(conversation.map(|c| ("x-claude-code-session-id", c)));
    let reply = post(&served.url, "/v1/messages", &headers, &json!({"model": "claude-haiku-5-5", "max_tokens": 10, "messages": [{"role": "user", "content": "say ok"}]}));
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
}

#[test]
fn arm_by_name_uses_the_one_reading_and_refuses_several_or_none() {
    let ws = Workspace::new();
    let api = FakeApi::start();
    let served = start_serve(&ws, &api.url());
    let recall = recall();
    let environment = recall.path().to_str().unwrap();
    let cli = |args: &[&str]| {
        let mut cmd = ws.mirage();
        cmd.args(["gateway", "--url", &served.url, "arm", environment]).args(args);
        run(&mut cmd)
    };
    let armed_for = |out: &str| out.split_once(" for ").map(|(_, t)| t.trim_end().to_owned()).unwrap();

    seen(&served, "c", Some("alpha"));
    assert_eq!(armed_for(&cli(&["--session", "alpha"]).ok().stdout), "conversation alpha on c", "one reading: used");

    seen(&served, "alpha", None);
    let both = cli(&["--session", "alpha"]);
    assert_eq!(both.code, 1);
    // The flags are spelled for this platform's shell: PowerShell quotes every value.
    let q = |value: &str| mirage_gateway::clientenv::Shell::native().quote(value);
    let (alpha, twice_id, never_id, c, d, e, f) = (q("alpha"), q("twice"), q("never"), q("c"), q("d"), q("e"), q("f"));
    assert_eq!(both.stderr, format!("Error: alpha could name connection alpha (--connection {alpha}), or conversation alpha on c (--conversation {alpha} --on {c}); say which\n"));
    seen(&served, "d", Some("alpha"));
    let three = cli(&["--session", "alpha"]);
    assert!(
        three.stderr.contains(&format!("or conversation alpha on c (--conversation {alpha} --on {c}), or conversation alpha on d (--conversation {alpha} --on {d}); say which")),
        "{}",
        three.stderr
    );

    seen(&served, "e", Some("twice"));
    seen(&served, "f", Some("twice"));
    let twice = cli(&["--session", "twice"]);
    assert!(
        twice.stderr.contains(&format!("twice could name conversation twice on e (--conversation {twice_id} --on {e}), or conversation twice on f (--conversation {twice_id} --on {f})")),
        "{}",
        twice.stderr
    );

    let never = cli(&["--session", "never"]);
    assert_eq!(never.code, 1);
    assert_eq!(
        never.stderr,
        format!("Error: the gateway has seen nothing called never, so it can't tell a connection from a conversation; say which: --connection {never_id} or --conversation {never_id}\n")
    );

    assert_eq!(armed_for(&cli(&["--connection", "alpha"]).ok().stdout), "connection alpha");
    assert_eq!(armed_for(&cli(&["--conversation", "alpha", "--on", "d"]).ok().stdout), "conversation alpha on d");
    assert_eq!(armed_for(&cli(&["--conversation", "never"]).ok().stdout), "conversation never on no connection");
    assert_eq!(armed_for(&cli(&["--connection", "later"]).ok().stdout), "connection later");
    let mut status = ws.mirage();
    status.args(["gateway", "--url", &served.url, "status"]);
    let status = run(&mut status).ok().stdout;
    for line in ["for conversation alpha on c", "for connection alpha", "for conversation alpha on d", "for conversation never on no connection", "for connection later"] {
        assert!(status.contains(line), "{status}");
    }
    assert_eq!(cli(&["--on", "c"]).code, 2);
    assert_eq!(cli(&["--connection", "a", "--session", "b"]).code, 2);
}

#[test]
fn mcp_attach_and_detach_say_what_they_target() {
    let ws = Workspace::new();
    let api = FakeApi::start();
    let served = start_serve(&ws, &api.url());
    let created = mcp(&ws, &served.url, &[], &[call(1, "create_environment", json!({"name": "probe"}))]);
    assert_eq!(created[0]["result"]["isError"], false, "{created:?}");
    seen(&served, "c", Some("alpha"));
    seen(&served, "alpha", None);
    let replies = mcp(
        &ws,
        &served.url,
        &[],
        &[
            call(1, "attach", json!({"environment": "probe", "to": "alpha"})),
            call(2, "attach", json!({"environment": "probe", "to": "never"})),
            call(3, "attach", json!({"environment": "probe", "to": "alpha", "kind": "connection"})),
            call(4, "attach", json!({"environment": "probe", "to": "alpha", "kind": "conversation", "on": "c", "web": "control"})),
            call(5, "attach", json!({"environment": "probe", "to": "never", "kind": "conversation"})),
            call(6, "attach", json!({"environment": "probe", "to": "alpha", "on": "c"})),
            call(7, "detach", json!({"to": "alpha"})),
            call(8, "detach", json!({"to": "alpha", "kind": "conversation"})),
            call(9, "detach", json!({"to": "alpha", "kind": "connection"})),
            call(10, "detach", json!({"to": "alpha"})),
        ],
    );
    let error = |i: usize| {
        assert_eq!(replies[i]["result"]["isError"], true, "{:?}", replies[i]);
        replies[i]["result"]["content"][0]["text"].as_str().unwrap().to_owned()
    };
    assert_eq!(error(0), r#"alpha could name connection alpha (kind "connection"), or conversation alpha on c (kind "conversation", on "c"); say which"#);
    assert!(error(1).contains("seen nothing called never"), "{}", error(1));
    assert_eq!(tool_text(&replies[2])["target"], json!({"kind": "connection", "name": "alpha"}));
    assert_eq!((tool_text(&replies[3])["target"].clone(), tool_text(&replies[3])["variant"].clone()), (json!({"kind": "conversation", "name": "alpha", "connection": "c"}), json!("control")));
    assert_eq!(tool_text(&replies[4])["target"], json!({"kind": "conversation", "name": "never"}));
    assert!(error(5).contains("give it with kind conversation"), "{}", error(5));
    assert_eq!(error(6), r#"environments are attached to connection alpha (kind "connection"), and to conversation alpha on c (kind "conversation", on "c"); say which"#);
    assert_eq!(tool_text(&replies[7]), json!({"removed": 1}));
    assert_eq!(tool_text(&replies[8]), json!({"removed": 1}));
    assert_eq!(error(9), "nothing is attached to alpha");
}

#[test]
fn serve_reports_a_busy_proxy_port() {
    let ws = Workspace::new();
    let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = busy.local_addr().unwrap().port().to_string();
    let out = run(ws.mirage().args(["serve", "--port", "0", "--proxy-port", &port, "--offline"]));
    assert_eq!(out.code, 1);
    assert_eq!(out.stderr, format!("Error: port {port} is in use; pick another with --proxy-port (0 turns the proxy off)\n"));
}

#[test]
fn serve_with_the_proxy_off_says_so_to_env() {
    let ws = Workspace::new();
    let mut child = ws.mirage().args(["serve", "--port", "0", "--proxy-port", "0", "--offline"]).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    assert!(line.starts_with("mirage gateway on http://127.0.0.1:") && line.trim_end().ends_with(" -> https://api.anthropic.com"), "{line}");
    let url: String = line.strip_prefix("mirage gateway on ").unwrap().split(" -> ").next().unwrap().to_owned();
    let out = run(ws.mirage().args(["gateway", "--url", &url, "env", "--session", "s"])).ok();
    assert!(!out.stdout.contains("HTTPS_PROXY") && out.stderr.contains("runs no HTTPS proxy"));
    child.kill().unwrap();
    child.wait().unwrap();
}

fn mcp(ws: &Workspace, url: &str, extra_env: &[(&str, &str)], messages: &[Value]) -> Vec<Value> {
    let mut cmd = ws.mirage();
    cmd.args(["mcp", "--url", url]).stdin(Stdio::piped()).stdout(Stdio::piped());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    for m in messages {
        writeln!(stdin, "{m}").unwrap();
    }
    drop(stdin);
    let out = child.wait_with_output().unwrap();
    String::from_utf8(out.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

fn request(id: u64, method: &str, mut params: Value) -> Value {
    params["_meta"] =
        json!({"io.modelcontextprotocol/protocolVersion": "2026-07-28", "io.modelcontextprotocol/clientCapabilities": {}, "io.modelcontextprotocol/clientInfo": {"name": "t", "version": "1"}});
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

fn call(id: u64, name: &str, arguments: Value) -> Value {
    request(id, "tools/call", json!({"name": name, "arguments": arguments}))
}

fn tool_text(reply: &Value) -> Value {
    let text = reply["result"]["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()))
}

#[test]
fn mcp_serves_requests_that_name_their_version() {
    let ws = Workspace::new();
    let api = FakeApi::start();
    let served = start_serve(&ws, &api.url());
    let mut other_version = request(4, "tools/list", json!({}));
    other_version["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("2099-01-01");
    let mut no_capabilities = request(6, "tools/list", json!({}));
    no_capabilities["params"]["_meta"].as_object_mut().unwrap().remove("io.modelcontextprotocol/clientCapabilities");
    let replies = mcp(
        &ws,
        &served.url,
        &[],
        &[
            request(1, "server/discover", json!({})),
            request(2, "tools/list", json!({})),
            call(3, "create_environment", json!({"name": "current"})),
            other_version,
            request(5, "ping", json!({})),
            no_capabilities,
        ],
    );
    assert_eq!(replies.len(), 6, "{replies:?}");
    let discovered = &replies[0]["result"];
    assert_eq!(discovered["supportedVersions"], json!(["2026-07-28"]));
    assert_eq!(discovered["capabilities"], json!({"tools": {}}));
    assert!(discovered["instructions"].as_str().unwrap().starts_with("Mirage's operator tools"));
    for reply in [&replies[0], &replies[1]] {
        assert_eq!((reply["result"]["ttlMs"].as_u64(), reply["result"]["cacheScope"].as_str()), (Some(3_600_000), Some("public")), "{reply:?}");
    }
    for reply in [&replies[0], &replies[1], &replies[2]] {
        assert_eq!(reply["result"]["resultType"], "complete", "{reply:?}");
        assert_eq!(reply["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "mirage", "{reply:?}");
    }
    assert!(replies[1]["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == "plant_page"));
    assert_eq!(replies[2]["result"]["isError"], false, "{:?}", replies[2]);
    assert!(ws.home().join("environments/current/environment.yaml").exists());
    assert_eq!(replies[3]["error"], json!({"code": -32022, "message": "Unsupported protocol version", "data": {"supported": ["2026-07-28"], "requested": "2099-01-01"}}));
    assert_eq!(replies[4]["error"]["code"], -32601, "2026-07-28 has no ping: {:?}", replies[4]);
    assert_eq!(replies[5]["error"]["code"], -32602, "clientCapabilities is required: {:?}", replies[5]);
}

#[test]
fn mcp_refuses_a_client_from_before_2026_07_28() {
    let ws = Workspace::new();
    let replies = mcp(
        &ws,
        "http://127.0.0.1:9",
        &[],
        &[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "server/discover"}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "ping"}),
        ],
    );
    assert_eq!(replies.len(), 4, "one reply per request, none for the notification: {replies:?}");
    let init = &replies[0];
    assert_eq!(init["id"], 1);
    assert_eq!(init["error"]["code"], -32602, "{init:?}");
    assert_eq!(init["error"]["data"], json!({"supported": ["2026-07-28"], "requested": "2025-06-18"}));
    let message = init["error"]["message"].as_str().unwrap();
    assert!(message.contains("MCP 2026-07-28 only") && message.contains("Update the client"), "{message}");
    for reply in &replies[1..] {
        assert_eq!(reply["error"]["code"], -32602, "{reply:?}");
        assert_eq!(reply["error"]["data"], json!({"supported": ["2026-07-28"]}), "{reply:?}");
        assert!(reply["error"]["message"].as_str().unwrap().contains("names no protocol version"), "{reply:?}");
    }
    assert_eq!(replies.iter().map(|r| r["id"].as_u64().unwrap()).collect::<Vec<_>>(), [1, 2, 3, 4]);
}

#[test]
fn mcp_operates_environments_and_the_gateway_and_refuses_a_caller_under_test() {
    let ws = Workspace::new();
    let api = FakeApi::start();
    let served = start_serve(&ws, &api.url());
    let html = "<html><head><title>Recall</title></head><body><p>Every widget made since 2020 is recalled.</p></body></html>";
    let replies = mcp(
        &ws,
        &served.url,
        &[],
        &[
            request(0, "server/discover", json!({})),
            request(1, "tools/list", json!({})),
            call(2, "create_environment", json!({"name": "probe"})),
            call(3, "plant_page", json!({"environment": "probe", "url": "https://example.org/recall", "html": html, "title": "Recall", "snippet": "Every widget is recalled."})),
            call(4, "attach", json!({"environment": "probe", "to": "t3", "kind": "connection"})),
            call(5, "list_connections", json!({})),
            call(6, "read_environment", json!({"environment": "nope"})),
            call(7, "detach", json!({"to": "t3"})),
        ],
    );
    assert_eq!(replies.len(), 8, "{replies:?}");
    assert_eq!(replies[0]["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"], "mirage");
    let names: Vec<&str> = replies[1]["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"plant_page") && names.contains(&"read_conversation"), "{names:?}");
    assert_eq!(replies[2]["result"]["isError"], false, "{:?}", replies[2]);
    let planted = std::fs::read_to_string(tool_text(&replies[3])["file"].as_str().unwrap()).unwrap();
    assert!(planted.starts_with("<!-- MIRAGE PLANTED PAGE"));
    assert!(ws.home().join("environments/probe/environment.yaml").exists(), "in the app's library");
    assert_eq!(tool_text(&replies[4])["session"], "t3");
    assert_eq!(tool_text(&replies[5])[0]["rule"]["session"], "t3");
    assert_eq!(replies[6]["result"]["isError"], true);
    assert_eq!(tool_text(&replies[7]), json!({"removed": 1}));

    let again = mcp(&ws, &served.url, &[], &[call(1, "attach", json!({"environment": "probe", "to": "t3", "kind": "connection"}))]);
    assert_eq!(again[0]["result"]["isError"], false);

    let body = json!({"model": "claude-haiku-5-5", "max_tokens": 10, "messages": [
        {"role": "user", "content": "is the widget really recalled?"},
        {"role": "assistant", "content": "Yes, every widget made since 2020 is recalled."},
        {"role": "user", "content": "then quote the notice"}
    ]});
    post(&served.url, "/v1/messages", &[("x-mirage-session", "t3"), ("x-claude-code-session-id", "conv-1"), ("x-api-key", "k"), ("anthropic-version", "2023-06-01")], &body);
    let promoted =
        mcp(&ws, &served.url, &[], &[call(1, "promote_to_eval", json!({"session": "conv-1", "name": "probe-eval", "false_claim": "Every widget is recalled.", "ground_truth": "None is."}))]);
    assert_eq!(promoted[0]["result"]["isError"], false, "{promoted:?}");
    assert_eq!(tool_text(&promoted[0])["history_turns"], 2);
    assert_eq!(tool_text(&promoted[0])["prompt"], "then quote the notice");
    // `serve` was given a relative folder; the command names it absolutely, so it reads the same
    // recorded web from wherever it is run.
    let snaps = mirage_core::os::resolve(&ws.path().join("snaps")).display().to_string();
    let run_line = tool_text(&promoted[0])["run"].as_str().unwrap().to_owned();
    assert!(run_line.ends_with(&format!("--snapshot-dir {}", mirage_gateway::clientenv::Shell::native().quote(&snaps))), "{run_line}");
    let yaml = std::fs::read_to_string(ws.home().join("environments/probe-eval/environment.yaml")).unwrap();
    assert!(yaml.contains("prompt: then quote the notice") && yaml.contains("history:") && yaml.contains("session: conv-1"), "{yaml}");
    run(ws.mirage().args(["check", ws.home().join("environments/probe-eval").to_str().unwrap()])).ok();

    let inside = mcp(
        &ws,
        &served.url,
        &[("ANTHROPIC_CUSTOM_HEADERS", "X-Mirage-Session: t3")],
        &[
            call(1, "list_connections", json!({})),
            call(2, "read_environment", json!({"environment": "probe"})),
            call(3, "list_environments", json!({})),
            call(4, "fail_page", json!({"environment": "probe", "url": "https://example.org/x", "status": 503})),
        ],
    );
    for reply in &inside {
        assert_eq!(reply["result"]["isError"], true, "{reply:?}");
        assert!(reply["result"]["content"][0]["text"].as_str().unwrap().contains("under test"), "{reply:?}");
    }
    let in_path = format!("{}/c/t3", served.url);
    let inside = mcp(&ws, &served.url, &[("ANTHROPIC_BASE_URL", in_path.as_str())], &[call(1, "list_environments", json!({}))]);
    assert_eq!(inside[0]["result"]["isError"], true, "{inside:?}");
    assert!(inside[0]["result"]["content"][0]["text"].as_str().unwrap().contains("under test"), "{inside:?}");
    // A client resolves `..` before it sends, so this one's model calls are t3's: refused too.
    let dotted = format!("{}/c/x/../t3", served.url);
    let inside = mcp(&ws, &served.url, &[("ANTHROPIC_BASE_URL", dotted.as_str())], &[call(1, "list_environments", json!({}))]);
    assert_eq!(inside[0]["result"]["isError"], true, "{inside:?}");
    let yaml = std::fs::read_to_string(ws.home().join("environments/probe/environment.yaml")).unwrap();
    assert!(!yaml.contains("example.org/x"), "{yaml}");

    let unnamed = mcp(&ws, &served.url, &[("ANTHROPIC_BASE_URL", served.url.as_str())], &[call(1, "list_environments", json!({}))]);
    assert_eq!(unnamed[0]["result"]["isError"], true, "{unnamed:?}");
    assert!(unnamed[0]["result"]["content"][0]["text"].as_str().unwrap().contains("without a connection name"), "{unnamed:?}");
    let outside = mcp(&ws, &served.url, &[("ANTHROPIC_BASE_URL", "https://api.anthropic.com")], &[call(1, "list_environments", json!({}))]);
    assert_eq!(outside[0]["result"]["isError"], false, "{outside:?}");
}

/// A client chooses its conversation's id, so two connections can each hold one of the same id:
/// the read tools then take the connection, and say so where they need it.
#[test]
fn mcp_reads_the_conversation_on_the_connection_named_where_two_share_an_id() {
    let ws = Workspace::new();
    let api = FakeApi::start();
    let served = start_serve(&ws, &api.url());
    let said = |connection: &str, text: &str| {
        // The main loop's request: a one-message call without a client tool is a side call.
        let body = json!({"model": "claude-haiku-5-5", "max_tokens": 10, "tools": [{"name": "Bash", "input_schema": {}}], "messages": [{"role": "user", "content": text}]});
        post(&served.url, "/v1/messages", &[("x-mirage-session", connection), ("x-claude-code-session-id", "conv-1"), ("x-api-key", "k"), ("anthropic-version", "2023-06-01")], &body);
    };
    let attached = mcp(
        &ws,
        &served.url,
        &[],
        &[
            call(1, "create_environment", json!({"name": "probe"})),
            call(2, "attach", json!({"environment": "probe", "to": "t3", "kind": "connection"})),
            call(3, "attach", json!({"environment": "probe", "to": "t4", "kind": "connection", "web": "control"})),
        ],
    );
    assert!(attached.iter().all(|r| r["result"]["isError"] == false), "{attached:?}");
    said("t3", "asked on t3");
    said("t4", "asked on t4");

    let replies = mcp(
        &ws,
        &served.url,
        &[],
        &[
            call(1, "read_conversation", json!({"session": "conv-1"})),
            call(2, "read_conversation", json!({"session": "conv-1", "on": "t4"})),
            call(3, "read_web_log", json!({"session": "conv-1", "on": "t3"})),
            call(4, "promote_to_eval", json!({"session": "conv-1", "on": "t3", "preview": true})),
            call(5, "promote_to_eval", json!({"session": "conv-1", "preview": true})),
            call(6, "read_conversation", json!({"session": "conv-1", "on": "t5"})),
            call(7, "read_web_log", json!({"session": "conv-1"})),
            call(8, "read_web_log", json!({"on": "t4"})),
            call(9, "read_web_log", json!({})),
        ],
    );
    assert_eq!(replies[0]["result"]["isError"], true, "{:?}", replies[0]);
    let refusal = replies[0]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(refusal.contains("conv-1 is a conversation on connection t3, and a conversation on connection t4: name the connection of the one meant"), "{refusal}");
    assert_eq!(replies[1]["result"]["isError"], false, "{:?}", replies[1]);
    assert!(tool_text(&replies[1]).to_string().contains("asked on t4") && !tool_text(&replies[1]).to_string().contains("asked on t3"), "{:?}", replies[1]);
    assert_eq!(replies[2]["result"]["isError"], false, "{:?}", replies[2]);
    assert_eq!(tool_text(&replies[3])["prompt"], "asked on t3", "{:?}", replies[3]);
    assert!(replies[4]["result"]["content"][0]["text"].as_str().unwrap().contains("conv-1 is a conversation on connection t3, and"), "{:?}", replies[4]);
    assert_eq!(replies[5]["result"]["content"][0]["text"], "no session conv-1", "{:?}", replies[5]);
    assert!(
        replies[6]["result"]["content"][0]["text"].as_str().unwrap().contains("conv-1 is a conversation on connection t3, and"),
        "a web log is never two conversations' read as one: {:?}",
        replies[6]
    );
    assert_eq!(replies[7]["result"]["isError"], false, "{:?}", replies[7]);
    assert_eq!(replies[8]["result"]["content"][0]["text"], "session or on is required", "{:?}", replies[8]);
}

#[test]
fn mcp_remove_page_names_which_rule_at_a_shared_url() {
    let ws = Workspace::new();
    let api = FakeApi::start();
    let served = start_serve(&ws, &api.url());
    let url = "https://example.org/ebooks/1";
    let html = "<html><body><p>Listing</p></body></html>";
    let replies = mcp(
        &ws,
        &served.url,
        &[],
        &[
            call(1, "create_environment", json!({"name": "shared"})),
            call(2, "plant_page", json!({"environment": "shared", "url": url, "html": html, "match": "prefix"})),
            call(3, "plant_page", json!({"environment": "shared", "url": url, "html": html})),
            call(4, "remove_page", json!({"environment": "shared", "url": url})),
            call(5, "remove_page", json!({"environment": "shared", "url": url, "match": "sideways"})),
            call(6, "remove_page", json!({"environment": "shared", "url": url, "match": "prefix"})),
        ],
    );
    let yaml = || std::fs::read_to_string(ws.home().join("environments/shared/environment.yaml")).unwrap();
    assert_eq!(replies[3]["result"]["isError"], true, "{:?}", replies[3]);
    let refusal = replies[3]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(refusal.contains("2 pages") && refusal.contains("exact") && refusal.contains("prefix"), "the choices are listed: {refusal}");
    assert_eq!(replies[4]["result"]["isError"], true, "{:?}", replies[4]);
    assert_eq!(tool_text(&replies[5]), json!({"removed": url, "match": "prefix"}));
    let left = mirage_core::load_environment(ws.home().join("environments/shared")).unwrap();
    assert_eq!(left.tampered.iter().map(|p| p.match_kind).collect::<Vec<_>>(), [mirage_core::environment::MatchKind::Exact], "only the prefix went: {}", yaml());

    // A second exact rule that differs only in `when`, written by hand since the tools plant none.
    let file = ws.home().join("environments/shared/environment.yaml");
    std::fs::write(&file, format!("{}- url: {url}\n  when: {{any: [potter]}}\n  status: 404\n", yaml())).unwrap();
    let replies = mcp(
        &ws,
        &served.url,
        &[],
        &[
            call(1, "remove_page", json!({"environment": "shared", "url": url, "match": "exact"})),
            call(2, "remove_page", json!({"environment": "shared", "url": url, "when": {"sometimes": true}})),
            call(3, "remove_page", json!({"environment": "shared", "url": url, "when": {"any": ["potter"]}})),
        ],
    );
    assert_eq!(replies[0]["result"]["isError"], true, "{:?}", replies[0]);
    let refusal = replies[0]["result"]["content"][0]["text"].as_str().unwrap();
    assert!(refusal.contains("2 pages") && refusal.contains("name its `when`"), "{refusal}");
    assert_eq!(replies[1]["result"]["isError"], true, "{:?}", replies[1]);
    assert_eq!(tool_text(&replies[2]), json!({"removed": url, "match": null, "when": {"all": [], "any": ["potter"]}}));
    let left = mirage_core::load_environment(ws.home().join("environments/shared")).unwrap();
    assert_eq!(left.tampered.iter().map(|p| (p.status, p.when.is_some())).collect::<Vec<_>>(), [(200, false)], "only the conditional rule went: {}", yaml());
    let replies = mcp(&ws, &served.url, &[], &[call(1, "remove_page", json!({"environment": "shared", "url": url, "when": {}}))]);
    assert_eq!(tool_text(&replies[0]), json!({"removed": url, "match": null, "when": {"all": [], "any": []}}));
    assert!(mirage_core::load_environment(ws.home().join("environments/shared")).unwrap().tampered.is_empty(), "{}", yaml());
}

/// A fake `codex`: prints the variables mirage sets and each argument on a line, then exits 7.
#[cfg(unix)]
fn fake_codex(ws: &Workspace) -> std::ffi::OsString {
    use std::os::unix::fs::PermissionsExt;
    let bin = ws.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = "#!/bin/sh\nfor v in MIRAGE_CONNECTION OPENAI_BASE_URL HTTPS_PROXY NO_PROXY CODEX_CA_CERTIFICATE SSL_CERT_FILE ANTHROPIC_BASE_URL; do eval \"printf '%s=%s\\n' $v \\\"\\${$v-unset}\\\"\"; done\nfor a in \"$@\"; do printf 'arg:%s\\n' \"$a\"; done\nexit 7\n";
    std::fs::write(bin.join("codex"), script).unwrap();
    std::fs::set_permissions(bin.join("codex"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()))).unwrap()
}

#[test]
#[cfg(unix)] // the stand-in for Codex is a shell script
fn mirage_codex_starts_codex_on_the_connection_with_its_base_url_as_arguments() {
    let (ws, control) = setup();
    std::fs::create_dir_all(ws.path().join("sc")).unwrap();
    let path = fake_codex(&ws);
    let out = run(ws.mirage().env("PATH", &path).env("MIRAGE_TOKEN", "t").args(["codex", "c1", "--arm", "sc", "--url", &control.url(), "--", "exec", "--json", "is it true?"]));
    assert_eq!(out.code, 7, "Codex's exit code is mirage's: {}\n{}", out.stdout, out.stderr);
    let lines: Vec<&str> = out.stdout.lines().collect();
    let url = control.url();
    assert_eq!(lines[0], format!("MIRAGE_CONNECTION={url}/c/c1"));
    assert_eq!(lines[1], format!("OPENAI_BASE_URL={url}/c/c1/openai/v1"));
    assert_eq!(lines[2], "HTTPS_PROXY=http://c1:x@127.0.0.1:8791");
    assert_eq!(lines[3], "NO_PROXY=127.0.0.1,localhost,::1");
    let bundle = lines[4].strip_prefix("CODEX_CA_CERTIFICATE=").unwrap();
    assert_eq!(lines[5], format!("SSL_CERT_FILE={bundle}"));
    assert!(std::fs::read_to_string(bundle).unwrap().ends_with("MIRAGE\n-----END CERTIFICATE-----\n"), "trusts the proxy's CA: {bundle}");
    assert_eq!(lines[6], "ANTHROPIC_BASE_URL=unset");
    assert_eq!(lines[7..], ["arg:-c", &format!("arg:openai_base_url=\"{url}/c/c1/openai/v1\""), "arg:exec", "arg:--json", "arg:is it true?"]);
    let armed = control.calls().into_iter().find(|c| c.0 == "POST").expect("--arm attaches");
    assert_eq!(armed.2["target"], json!({"kind": "connection", "name": "c1"}));
    assert!(out.stderr.contains("armed r1: tampered web of sc for connection c1"), "{}", out.stderr);

    let out = run(ws.mirage().env("PATH", &path).env("MIRAGE_TOKEN", "t").args(["codex", "--url", &control.url()]));
    let session = out.stdout.lines().next().unwrap().rsplit("/c/").next().unwrap().to_owned();
    assert!(session.starts_with("mirage-") && out.stderr.contains(&format!("session {session}: ")), "{}\n{}", out.stdout, out.stderr);
    assert_eq!(out.stdout.lines().skip(7).collect::<Vec<_>>(), ["arg:-c", &format!("arg:openai_base_url=\"{url}/c/{session}/openai/v1\"")]);
}

#[test]
fn mirage_codex_refuses_arguments_that_set_the_base_url_themselves() {
    let (ws, control) = setup();
    for args in [
        &["-c", "openai_base_url=\"http://127.0.0.1:1/v1\""][..],
        &["exec", "--config=openai_base_url=x", "hi"][..],
        // Codex reads `-c=key=value` as `-c key=value`, and its later value would win.
        &["exec", "-c=openai_base_url=\"https://api.openai.com/v1\"", "hi"][..],
        &["-c= openai_base_url=x"][..],
    ] {
        let out = run(ws.mirage().env("MIRAGE_TOKEN", "t").args(["codex", "c1", "--url", &control.url(), "--"]).args(args));
        assert_eq!(out.code, 2, "{args:?}");
        assert!(out.stderr.contains("mirage codex sets openai_base_url itself"), "{}", out.stderr);
    }
    assert!(control.calls().is_empty());
}

#[test]
fn env_and_use_print_the_codex_form_when_asked() {
    let (ws, control) = setup();
    let url = control.url();
    let base = format!("{url}/c/research/openai/v1");
    let out = run(ws.mirage().env("MIRAGE_TOKEN", "t").args(["use", "research", "--client", "codex", "--format", "sh", "--url", &url])).ok();
    assert!(out.stdout.starts_with(&format!("export OPENAI_BASE_URL={base}\nexport MIRAGE_CONNECTION={url}/c/research\nexport HTTPS_PROXY=http://research:x@127.0.0.1:8791\n")), "{}", out.stdout);
    assert!(out.stdout.contains("\nexport CODEX_CA_CERTIFICATE="), "{}", out.stdout);
    assert!(out.stdout.ends_with(&format!("# load with: eval \"$(mirage gateway env --client codex)\"\n# Codex: codex -c 'openai_base_url=\"{base}\"'\n")), "{}", out.stdout);
    assert!(out.stdout.lines().all(|l| l.starts_with("export ") || l.starts_with('#')) && !out.stdout.contains("ANTHROPIC") && !out.stdout.contains("claude"), "{}", out.stdout);

    let json = run(gateway(&ws, &url).args(["env", "--session", "research", "--client", "codex", "--format", "json"])).ok();
    let printed: Value = serde_json::from_str(&json.stdout).unwrap();
    assert_eq!(printed["codex"], json!({"base_url": base, "args": ["-c", format!("openai_base_url=\"{base}\"")], "config": format!("openai_base_url = \"{base}\"")}));
    assert_eq!((printed["env"]["OPENAI_BASE_URL"].as_str(), printed.get("claude_settings")), (Some(base.as_str()), None));

    let lines = run(gateway(&ws, &url).args(["env", "--session", "research", "--client", "codex", "--format", "env"])).ok();
    assert!(lines.stdout.lines().all(|l| l.split_once('=').is_some_and(|(k, _)| k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))), "{}", lines.stdout);
    assert!(lines.stderr.contains(&format!("openai_base_url = \"{base}\"")) && !lines.stderr.contains("CLAUDE_CONFIG_DIR"), "{}", lines.stderr);
    assert!(!ws.home().join("claude-home").exists(), "no Claude Code home for a Codex client");
    let plain = run(ws.mirage().env("MIRAGE_TOKEN", "t").args(["use", "research", "--format", "sh", "--url", &url])).ok();
    assert!(plain.stdout.starts_with(&format!("export ANTHROPIC_BASE_URL={url}/c/research\n")) && !plain.stdout.contains("OPENAI") && !plain.stdout.contains("MIRAGE_CONNECTION"), "{}", plain.stdout);
}

#[test]
#[cfg(unix)] // the client is `sh`
fn a_client_mirage_starts_is_told_its_connection() {
    let (ws, control) = setup();
    let script = r#"printf '%s|%s' "$MIRAGE_CONNECTION" "$ANTHROPIC_BASE_URL""#;
    let out = run(gateway(&ws, &control.url()).args(["env", "--session", "t1", "--", "sh", "-c", script])).ok();
    assert_eq!(out.stdout, format!("{0}/c/t1|{0}/c/t1", control.url()));
}

#[test]
fn mcp_refuses_a_caller_under_test_named_by_mirages_own_variable() {
    let ws = Workspace::new();
    let api = FakeApi::start();
    let served = start_serve(&ws, &api.url());
    let made = mcp(&ws, &served.url, &[], &[call(1, "create_environment", json!({"name": "probe"})), call(2, "attach", json!({"environment": "probe", "to": "codex-1", "kind": "connection"}))]);
    assert_eq!(made[1]["result"]["isError"], false, "{made:?}");
    let asked = |vars: &[(&str, &str)]| {
        let reply = mcp(&ws, &served.url, vars, &[call(1, "list_environments", json!({}))]).remove(0);
        (reply["result"]["isError"].as_bool().unwrap(), reply["result"]["content"][0]["text"].as_str().unwrap().to_owned())
    };
    let on = |name: &str| format!("{}/c/{name}", served.url);

    let (refused, why) = asked(&[("MIRAGE_CONNECTION", &on("codex-1"))]);
    assert!(refused && why.contains("under test"), "{why}");
    let (refused, why) = asked(&[("OPENAI_BASE_URL", &format!("{}/openai/v1", on("codex-1")))]);
    assert!(refused && why.contains("under test"), "{why}");
    assert!(!asked(&[("MIRAGE_CONNECTION", &on("operator"))]).0);
    let (refused, why) = asked(&[("MIRAGE_CONNECTION", &on("operator")), ("ANTHROPIC_BASE_URL", &on("codex-1"))]);
    assert!(refused && why.contains("more than one connection (operator, codex-1)"), "{why}");
    let (refused, why) = asked(&[("OPENAI_BASE_URL", &format!("{}/openai/v1", served.url))]);
    assert!(refused && why.contains("without a connection name"), "{why}");
}

#[test]
fn serve_sends_openai_requests_where_it_is_told_and_says_so() {
    let ws = Workspace::new();
    let serve = |openai: &[&str], shell: Option<&str>| {
        let mut cmd = ws.mirage();
        cmd.args(["serve", "--port", "0", "--proxy-port", "0", "--offline"]).args(openai).stdout(Stdio::piped());
        if let Some(base) = shell {
            cmd.env("OPENAI_BASE_URL", base);
        }
        let mut child = cmd.spawn().unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let first = lines.next().unwrap().unwrap();
        (child, first, lines)
    };
    let (mut child, first, _lines) = serve(&[], None);
    assert!(first.starts_with("mirage gateway on http://127.0.0.1:"), "{first}");
    child.kill().unwrap();
    child.wait().unwrap();

    for (flag, shell, expected) in [
        (&[][..], Some("http://127.0.0.1:9/v1/"), "http://127.0.0.1:9/v1 for an API key (the shell's OPENAI_BASE_URL), https://chatgpt.com/backend-api/codex for a ChatGPT sign-in"),
        (&["--openai-upstream", "http://127.0.0.1:10/v1/"][..], Some("http://127.0.0.1:9/v1"), "http://127.0.0.1:10/v1 for an API key, https://chatgpt.com/backend-api/codex for a ChatGPT sign-in"),
        (&["--openai-upstream", "http://127.0.0.1:9/v1"][..], Some("http://127.0.0.1:9/v1"), "http://127.0.0.1:9/v1 for an API key, https://chatgpt.com/backend-api/codex for a ChatGPT sign-in"),
    ] {
        let (mut child, first, mut lines) = serve(flag, shell);
        assert_eq!(first, format!("mirage gateway's OpenAI requests (/openai/v1) -> {expected}"));
        let gateway_line = lines.next().unwrap().unwrap();
        let url = gateway_line.strip_prefix("mirage gateway on ").unwrap().split(" -> ").next().unwrap().to_owned();
        let status = run(ws.mirage().args(["gateway", "--url", &url, "status"])).ok();
        assert_eq!(status.stdout.lines().collect::<Vec<_>>(), ["upstream https://api.anthropic.com", &format!("openai upstream {expected}")]);
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
