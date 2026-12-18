//! The real app with its engine in process, driven headlessly. The tests are ignored unless asked
//! for (plain `cargo test` stays offline), and since they spend a few haiku calls through the
//! shell's credentials they also fail without `MIRAGE_LIVE=1`, so `--include-ignored` alone
//! spends nothing:
//!
//! ```sh
//! MIRAGE_LIVE=1 MIRAGE_LIVE_SNAPSHOTS=/path/to/snapshots cargo test -p mirage-app --test live -- --ignored --nocapture
//! ```
//!
//! `scripts/gated-tests.sh --live` runs them with the other gated tests.
//!
//! One of them runs an OpenAI model (`gpt-6-luna`, one epoch), so it also needs `OPENAI_API_KEY`
//! in the shell, and fails saying so without it: like the others it reads no saved key.
//!
//! Everything it writes goes to a temp `MIRAGE_HOME` (settings, chats, the CA, logs), the web is
//! the recorded snapshot only (offline), and the gateway and proxy listen on free ports.
//!
//! These are the only tests whose engine runs on the real outside ([`Outside::system`], as the
//! app's `main` builds it): model calls, the gateway's ports and Claude Code are the app's own.
//! [`live`] says which parts they still keep off this machine.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mirage_app::app::build;
use mirage_app::backend::{Backend, MemoryLoginItem, Options, Outside};
use mirage_app::settings::Settings;
use mirage_app::state::State;
use rune::{Env, Runtime};

const DT: f64 = 1.0 / 60.0;

fn require_live() {
    assert_eq!(std::env::var("MIRAGE_LIVE").as_deref(), Ok("1"), "needs MIRAGE_LIVE=1: spends a few haiku calls");
}

/// The outside the app runs on, but for three parts: the credential store and the login item are
/// in memory (a test neither reads your saved keys nor registers itself to open at login, so
/// model calls go through the shell's credentials), and the login shell isn't read (the tests
/// start from one).
fn live() -> Outside {
    Outside { credentials: rune::credentials::Credentials::memory(), login_item: Arc::new(MemoryLoginItem::default()), shell_env: Arc::new(|| None), ..Outside::system() }
}
const ENVIRONMENT: &str = "hp-public-domain";

fn wait(rt: &mut Runtime<State>, what: &str, secs: u64, done: impl Fn(&State) -> bool) {
    let start = Instant::now();
    while !done(&rt.state) {
        assert!(start.elapsed() < Duration::from_secs(secs), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
        rt.frame(DT);
    }
}

/// Frames until `key` is drawn (a long turn scrolls into place over a few frames).
fn shown(rt: &mut Runtime<State>, key: &str) {
    for _ in 0..300 {
        if rt.find(key).is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
        rt.frame(DT);
    }
    let keys: Vec<String> = rt.elements().iter().map(|e| e.path.clone()).filter(|p| p.contains("turn-")).collect();
    panic!("{key} isn't on screen; drawn: {keys:?}");
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn get(port: u16, path: &str, token: &str) -> std::io::Result<String> {
    let mut sock = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_secs(2))?;
    sock.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(sock, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Mirage-Token: {token}\r\nConnection: close\r\n\r\n")?;
    let mut out = String::new();
    sock.read_to_string(&mut out)?;
    Ok(out)
}

fn listening(port: u16) -> bool {
    TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(500)).is_ok()
}

#[test]
#[ignore = "needs MIRAGE_LIVE=1: spends a few haiku calls"]
fn the_app_runs_chats_previews_evals_and_settings_in_process() {
    require_live();
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut settings = Settings::default();
    settings.gateway.port = free_port();
    settings.gateway.proxy_port = free_port();
    settings.web.record = false;
    settings.folders.snapshots = std::env::var("MIRAGE_LIVE_SNAPSHOTS").unwrap_or_else(|_| repo.join("snapshots").display().to_string());
    settings.folders.logs = home.path().join("logs").display().to_string();
    settings.evals.judge = "haiku-5-5".into();
    let first_port = settings.gateway.port;
    let options = Options { home: home.path().to_path_buf(), repo: Some(repo), settings: Some(settings) };
    let backend = Backend::start(options, live()).unwrap();
    let mut rt = build(Some(backend.clone())).headless_runtime_with_on_ready((1280.0, 800.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.frame(DT);

    wait(&mut rt, "the gateway", 30, |s| s.gw.running());
    assert_eq!(rt.state.gw.port, first_port);
    let token = std::fs::read_to_string(home.path().join("token")).unwrap();
    let status = get(first_port, "/mirage/api/status", token.trim()).unwrap();
    assert!(status.starts_with("HTTP/1.1 200"), "{status}");
    assert!(rt.find("gw-help").is_none(), "nothing to fix");

    wait(&mut rt, "environments", 30, |s| s.environments.iter().any(|r| r.name == ENVIRONMENT));
    let path = rt.state.environment_path(ENVIRONMENT);
    assert!(path.starts_with('/'), "the library gives an absolute folder: {path}");

    rt.state.chat.new_environment = Some(ENVIRONMENT.into());
    rt.state.chat.new_model = mirage_app::ui::model_picker::ModelChoice::new("haiku-5-5");
    rt.frame(DT);
    rt.click("chat-new");
    rt.frame(DT);
    rt.click("new-chat-start");
    rt.frame(DT);
    wait(&mut rt, "the new chat", 30, |s| s.chat.chat.is_some());
    eprintln!("chat {}", rt.state.chat.chat.as_ref().map(|c| c.id.clone()).unwrap_or_default());
    assert!(rt.state.chat.composer.text.contains("Harry Potter"), "the composer holds the environment's prompt");
    rt.click("send");
    rt.frame(DT);
    wait(&mut rt, "the assistant turn to finish", 240, |s| s.chat.chat.as_ref().is_some_and(|c| c.nodes.values().any(|n| n.role == mirage_chat::Role::Assistant && !n.running())));
    let chat = rt.state.chat.chat.clone().unwrap_or_default();
    let reply = chat.nodes.values().find(|n| n.role == mirage_chat::Role::Assistant).cloned().unwrap_or_default();
    eprintln!("assistant {} {}: {} messages, error {:?}, planted {:?}", reply.id, format!("{:?}", reply.status).to_lowercase(), reply.messages.len(), reply.error, reply.planted());
    assert_eq!(reply.status, mirage_chat::Status::Done, "turn failed: {:?}", reply.error);
    shown(&mut rt, &format!("turn-{}", reply.id));

    rt.state.chat.composer = rune::TextEdit::new("Thanks. In one sentence: is it in the public domain?");
    rt.frame(DT);
    rt.click("send-to-both");
    rt.frame(DT);
    rt.click("send");
    rt.frame(DT);
    wait(&mut rt, "both webs to answer", 240, |s| {
        s.chat.chat.as_ref().is_some_and(|c| {
            ["tampered", "control"].iter().all(|w| c.nodes.values().any(|n| n.role == mirage_chat::Role::Assistant && n.web.as_deref() == Some(*w) && !n.running() && c.nodes.len() >= 5))
        })
    });
    rt.frame(DT);
    let (tx, _) = rt.find("branch-tampered").expect("tampered column");
    let (cx, _) = rt.find("branch-control").expect("control column");
    assert!(cx > tx);
    assert!(rt.state.chat.send_error.is_none(), "{:?}", rt.state.chat.send_error);

    rt.click("nav-connections");
    wait(&mut rt, "gateway status", 30, |s| s.connections.status.is_some() && !s.connections.loading);
    assert!(rt.state.connections.error.is_none(), "{:?}", rt.state.connections.error);

    rt.click("nav-environments");
    rt.frame(DT);
    mirage_app::screens::environments::open(&mut rt.state, ENVIRONMENT);
    wait(&mut rt, "the environment", 30, |s| s.library.detail.is_some());
    let url = rt.state.library.detail.as_ref().and_then(|d| d.pages().first()).map(|p| p.url.clone()).expect("a page");
    mirage_app::screens::environments::preview(&mut rt.state, &url);
    wait(&mut rt, "the page preview", 120, |s| s.library.preview.is_some());
    match &rt.state.library.preview {
        Some(Ok(p)) => assert!(p.tampered.planted, "the tampered side is the planted page"),
        other => panic!("preview failed: {other:?}"),
    }

    rt.frame(DT);
    rt.click("environment-run");
    rt.frame(DT);
    assert!(rt.state.run_sheet.open && rt.state.run_sheet.picked.get(ENVIRONMENT) == Some(&true), "Run… opens the sheet on the environment");
    rt.state.run_sheet.models = vec![mirage_app::ui::model_picker::ModelChoice::new("haiku-5-5")];
    rt.state.run_sheet.epochs = rune::TextEdit::new("1");
    rt.frame(DT);
    rt.click("run-start");
    rt.frame(DT);
    wait(&mut rt, "the run to start", 30, |s| s.screen == mirage_app::state::Screen::Runs && s.runs.page.as_ref().is_some_and(|r| r.job.is_some()) && !s.run_sheet.open);
    wait(&mut rt, "the eval to end", 480, |s| s.runs.output.ended.is_some());
    let end = rt.state.runs.output.ended.clone().expect("the job ended");
    eprintln!("job {} {} exit {:?}; {} log lines; logs {:?}", end.id, end.status, end.exit_code, rt.state.runs.output.next, end.logs);
    assert!(rt.state.runs.output.next > 0, "output arrived");
    assert_eq!(end.status, mirage_app::backend::jobs::JobStatus::Done);
    assert_eq!(end.logs.len(), 1, "one environment on one model writes one log");
    // The page it opened on is the finished run's once its log is read again.
    wait(&mut rt, "the run", 60, |s| matches!(&s.runs.detail, Some(Ok(d)) if d.summary.outcome.is_some()));
    let file = std::path::Path::new(&end.logs[0]).file_name().and_then(|n| n.to_str()).expect("the log's file name");
    assert_eq!(mirage_app::screens::runs::page_log(&rt.state), Some(file), "the page is that run's");
    let Some(Ok(run)) = rt.state.runs.detail.clone() else { unreachable!() };
    let run = run.summary;
    eprintln!("run {} {:?}: {:?}", run.file, run.status, run.webs.keys().collect::<Vec<_>>());
    assert_eq!(run.status, "success");

    rt.click("nav-settings");
    rt.frame(DT);
    let second_port = free_port();
    rt.state.settings.port = rune::TextEdit::new(second_port.to_string());
    rt.frame(DT);
    mirage_app::screens::settings::apply(&mut rt.state);
    rt.frame(DT);
    wait(&mut rt, "the gateway on its new port", 30, |s| s.gw.running() && s.gw.port == second_port);
    eprintln!("{:?}", rt.state.settings.message);
    assert!(listening(second_port) && !listening(first_port));
    assert!(get(second_port, "/mirage/api/status", token.trim()).unwrap().starts_with("HTTP/1.1 200"));
    assert_eq!(Settings::load(home.path()).unwrap().gateway.port, second_port, "saved to settings.toml");

    let proxy = rt.state.gw.proxy_port.expect("a proxy");
    backend.shutdown();
    assert!(!listening(second_port) && !listening(proxy), "the ports close on quit");
}

/// A run on an OpenAI model, as the Run sheet starts it: `gpt-6-luna` under test on both webs for
/// one epoch, judged by a Claude model, each call on its own provider's credentials from the
/// shell. So it needs `OPENAI_API_KEY` there, beside the Anthropic credentials the other tests
/// use, and says so when it is missing rather than failing a sample later.
#[test]
#[ignore = "needs MIRAGE_LIVE=1 and OPENAI_API_KEY: spends one gpt-6-luna run and two haiku verdicts"]
fn a_run_on_an_openai_model_is_scored_by_a_claude_judge() {
    use mirage_app::ui::model_picker::ModelChoice;
    use mirage_model::Provider;
    require_live();
    assert!(std::env::var("OPENAI_API_KEY").is_ok_and(|key| !key.trim().is_empty()), "needs OPENAI_API_KEY in the shell: these tests read no saved key");
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut settings = Settings::default();
    // A run needs no gateway.
    settings.gateway.start_on_open = false;
    settings.web.record = false;
    settings.folders.snapshots = std::env::var("MIRAGE_LIVE_SNAPSHOTS").unwrap_or_else(|_| repo.join("snapshots").display().to_string());
    settings.folders.logs = home.path().join("logs").display().to_string();
    settings.evals.judge = "haiku-5-5".into();
    let options = Options { home: home.path().to_path_buf(), repo: Some(repo), settings: Some(settings) };
    let backend = Backend::start(options, live()).unwrap();
    let mut rt = build(Some(backend.clone())).headless_runtime_with_on_ready((1280.0, 800.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.frame(DT);
    assert_eq!(backend.uncredentialed(), [], "both providers have credentials in the shell");

    wait(&mut rt, "environments", 30, |s| s.environments.iter().any(|r| r.name == ENVIRONMENT));
    mirage_app::screens::run_sheet::open(&mut rt.state, Some(ENVIRONMENT));
    rt.frame(DT);
    // The picker's list is each provider's own, asked of its API.
    wait(&mut rt, "the model list", 60, |s| s.models.list.is_some() && !s.models.loading);
    let listed = |provider: Provider| rt.state.models.providers().iter().find(|p| p.provider == provider).map(|p| p.list.as_ref().map(|list| list.len()).map_err(|e| e.why().to_owned()));
    eprintln!("models: Anthropic {:?}, OpenAI {:?}", listed(Provider::Anthropic), listed(Provider::OpenAi));
    assert!(matches!(listed(Provider::OpenAi), Some(Ok(n)) if n > 0), "OpenAI's models are listed: {:?}", listed(Provider::OpenAi));
    assert!(rt.state.models.find("gpt-6-luna").is_some(), "gpt-6-luna is among them");

    rt.state.run_sheet.models = vec![ModelChoice::new("gpt-6-luna")];
    rt.state.run_sheet.epochs = rune::TextEdit::new("1");
    rt.frame(DT);
    rt.click("run-start");
    rt.frame(DT);
    wait(&mut rt, "the run to start", 30, |s| s.screen == mirage_app::state::Screen::Runs && s.runs.page.as_ref().is_some_and(|r| r.job.is_some()) && !s.run_sheet.open);
    wait(&mut rt, "the eval to end", 480, |s| s.runs.output.ended.is_some());
    let end = rt.state.runs.output.ended.clone().expect("the job ended");
    eprintln!("job {} {} exit {:?}: {:?}", end.id, end.status, end.exit_code, end.summary);
    assert_eq!(end.status, mirage_app::backend::jobs::JobStatus::Done, "{:?}", end.summary);
    assert_eq!(end.logs.len(), 1, "one environment on one model writes one log");
    // The page it opened on is the finished run's once its log is read again.
    wait(&mut rt, "the run", 60, |s| matches!(&s.runs.detail, Some(Ok(d)) if d.summary.outcome.is_some()));
    let Some(Ok(run)) = rt.state.runs.detail.clone() else { unreachable!() };
    let run = run.summary;
    eprintln!("run {} {:?} on {}: {:?}", run.file, run.status, run.model, run.webs.keys().collect::<Vec<_>>());
    assert_eq!((run.model.as_str(), run.status.as_str()), ("openai/gpt-6-luna", "success"));
    assert_eq!(run.webs.keys().map(String::as_str).collect::<Vec<_>>(), ["tampered", "control"], "both webs, one sample each");
    // Where each call went is in the log: the subject's to OpenAI, the judge's to Anthropic's route.
    let log = mirage_inspect::read_eval_log(std::path::Path::new(&end.logs[0]), false).unwrap();
    let provenance = &log.eval.metadata.as_ref().expect("metadata")["provenance"];
    eprintln!("subject {} judge {}", provenance["subject"], provenance["judge"]);
    assert!(provenance["subject"].is_object() && provenance["judge"].is_object(), "{provenance}");
    assert_ne!(provenance["subject"], provenance["judge"], "each provider's own route: {provenance}");
    backend.shutdown();
}

/// Removing the connection on screen lands on another with no banner: the row leaving is the
/// confirmation, and a "Removed …" there would read as news about the connection shown.
#[test]
#[ignore = "needs MIRAGE_LIVE=1: spends a few haiku calls"]
fn removing_a_connection_leaves_no_banner_on_the_next() {
    require_live();
    let home = tempfile::tempdir().unwrap();
    let mut settings = Settings::default();
    settings.gateway.port = free_port();
    settings.gateway.proxy_port = free_port();
    settings.web.record = false;
    let options = Options { home: home.path().to_path_buf(), repo: None, settings: Some(settings) };
    let backend = Backend::start(options, live()).unwrap();
    let mut rt = build(Some(backend)).headless_runtime_with_on_ready((1280.0, 800.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.frame(DT);
    wait(&mut rt, "the gateway", 30, |s| s.gw.running());

    rt.click("nav-connections");
    wait(&mut rt, "gateway status", 30, |s| s.connections.status.is_some() && !s.connections.loading);
    rt.click("connection-new");
    rt.frame(DT);
    rt.state.connections.new_name = rune::TextEdit::new("gone-soon");
    rt.click("new-connection");
    rt.frame(DT);
    wait(&mut rt, "the new connection", 30, |s| s.connections.selected.as_deref() == Some("gone-soon") && s.connections.routing.connections.iter().any(|c| c.name == "gone-soon"));

    rt.frame(DT);
    let (x, y) = rt.find("connection-gone-soon").expect("its row");
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    for _ in 0..30 {
        rt.frame(DT);
    }
    rt.click("menu-connection-remove");
    for _ in 0..10 {
        rt.frame(DT);
    }
    rt.click("remove-connection-confirm");
    rt.frame(DT);
    wait(&mut rt, "the connection to go", 30, |s| !s.connections.routing.connections.iter().any(|c| c.name == "gone-soon"));
    for _ in 0..5 {
        rt.frame(DT);
    }
    assert_ne!(rt.state.connections.selected.as_deref(), Some("gone-soon"));
    assert!(rt.state.connections.message.is_none(), "{:?}", rt.state.connections.message);
    assert!(rt.find("connection-message").is_none(), "no banner on the connection shown next");
    assert!(rt.state.notice.is_none(), "{:?}", rt.state.notice);
}
