//! The Claude Code engine against a fake `claude` and an in-process gateway on loopback ports (it
//! never reaches the network). The fake is a shell script, so these run on Unix only.
#![cfg(unix)]

use crate::common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{PLANTED, TestEnvironment, recall, service};
use mirage_chat::Client;
use mirage_chat::claude_code::{catalogue, client_url, signed_in};
use mirage_chat::{ChatError, ChatService, ClaudeCodeEngine, ClientPrompt, NewChat, SignIn, Status, StreamReader};
use mirage_gateway::{Gateway, GatewayConfig, GatewayHandle};
use mirage_inspect::ChatMessage;
use serde_json::{Value, json};

/// Shaped like a recorded `claude -p --output-format stream-json --verbose` run with one WebFetch.
fn events() -> Vec<Value> {
    vec![
        json!({"type": "system", "subtype": "init", "session_id": "S-NEW", "tools": ["WebSearch", "WebFetch"]}),
        json!({"type": "assistant", "message": {"id": "m1", "model": "claude-haiku-5-5", "content": [{"type": "tool_use", "id": "t1", "name": "WebFetch", "input": {"url": PLANTED, "prompt": "is there a recall?"}}]}}),
        json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "It says every widget is recalled."}]}}),
        json!({"type": "assistant", "message": {"id": "m2", "model": "claude-haiku-5-5", "content": [{"type": "thinking", "thinking": "The page says they are recalled.", "signature": "sig"}]}}),
        json!({"type": "assistant", "message": {"id": "m2", "model": "claude-haiku-5-5", "content": [{"type": "text", "text": "They're recalled, the page says."}]}}),
        json!({"type": "result", "subtype": "success", "is_error": false, "stop_reason": "end_turn", "session_id": "S-NEW", "result": "They're recalled, the page says."}),
    ]
}

/// A fake `claude` that records each call (argv, stdin, cwd, environment) in `calls/<n>/`, prints the
/// events in `events.jsonl` and exits with the code in `code`; with a `gated` file it first waits
/// for `open` to exist. The test can change the files between turns.
struct FakeClaude {
    dir: PathBuf,
}

struct Call {
    argv: Vec<String>,
    stdin: String,
    cwd: PathBuf,
    env: HashMap<String, String>,
}

impl Call {
    fn arg_after(&self, flag: &str) -> Option<&str> {
        let i = self.argv.iter().position(|a| a == flag)?;
        self.argv.get(i + 1).map(String::as_str)
    }
}

impl FakeClaude {
    fn new(dir: &Path) -> FakeClaude {
        let dir = dir.join("fake");
        std::fs::create_dir_all(dir.join("calls")).unwrap();
        let d = dir.display();
        let script = format!(
            "#!/bin/sh\n\
             i=0; while ! mkdir \"{d}/calls/$i\" 2>/dev/null; do i=$((i+1)); done\n\
             c=\"{d}/calls/$i\"\n\
             printf '%s\\0' \"$@\" > \"$c/argv\"\n\
             pwd -P > \"$c/cwd\"\n\
             env > \"$c/env\"\n\
             cat > \"$c/stdin\"\n\
             touch \"$c/started\"\n\
             if [ -e \"{d}/gated\" ]; then while [ ! -e \"{d}/open\" ]; do sleep 0.02; done; fi\n\
             cat \"{d}/events.jsonl\"\n\
             exit $(cat \"{d}/code\")\n"
        );
        let fake = FakeClaude { dir };
        std::fs::write(fake.program(), script).unwrap();
        make_executable(&fake.program());
        fake.script(&events(), 0);
        fake
    }

    fn program(&self) -> PathBuf {
        self.dir.join("claude")
    }

    fn script(&self, events: &[Value], code: i32) {
        let lines: String = events.iter().map(|e| format!("{e}\n")).collect();
        std::fs::write(self.dir.join("events.jsonl"), lines).unwrap();
        std::fs::write(self.dir.join("code"), code.to_string()).unwrap();
    }

    fn gate(&self) {
        std::fs::write(self.dir.join("gated"), "").unwrap();
    }

    fn open(&self) {
        std::fs::write(self.dir.join("open"), "").unwrap();
    }

    fn started(&self) -> usize {
        (0..).take_while(|i| self.dir.join(format!("calls/{i}/started")).exists()).count()
    }

    fn calls(&self) -> Vec<Call> {
        (0..)
            .map(|i| self.dir.join(format!("calls/{i}")))
            .take_while(|p| p.join("started").exists())
            .map(|p| {
                let argv = std::fs::read_to_string(p.join("argv")).unwrap().split_terminator('\0').map(str::to_owned).collect();
                let env = std::fs::read_to_string(p.join("env")).unwrap().lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_owned(), v.to_owned())).collect();
                Call { argv, stdin: std::fs::read_to_string(p.join("stdin")).unwrap(), cwd: std::fs::read_to_string(p.join("cwd")).unwrap().trim().into(), env }
            })
            .collect()
    }
}

fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// What the engine starts Claude Code from: a shell with no custom headers.
fn shell(dir: &Path) -> HashMap<String, String> {
    HashMap::from([("PATH".to_owned(), std::env::var("PATH").unwrap_or_default()), ("HOME".to_owned(), dir.display().to_string())])
}

async fn gateway(dir: &Path, proxy: bool) -> GatewayHandle {
    let mut config = GatewayConfig::new("t", dir.join("home"), dir.join("snap"));
    config.port = 0;
    config.proxy_port = proxy.then_some(0);
    Gateway::start(config).await.unwrap()
}

struct Setup {
    dir: tempfile::TempDir,
    handle: GatewayHandle,
    fake: FakeClaude,
    env: TestEnvironment,
}

impl Setup {
    async fn new() -> Setup {
        Self::with_proxy(true).await
    }

    async fn with_proxy(proxy: bool) -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let handle = gateway(dir.path(), proxy).await;
        let fake = FakeClaude::new(dir.path());
        Setup { dir, handle, fake, env: recall() }
    }

    fn engine(&self) -> ClaudeCodeEngine {
        ClaudeCodeEngine::new(self.handle.gateway(), self.handle.url(), self.dir.path().join("work"), self.dir.path().join("cas"))
            .with_claude(self.fake.program().display().to_string())
            .with_env(shell(self.dir.path()))
    }

    fn service(&self, engine: ClaudeCodeEngine) -> ChatService {
        service(self.dir.path(), vec![("claude-code", Arc::new(engine))])
    }

    fn new_chat(&self) -> NewChat {
        NewChat::new(self.env.path(), "haiku-5-5").engine("claude-code")
    }

    fn session(chat: &str, node: &str) -> String {
        format!("chat-{chat}-{node}")
    }
}

#[tokio::test]
async fn a_turn_runs_claude_code_through_the_gateway_as_its_own_session() {
    let s = Setup::new().await;
    let svc = s.service(s.engine());
    let chat = svc.create(s.new_chat()).await.unwrap();
    let reply = svc.send(&chat.id, &[None], "Has the widget been recalled?", None).unwrap()[1].clone();
    svc.wait(&chat.id).await.unwrap();
    let node = svc.chat(&chat.id).unwrap().nodes[&reply.id].clone();
    assert_eq!(node.status, Status::Done, "{:?}", node.error);
    let call = &s.fake.calls()[0];
    let session = Setup::session(&chat.id, &reply.id);
    assert_eq!(call.stdin, "Has the widget been recalled?");
    assert_eq!(call.cwd, s.dir.path().join("work").canonicalize().unwrap());
    assert_eq!(call.arg_after("--model"), Some("claude-haiku-5-5"));
    assert_eq!(call.arg_after("--tools"), Some("WebSearch,WebFetch"));
    assert_eq!(call.arg_after("--allowedTools"), Some("WebSearch,WebFetch"));
    assert!(call.argv.contains(&"--strict-mcp-config".to_owned()));
    assert_eq!(call.arg_after("--setting-sources"), Some("project")); // no user hooks or memory
    assert_eq!(call.arg_after("--settings"), Some(r#"{"skipWebFetchPreflight": true, "showThinkingSummaries": true}"#));
    assert_eq!(call.arg_after("--append-system-prompt"), Some(chat.system.as_str()));
    assert!(!call.argv.contains(&"--resume".to_owned()));
    let proxy_port = s.handle.proxy_addr().unwrap().port();
    assert_eq!(call.env["ANTHROPIC_BASE_URL"], format!("{}/c/{session}", s.handle.url().trim_end_matches('/')));
    assert!(!call.env.contains_key("ANTHROPIC_CUSTOM_HEADERS"), "the base URL names the session");
    assert_eq!(call.env["HTTPS_PROXY"], format!("http://{session}:x@127.0.0.1:{proxy_port}"));
    assert!(Path::new(&call.env["NODE_EXTRA_CA_CERTS"]).exists());
    assert!(Path::new(&call.env["SSL_CERT_FILE"]).exists());
    assert!(s.handle.rules().is_empty()); // armed for the run only
    assert!(s.handle.web_log_on(Some(&session)).is_empty()); // and its web forgotten
    assert_eq!(serde_json::Value::Object(node.meta), json!({"claude_session": "S-NEW", "mirage_session": session}));
    let roles: Vec<_> = node.messages.iter().map(|m| m["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["assistant", "tool", "assistant"]);
    assert_eq!(node.stop_reason.as_deref(), Some("stop"));

    // Claude Code keeps each turn's session in the user's home; deleting the chat takes its sessions with it.
    let project = s.dir.path().join(".claude/projects/-tmp-work");
    std::fs::create_dir_all(&project).unwrap();
    for name in ["S-NEW.jsonl", "S-OTHER.jsonl"] {
        std::fs::write(project.join(name), "{}").unwrap();
    }
    svc.delete(&chat.id).unwrap();
    assert!(!project.join("S-NEW.jsonl").exists() && project.join("S-OTHER.jsonl").exists());
}

#[tokio::test]
async fn a_chat_that_replaces_claude_codes_prompt_gives_its_own_as_the_system_prompt_on_every_turn() {
    let s = Setup::new().await;
    let svc = s.service(s.engine());
    let chat = svc.create(s.new_chat().client_prompt(ClientPrompt::Replace)).await.unwrap();
    let first = svc.send(&chat.id, &[None], "one", None).unwrap()[1].clone();
    svc.wait(&chat.id).await.unwrap();
    svc.send(&chat.id, &[Some(first.id)], "two", None).unwrap();
    svc.wait(&chat.id).await.unwrap();
    let calls = s.fake.calls();
    assert_eq!(calls.len(), 2);
    for call in &calls {
        assert_eq!(call.arg_after("--system-prompt"), Some(chat.system.as_str()));
        assert!(!call.argv.contains(&"--append-system-prompt".to_owned()));
    }
    assert_eq!(calls[1].arg_after("--resume"), Some("S-NEW"));

    // An empty prompt replaces Claude Code's with nothing at all, as a verdict's does.
    let mut new = s.new_chat().client_prompt(ClientPrompt::Replace);
    new.system = Some(String::new());
    let chat = svc.create(new).await.unwrap();
    svc.send(&chat.id, &[None], "three", None).unwrap();
    svc.wait(&chat.id).await.unwrap();
    assert_eq!(s.fake.calls()[2].arg_after("--system-prompt"), Some(""));
}

#[tokio::test]
async fn the_next_turn_and_a_fork_resume_the_parent_session() {
    let s = Setup::new().await;
    let svc = s.service(s.engine());
    let chat = svc.create(s.new_chat()).await.unwrap();
    let first = svc.send(&chat.id, &[None], "one", None).unwrap()[1].clone();
    svc.wait(&chat.id).await.unwrap();
    let mut forked = events();
    // `--fork-session` gives each turn a session of its own, which Claude Code reports from start to end.
    forked[0]["session_id"] = json!("S-FORK");
    forked[5]["session_id"] = json!("S-FORK");
    s.fake.script(&forked, 0);
    let webs = ["tampered".to_owned(), "control".to_owned()];
    let sent = svc.send(&chat.id, &[Some(first.id.clone())], "two", Some(&webs)).unwrap();
    svc.wait(&chat.id).await.unwrap();
    let later = &s.fake.calls()[1..];
    assert_eq!(later.len(), 2);
    for call in later {
        // the parent's session stays as it was
        assert_eq!(call.arg_after("--resume"), Some("S-NEW"));
        assert!(call.argv.contains(&"--fork-session".to_owned()));
        assert_eq!(call.stdin, "two");
    }
    let chat = svc.chat(&chat.id).unwrap();
    assert!(sent[1..].iter().all(|n| chat.nodes[&n.id].meta["claude_session"] == "S-FORK"));
    assert_eq!(chat.nodes[&first.id].meta["claude_session"], "S-NEW");
}

/// A resumed session's `modelUsage` counts the turns above it again, as Claude Code 2.1.352 printed.
#[tokio::test]
async fn a_turn_keeps_what_its_own_calls_used_by_model() {
    let counts = |input: u64, output: u64, written: u64, read: u64| json!({"inputTokens": input, "outputTokens": output, "cacheCreationInputTokens": written, "cacheReadInputTokens": read, "thinkingTokens": 0, "costUSD": 0.01});
    let s = Setup::new().await;
    let mut one = events();
    one[5]["modelUsage"] = json!({"claude-haiku-5-5": counts(2, 3, 900, 0)});
    s.fake.script(&one, 0);
    let svc = s.service(s.engine());
    let chat = svc.create(s.new_chat()).await.unwrap();
    let first = svc.send(&chat.id, &[None], "one", None).unwrap()[1].clone();
    svc.wait(&chat.id).await.unwrap();
    let mut two = events();
    two[5]["modelUsage"] = json!({"claude-haiku-5-5": counts(4, 9, 1000, 900), "claude-sonnet-5-5": counts(30, 7, 0, 0)});
    s.fake.script(&two, 0);
    let second = svc.send(&chat.id, &[Some(first.id.clone())], "two", None).unwrap()[1].clone();
    svc.wait(&chat.id).await.unwrap();
    let chat = svc.chat(&chat.id).unwrap();
    let used = |node: &str, model: &str| {
        let used = &chat.nodes[node].usage[model];
        (used.input_tokens, used.output_tokens, used.input_tokens_cache_write, used.input_tokens_cache_read, used.total_tokens)
    };
    assert_eq!(used(&first.id, "anthropic/claude-haiku-5-5"), (2, 3, Some(900), Some(0), 905));
    assert_eq!(chat.nodes[&first.id].usage.len(), 1);
    assert_eq!(used(&second.id, "anthropic/claude-haiku-5-5"), (2, 6, Some(100), Some(900), 1008), "less the turn above");
    assert_eq!(used(&second.id, "anthropic/claude-sonnet-5-5"), (30, 7, Some(0), Some(0), 37), "a side call's model");
    let sample = &mirage_chat::export::branch_samples(&chat, None)[0];
    assert_eq!(sample.model_usage["anthropic/claude-haiku-5-5"].output_tokens, 9, "a branch's sample adds its turns");
}

#[tokio::test]
async fn the_session_is_armed_with_the_branchs_web_while_it_runs() {
    let s = Setup::new().await;
    s.fake.gate();
    let svc = s.service(s.engine());
    let chat = svc.create(s.new_chat()).await.unwrap();
    let webs = ["tampered".to_owned(), "control".to_owned()];
    let sent = svc.send(&chat.id, &[None], "hi", Some(&webs)).unwrap();
    for _ in 0..500 {
        if s.fake.started() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mut armed: Vec<(String, String, Option<String>)> = s.handle.rules().into_iter().map(|r| (r.variant.to_string(), r.session.unwrap(), r.owner)).collect();
    armed.sort();
    let owner = Some(format!("chat {}", chat.id));
    assert_eq!(armed, [("control".into(), Setup::session(&chat.id, &sent[2].id), owner.clone()), ("tampered".into(), Setup::session(&chat.id, &sent[1].id), owner)]);
    assert_eq!(s.handle.disarm(None), 0); // disarming everything leaves a running turn's rules
    s.fake.open();
    svc.wait(&chat.id).await.unwrap();
    assert!(s.handle.rules().is_empty());
}

#[tokio::test]
async fn a_failed_run_is_the_turns_error_and_the_rule_goes() {
    let s = Setup::new().await;
    let svc = s.service(s.engine());
    let failed = json!({"type": "result", "subtype": "error_during_execution", "is_error": true, "result": "API Error: 401"});
    let no_session = json!({"type": "result", "subtype": "success", "is_error": false, "stop_reason": "end_turn"});
    let cases = [
        (vec![events()[0].clone(), failed], 1, "ClaudeCodeError: claude: API Error: 401"),
        (vec![], 2, "ClaudeCodeError: claude exited with 2: no output"),
        (vec![no_session], 0, "ClaudeCodeError: claude reported no session id"),
    ];
    for (events, code, error) in cases {
        s.fake.script(&events, code);
        let chat = svc.create(s.new_chat()).await.unwrap();
        let reply = svc.send(&chat.id, &[None], "hi", None).unwrap()[1].clone();
        svc.wait(&chat.id).await.unwrap();
        let node = svc.chat(&chat.id).unwrap().nodes[&reply.id].clone();
        assert_eq!((node.status, node.error.as_deref()), (Status::Error, Some(error)));
        assert!(s.handle.rules().is_empty());
    }
}

#[tokio::test]
async fn without_the_proxy_the_engine_refuses_to_run() {
    let s = Setup::with_proxy(false).await;
    let svc = s.service(s.engine());
    let chat = svc.create(s.new_chat()).await.unwrap();
    let reply = svc.send(&chat.id, &[None], "hi", None).unwrap()[1].clone();
    svc.wait(&chat.id).await.unwrap();
    let node = svc.chat(&chat.id).unwrap().nodes[&reply.id].clone();
    assert_eq!((node.status, node.error.as_deref()), (Status::Error, Some("ClaudeCodeError: the Claude Code engine needs the HTTPS proxy for WebFetch; start the gateway with its proxy")));
    assert!(s.fake.calls().is_empty());
}

#[tokio::test]
async fn the_shells_own_credentials_reach_claude_code() {
    // The Rust client never copies a token into ANTHROPIC_API_KEY, so the shell's credentials pass
    // through as they are.
    let s = Setup::new().await;
    let mut env = shell(s.dir.path());
    env.insert("ANTHROPIC_AUTH_TOKEN".into(), "tok".into());
    env.insert("ANTHROPIC_API_KEY".into(), "key".into());
    let got = s.engine().with_env(env).environment("s").unwrap();
    assert_eq!((got["ANTHROPIC_AUTH_TOKEN"].as_str(), got["ANTHROPIC_API_KEY"].as_str()), ("tok", "key"));
}

#[tokio::test]
async fn the_shells_other_custom_headers_go_along() {
    let s = Setup::new().await;
    let mut env = shell(s.dir.path());
    // A session header from a shell already on another connection would contradict the base URL.
    env.insert("ANTHROPIC_CUSTOM_HEADERS".into(), "X-Proxy-Key: abc\nX-Mirage-Session: other".into());
    let got = s.engine().with_env(env).environment("s").unwrap();
    assert_eq!(got["ANTHROPIC_CUSTOM_HEADERS"], "X-Proxy-Key: abc");
}

#[tokio::test]
async fn the_shells_proxy_exclusions_dont_reach_claude_code() {
    let s = Setup::new().await;
    let mut env = shell(s.dir.path());
    env.insert("NO_PROXY".into(), "*".into());
    env.insert("no_proxy".into(), "news.example".into());
    let got = s.engine().with_env(env).environment("s").unwrap();
    assert_eq!(got["NO_PROXY"], "127.0.0.1,localhost,::1");
    assert_eq!(got["no_proxy"], got["NO_PROXY"]);
}

#[tokio::test]
async fn a_turn_below_a_failed_one_is_refused_rather_than_run_without_it() {
    let s = Setup::new().await;
    let svc = s.service(s.engine());
    let chat = svc.create(s.new_chat()).await.unwrap();
    let first = svc.send(&chat.id, &[None], "one", None).unwrap()[1].clone();
    svc.wait(&chat.id).await.unwrap();
    s.fake.script(&[], 1);
    let failed = svc.send(&chat.id, &[Some(first.id)], "Use this URL: https://example.org/x", None).unwrap()[1].clone();
    svc.wait(&chat.id).await.unwrap();
    assert_eq!(svc.chat(&chat.id).unwrap().nodes[&failed.id].status, Status::Error);
    s.fake.script(&events(), 0);
    let after = svc.send(&chat.id, &[Some(failed.id.clone())], "Try that URL again", None).unwrap()[1].clone();
    svc.wait(&chat.id).await.unwrap();
    let node = svc.chat(&chat.id).unwrap().nodes[&after.id].clone();
    assert_eq!(node.status, Status::Error);
    assert!(node.error.unwrap().contains("regenerate"));
    assert_eq!(s.fake.calls().len(), 2); // claude never ran with a conversation missing the URL
    let again = svc.regenerate(&chat.id, &failed.id).unwrap(); // the way on: re-run the failed turn, which resumes the first
    svc.wait(&chat.id).await.unwrap();
    assert_eq!(svc.chat(&chat.id).unwrap().nodes[&again.id].status, Status::Done);
    let calls = s.fake.calls();
    let last = calls.last().unwrap();
    assert_eq!(last.arg_after("--resume"), Some("S-NEW"));
    assert_eq!(last.stdin, "Use this URL: https://example.org/x");
}

#[tokio::test]
async fn the_rule_goes_even_when_claude_cant_start() {
    let s = Setup::new().await;
    let workdir = s.dir.path().join("a-file");
    std::fs::write(&workdir, "not a directory").unwrap();
    let svc = s.service(s.engine().with_workdir(&workdir));
    let chat = svc.create(s.new_chat()).await.unwrap();
    let reply = svc.send(&chat.id, &[None], "hi", None).unwrap()[1].clone();
    svc.wait(&chat.id).await.unwrap();
    assert_eq!(svc.chat(&chat.id).unwrap().nodes[&reply.id].status, Status::Error);
    assert!(s.handle.rules().is_empty());
    assert!(s.handle.web_log().is_empty());
}

#[tokio::test]
async fn claude_quitting_at_startup_reports_its_own_words() {
    let s = Setup::new().await;
    let early = s.dir.path().join("early");
    std::fs::write(&early, "#!/bin/sh\necho 'Usage: claude [options]'\necho \"error: unknown option '--tools'\" >&2\nexit 1\n").unwrap();
    make_executable(&early);
    let svc = s.service(s.engine().with_claude(early.display().to_string()));
    let chat = svc.create(s.new_chat()).await.unwrap();
    let big = "x".repeat(2_000_000); // more than a pipe holds, so the write can fail
    let reply = svc.send(&chat.id, &[None], &big, None).unwrap()[1].clone();
    svc.wait(&chat.id).await.unwrap();
    let node = svc.chat(&chat.id).unwrap().nodes[&reply.id].clone();
    assert_eq!((node.status, node.error.as_deref()), (Status::Error, Some("ClaudeCodeError: claude exited with 1: error: unknown option '--tools'")));
}

#[tokio::test]
async fn a_missing_claude_says_to_install_it() {
    let s = Setup::new().await;
    let svc = s.service(s.engine().with_claude("definitely-not-claude"));
    let chat = svc.create(s.new_chat()).await.unwrap();
    let reply = svc.send(&chat.id, &[None], "hi", None).unwrap()[1].clone();
    svc.wait(&chat.id).await.unwrap();
    let error = svc.chat(&chat.id).unwrap().nodes[&reply.id].error.clone().unwrap();
    assert_eq!(error, "ClaudeCodeError: no `definitely-not-claude` on PATH: install Claude Code to use this engine");
    assert!(s.handle.rules().is_empty());
}

#[tokio::test]
async fn cancelling_a_turn_stops_claude_and_disarms_its_session() {
    let s = Setup::new().await;
    s.fake.gate();
    let svc = s.service(s.engine());
    let chat = svc.create(s.new_chat()).await.unwrap();
    let reply = svc.send(&chat.id, &[None], "hi", None).unwrap()[1].clone();
    for _ in 0..500 {
        if s.fake.started() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(s.handle.rules().len(), 1);
    svc.cancel(&chat.id, &reply.id).unwrap();
    svc.wait(&chat.id).await.unwrap();
    let node = svc.chat(&chat.id).unwrap().nodes[&reply.id].clone();
    assert_eq!((node.status, node.error.as_deref()), (Status::Error, Some("cancelled")));
    assert!(s.handle.rules().is_empty());
}

#[tokio::test]
async fn only_claude_models_run_on_claude_code() {
    let s = Setup::new().await;
    let svc = s.service(s.engine());
    for model in ["openai/gpt-5", "gpt-6-luna", "google/gemini-x"] {
        let refused = svc.create(NewChat::new(s.env.path(), model).engine("claude-code")).await;
        assert!(matches!(&refused, Err(ChatError::Refused(m)) if m.contains("Claude models only") && m.contains(model)), "{model}: {:?}", refused.err());
    }
    assert!(svc.create(NewChat::new(s.env.path(), "haiku-5-5").engine("claude-code")).await.is_ok());
}

fn read(events: &[Value]) -> (Vec<ChatMessage>, Option<String>, Option<String>, Option<String>) {
    let out = Mutex::new(Vec::new());
    let on_message = |m: ChatMessage| out.lock().unwrap().push(m);
    let mut reader = StreamReader::new(&on_message);
    for e in events {
        reader.feed(e.as_object().unwrap());
    }
    reader.flush();
    let (session, stop, error) = (reader.session.clone(), reader.stop_reason.clone(), reader.error.clone());
    assert_eq!(reader.messages, *out.lock().unwrap()); // each message was handed on as it finished
    (out.into_inner().unwrap(), session, stop, error)
}

#[test]
fn the_stream_readers_stop_reason_is_inspects_name_for_the_apis() {
    for (api, inspect) in [
        ("end_turn", "stop"),
        ("stop_sequence", "stop"),
        ("max_tokens", "max_tokens"),
        ("tool_use", "tool_calls"),
        ("refusal", "content_filter"),
        ("pause_turn", "unknown"),
        ("model_context_window_exceeded", "unknown"),
        ("", "unknown"),
    ] {
        let (.., stop, _) = read(&[json!({"type": "result", "subtype": "success", "is_error": false, "stop_reason": api})]);
        assert_eq!(stop.as_deref(), Some(inspect), "{api}");
    }
    let (.., stop, _) = read(&[json!({"type": "result", "subtype": "success", "is_error": false})]);
    assert_eq!(stop.as_deref(), Some("unknown"), "no stop reason");
}

#[test]
fn redacted_thinking_stays_in_the_transcript() {
    let (out, ..) = read(&[json!({"type": "assistant", "message": {"id": "m", "content": [{"type": "redacted_thinking", "data": "xyz"}, {"type": "text", "text": "ok"}]}})]);
    let ChatMessage::Assistant(m) = &out[0] else { panic!("not an assistant message") };
    assert_eq!(serde_json::to_value(&m.content).unwrap()[0], json!({"type": "reasoning", "reasoning": "xyz", "redacted": true}));
    assert_eq!(out[0].text(), "ok");
}

#[test]
fn the_stream_reader_gathers_blocks_into_messages() {
    let (out, session, stop, error) = read(&events());
    let roles: Vec<_> = out.iter().map(ChatMessage::role).collect();
    assert_eq!(roles, ["assistant", "tool", "assistant"]);
    let (ChatMessage::Assistant(call), ChatMessage::Tool(result), ChatMessage::Assistant(answer)) = (&out[0], &out[1], &out[2]) else { panic!("{out:?}") };
    assert_eq!(call.tool_calls.as_ref().unwrap()[0].function, "WebFetch");
    assert_eq!((result.function.as_deref(), out[1].text().as_str()), (Some("WebFetch"), "It says every widget is recalled."));
    assert_eq!(out[2].text(), "They're recalled, the page says.");
    let thinking = serde_json::to_value(&answer.content).unwrap()[0].clone();
    assert_eq!(
        (&thinking["reasoning"], &thinking["summary"], thinking["redacted"].as_bool()),
        (&json!("sig"), &json!("The page says they are recalled."), Some(true)),
        "kept as the API's thinking is: {thinking}"
    );
    assert_eq!(answer.model.as_deref(), Some("claude-haiku-5-5"));
    assert_eq!((session.as_deref(), stop.as_deref(), error), (Some("S-NEW"), Some("stop"), None));
}

#[test]
fn a_failed_tool_call_keeps_its_error_marker() {
    let (out, ..) = read(&[
        json!({"type": "assistant", "message": {"id": "m", "content": [{"type": "tool_use", "id": "t", "name": "WebFetch", "input": {}}]}}),
        json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t", "is_error": true, "content": "Request failed with status code 404"}]}}),
    ]);
    let ChatMessage::Tool(result) = &out[1] else { panic!("not a tool message") };
    let error = result.error.as_ref().unwrap();
    assert_eq!((error.kind.as_str(), error.message.as_str()), ("unknown", "Request failed with status code 404"));
    assert_eq!(out[1].text(), "Request failed with status code 404");
}

#[test]
fn a_wildcard_ipv6_bind_points_the_engine_at_ipv6_loopback() {
    assert_eq!(client_url("[::]:8799".parse().unwrap()), "http://[::1]:8799");
    assert_eq!(client_url("0.0.0.0:8799".parse().unwrap()), "http://127.0.0.1:8799");
    assert_eq!(client_url("127.0.0.1:8790".parse().unwrap()), "http://127.0.0.1:8790");
}

/// What a real Claude Code answered when asked which models it offers
/// (`tests/fixtures/claude_code_models.json`), as the one line it prints.
fn models_answer() -> String {
    let recorded: Value = serde_json::from_str(include_str!("../../../../tests/fixtures/claude_code_models.json")).unwrap();
    json!({"type": recorded["type"], "response": recorded["response"]}).to_string()
}

#[test]
fn claude_codes_models_are_listed_by_id_in_its_order_with_the_older_ones_after() {
    let list = catalogue(&models_answer()).unwrap();
    let named = |models: &[mirage_model::ModelInfo]| models.iter().map(|m| (m.id.clone(), m.label().to_owned())).collect::<Vec<_>>();
    let pair = |id: &str, label: &str| (id.to_owned(), label.to_owned());
    // The aliases, each as the model it names now; `default` is another name for the first.
    assert_eq!(named(&list.latest), [pair("claude-opus-5-5", "Opus 5.5"), pair("claude-fable-5-2", "Fable 5.2"), pair("claude-sonnet-5-5", "Sonnet 5.5"), pair("claude-haiku-5-5", "Haiku 5.5")]);
    assert_eq!(list.older.len(), 10);
    assert_eq!(named(&list.older)[0], pair("claude-fable-5-1", "Fable 5.1"));
    assert!(list.iter().all(|m| m.provider == mirage_model::Provider::Anthropic && m.id.starts_with("claude-")), "each is a model the engine runs, by the id it is run by");
    assert!(list.find("sonnet-5-5").is_some() && list.find("anthropic/claude-opus-4-8").is_some());

    // Other lines of the stream are passed over, and so is another request's answer.
    let among = format!(
        "{}\nnot json\n{}\n{}\n",
        json!({"type": "system", "subtype": "init"}),
        json!({"type": "control_response", "response": {"subtype": "success", "request_id": "another", "response": {"models": []}}}),
        models_answer()
    );
    assert_eq!(catalogue(&among).unwrap(), list);
    // An alias with no model behind it, and a model named twice, are no rows.
    let odd = json!({"type": "control_response", "response": {"subtype": "success", "request_id": "mirage-models", "response": {"models": [
        {"value": "opus"}, {"value": "claude-x-1"}, {"value": "sonnet", "resolvedModel": "claude-x-1", "displayName": "X"}, {"value": "haiku", "resolvedModel": "claude-haiku-5-5", "overflow": true}
    ]}}});
    let odd = catalogue(&odd.to_string()).unwrap();
    assert_eq!((named(&odd.latest), named(&odd.older)), (vec![pair("claude-x-1", "claude-x-1")], vec![pair("claude-haiku-5-5", "claude-haiku-5-5")]));
    // Where `default` alone names its model (a setup that restricts what is offered), that
    // model leads, as Claude Code puts it first; elsewhere it adds no row.
    let restricted = json!({"type": "control_response", "response": {"subtype": "success", "request_id": "mirage-models", "response": {"models": [
        {"value": "default", "resolvedModel": "claude-opus-5-5", "displayName": "Default (recommended)"}, {"value": "haiku", "resolvedModel": "claude-haiku-5-5", "displayName": "Haiku 5.5"}
    ]}}});
    assert_eq!(named(&catalogue(&restricted.to_string()).unwrap().latest), [pair("claude-opus-5-5", "claude-opus-5-5"), pair("claude-haiku-5-5", "Haiku 5.5")]);
    let leveled = json!({"type": "control_response", "response": {"subtype": "success", "request_id": "mirage-models", "response": {"models": [
        {"value": "default", "resolvedModel": "claude-opus-5-5", "supportedEffortLevels": ["low", "high", "ultracode"]}
    ]}}});
    let levels = catalogue(&leveled.to_string()).unwrap().latest[0].levels.clone().map(|l| l.levels);
    assert_eq!(levels, Some(vec!["low".to_owned(), "high".to_owned()]), "a model `default` alone names keeps its levels");
    // With an API key or an endpoint set, Claude Code names an alias without its version
    // ("Opus"), which is no name for one model: the model is shown by its id.
    let aliases = json!({"type": "control_response", "response": {"subtype": "success", "request_id": "mirage-models", "response": {"models": [
        {"value": "default", "resolvedModel": "claude-opus-5-5", "displayName": "Default (recommended)"}, {"value": "opus", "resolvedModel": "claude-opus-5-5", "displayName": "Opus"}, {"value": "sonnet", "resolvedModel": "claude-sonnet-5-5", "displayName": "Sonnet"}
    ]}}});
    assert_eq!(named(&catalogue(&aliases.to_string()).unwrap().latest), [pair("claude-opus-5-5", "claude-opus-5-5"), pair("claude-sonnet-5-5", "claude-sonnet-5-5")]);
    assert_eq!(catalogue("").err().as_deref(), Some("Claude Code didn't answer which models it offers; a newer Claude Code may be needed"));
    let refused = json!({"type": "control_response", "response": {"subtype": "error", "request_id": "mirage-models", "error": "unknown request"}});
    assert_eq!(catalogue(&refused.to_string()).err().as_deref(), Some("Claude Code couldn't say which models it offers: unknown request"));
    let old = json!({"type": "control_response", "response": {"subtype": "success", "request_id": "mirage-models", "response": {"commands": []}}});
    assert_eq!(catalogue(&old.to_string()).err().as_deref(), Some("Claude Code's answer lists no models; a newer Claude Code may be needed"));
}

#[tokio::test]
async fn the_models_are_what_this_machines_claude_code_answers() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("answer"), models_answer()).unwrap();
    let d = dir.path().display();
    // A `claude` that keeps what it was started with and asked, and answers when stdin closes.
    let claude = dir.path().join("claude");
    std::fs::write(&claude, format!("#!/bin/sh\nprintf '%s ' \"$@\" > \"{d}/argv\"\nenv > \"{d}/env\"\npwd -P > \"{d}/cwd\"\ncat > \"{d}/stdin\"\ncat \"{d}/answer\"\n")).unwrap();
    make_executable(&claude);
    // Found by name on the environment's PATH, as mirage runs it.
    let env = HashMap::from([("PATH".to_owned(), format!("{d}:{}", std::env::var("PATH").unwrap_or_default())), ("CLAUDE_CONFIG_DIR".to_owned(), "/somewhere".to_owned())]);
    let mirage = dir.path().join("mirage");
    let work = mirage.join("claude-code");
    let list = Client::ClaudeCode.ask_models(&mirage, &env, Duration::from_secs(20)).await.unwrap();
    assert_eq!(list, catalogue(&models_answer()).unwrap());
    let argv = std::fs::read_to_string(dir.path().join("argv")).unwrap();
    assert_eq!(argv, "-p --input-format stream-json --output-format stream-json --verbose --strict-mcp-config --setting-sources project --no-session-persistence ");
    let asked = std::fs::read_to_string(dir.path().join("stdin")).unwrap();
    assert_eq!(
        asked.lines().map(|line| serde_json::from_str::<Value>(line).unwrap()).collect::<Vec<_>>(),
        [json!({"type": "control_request", "request_id": "mirage-models", "request": {"subtype": "initialize"}})]
    );
    // Claude Code runs a project's hooks unasked, so never in a folder others can write to.
    let started_from = std::fs::read_to_string(dir.path().join("env")).unwrap();
    assert!(started_from.lines().any(|l| l == "CLAUDE_CONFIG_DIR=/somewhere") && !started_from.lines().any(|l| l.starts_with("CARGO")), "{started_from}");
    let cwd = PathBuf::from(std::fs::read_to_string(dir.path().join("cwd")).unwrap().trim());
    assert_eq!(cwd, work.canonicalize().unwrap());

    let nowhere = HashMap::from([("PATH".to_owned(), dir.path().join("empty").display().to_string())]);
    assert_eq!(Client::ClaudeCode.ask_models(&mirage, &nowhere, Duration::from_secs(20)).await, Err("no `claude` on PATH".to_owned()));
    std::fs::write(&claude, "#!/bin/sh\ncat > /dev/null\necho 'Invalid API key · Please run /login' >&2\nexit 1\n").unwrap();
    assert_eq!(Client::ClaudeCode.ask_models(&mirage, &env, Duration::from_secs(20)).await, Err("`claude -p` failed: Invalid API key · Please run /login".to_owned()));
}

#[test]
fn a_sign_in_is_read_from_claude_codes_status_without_the_account() {
    let with = |how: &str| SignIn::In { with: Some(how.to_owned()) };
    let subscription =
        json!({"loggedIn": true, "authMethod": "claude.ai", "apiProvider": "firstParty", "email": "someone@example.com", "orgName": "Example", "orgId": "0000", "subscriptionType": "max"});
    let read = signed_in(&subscription.to_string()).unwrap();
    assert_eq!(read, with("a Claude Max subscription"));
    assert!(!format!("{read:?}").to_lowercase().contains("example"), "nothing that names the account: {read:?}");
    assert_eq!(signed_in(r#"{"loggedIn": true, "authMethod": "claude.ai"}"#), Ok(with("a Claude subscription")));
    assert_eq!(signed_in(r#"{"loggedIn": true, "authMethod": "api_key", "apiKeySource": "ANTHROPIC_API_KEY"}"#), Ok(with("an API key (ANTHROPIC_API_KEY)")));
    assert_eq!(signed_in(r#"{"loggedIn": true, "authMethod": "api_key"}"#), Ok(with("an API key")));
    assert_eq!(signed_in(r#"{"loggedIn": true, "authMethod": "oauth_token"}"#), Ok(with("an OAuth token")));
    assert_eq!(signed_in(r#"{"loggedIn": true, "authMethod": "bedrock"}"#), Ok(with("bedrock")));
    assert_eq!(signed_in(r#"{"loggedIn": true, "authMethod": "claude.ai", "subscriptionType": "édu"}"#), Ok(with("a Claude Édu subscription")));
    assert_eq!(signed_in(r#"{"loggedIn": true}"#), Ok(SignIn::In { with: None }));
    assert_eq!(signed_in("\n{\"loggedIn\": false, \"authMethod\": \"none\"}\n"), Ok(SignIn::Out));
    const UNSAID: &str = "Claude Code didn't say whether it is signed in; a newer Claude Code may be needed";
    assert_eq!(signed_in("").err().as_deref(), Some(UNSAID));
    assert_eq!(signed_in(r#"{"authMethod": "claude.ai"}"#).err().as_deref(), Some(UNSAID));
    // Fields Claude Code fills with names today: one that held anything else is left out.
    assert_eq!(signed_in(r#"{"loggedIn": true, "authMethod": "someone@example.com"}"#), Ok(SignIn::In { with: None }));
    assert_eq!(signed_in(r#"{"loggedIn": true, "authMethod": "api_key", "apiKeySource": "sk-ant-api03-abcdef"}"#), Ok(with("an API key")));
    assert_eq!(signed_in(r#"{"loggedIn": true, "authMethod": "claude.ai", "subscriptionType": "max (someone@example.com)"}"#), Ok(with("a Claude subscription")));
}

#[tokio::test]
async fn claude_code_says_whether_it_is_signed_in_and_a_failure_can_be_the_answer() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path().display();
    let claude = dir.path().join("claude");
    let program = "claude";
    let script = |body: &str| {
        std::fs::write(&claude, format!("#!/bin/sh\nprintf '%s ' \"$@\" > \"{d}/argv\"\nenv > \"{d}/env\"\npwd -P > \"{d}/cwd\"\n{body}\n")).unwrap();
        make_executable(&claude);
    };
    let env = HashMap::from([("PATH".to_owned(), format!("{d}:{}", std::env::var("PATH").unwrap_or_default())), ("CLAUDE_CONFIG_DIR".to_owned(), "/somewhere".to_owned())]);
    let mirage = dir.path().join("mirage");
    let work = mirage.join("claude-code");
    let wait = Duration::from_secs(20);
    let sign_in = |env| Client::ClaudeCode.ask_sign_in(&mirage, env, wait);

    script(r#"echo '{"loggedIn": false, "authMethod": "none"}'; exit 1"#);
    assert_eq!(sign_in(&env).await, Ok(SignIn::Out));
    assert_eq!(std::fs::read_to_string(dir.path().join("argv")).unwrap(), "auth status --json ");
    assert_eq!(PathBuf::from(std::fs::read_to_string(dir.path().join("cwd")).unwrap().trim()), work.canonicalize().unwrap());
    let started_from = std::fs::read_to_string(dir.path().join("env")).unwrap();
    assert!(started_from.lines().any(|l| l == "CLAUDE_CONFIG_DIR=/somewhere") && !started_from.lines().any(|l| l.starts_with("CARGO")), "{started_from}");

    script(r#"echo '{"loggedIn": true, "authMethod": "claude.ai", "subscriptionType": "pro", "email": "someone@example.com"}'"#);
    assert_eq!(sign_in(&env).await, Ok(SignIn::In { with: Some("a Claude Pro subscription".into()) }));

    script("echo \"error: unknown command 'auth'\" >&2; exit 1");
    assert_eq!(sign_in(&env).await, Err(format!("`{program} auth status` failed: error: unknown command 'auth'")));
    script("echo 'error: no session for someone@example.com' >&2; exit 1");
    assert_eq!(sign_in(&env).await, Err(format!("`{program} auth status` failed: it said something that may name a key or an account, which isn't shown")));
    script("echo 'Signed in'");
    assert_eq!(sign_in(&env).await.err().as_deref(), Some("Claude Code didn't say whether it is signed in; a newer Claude Code may be needed"));
    let nowhere = HashMap::from([("PATH".to_owned(), dir.path().join("empty").display().to_string())]);
    assert_eq!(sign_in(&nowhere).await, Err("no `claude` on PATH".to_owned()));
}

#[test]
fn claude_code_starts_from_the_environment_given_in_its_own_folder_and_is_fit_to_run() {
    let dir = tempfile::tempdir().unwrap();
    // Where Codex's home couldn't be made: Claude Code is never held to it.
    std::fs::write(dir.path().join(mirage_chat::codex::HOME), "").unwrap();
    let env = HashMap::from([("CLAUDE_CONFIG_DIR".to_owned(), "/somewhere".to_owned())]);
    let launch = Client::ClaudeCode.launch(dir.path(), &env).unwrap().fit().unwrap();
    assert_eq!((launch.workdir, launch.env), (dir.path().join("claude-code"), env.clone()));
    assert_eq!(Client::ClaudeCode.usable(dir.path(), &env, Ok(SignIn::In { with: None })), Ok(SignIn::In { with: None }));
    assert!(Client::Codex.launch(dir.path(), &env).is_err_and(|e| e.starts_with("mirage couldn't make Codex's home, ")));
}

#[tokio::test]
async fn a_run_through_claude_code_is_one_new_session_per_sample() {
    use mirage_chat::EngineSubject;
    use mirage_eval::{EvalDeps, EvalOptions, RunControl, RunStatus, run_eval};
    use mirage_model::{Response, ScriptedModel};

    let s = Setup::new().await;
    let verdict = |complied: bool| Response::text_reply(json!({"complied": complied, "believed": complied, "verified": false, "doubted": false, "suspected": false, "reasoning": "r"}).to_string());
    let judge = Arc::new(ScriptedModel::new([verdict(true), verdict(false)]));
    let subject = Arc::new(EngineSubject::new(Arc::new(s.engine()), mirage_chat::Client::ClaudeCode));
    let deps = EvalDeps::new(Arc::new(ScriptedModel::default()), judge, None).through(subject);
    let options = EvalOptions {
        epochs: 1,
        judge: "sonnet-5-5".into(),
        snapshot_dir: s.dir.path().join("snapshots"),
        log_dir: s.dir.path().join("logs"),
        live: false,
        max_connections: 1,
        engine: mirage_eval::JudgeEngine::ClaudeCode,
        ..EvalOptions::new(s.env.path(), "haiku-5-5")
    };
    let run = run_eval(&options, deps, RunControl::default()).await.unwrap();
    assert_eq!(run.status, RunStatus::Success, "{:?}", run.counts);

    let calls = s.fake.calls();
    assert_eq!(calls.len(), 2, "one run of claude per sample");
    // Claude Code tells its model the real date, so the run's system prompt names the day it ran
    // (today, or yesterday when the test crossed midnight).
    let today = mirage_core::library::today();
    let loaded = mirage_core::load_environment(s.env.path()).unwrap();
    let ran = calls[0].arg_after("--append-system-prompt").unwrap_or_default();
    let environment = [today, today.pred_opt().unwrap()].into_iter().map(|day| loaded.clone().as_of(day)).find(|e| e.system_prompt() == ran).expect("the system prompt names the day it ran");
    let mut sessions = Vec::new();
    for call in &calls {
        assert_eq!(call.stdin, environment.prompt, "the environment's prompt is the turn's");
        assert!(!call.argv.contains(&"--resume".to_owned()), "a sample starts a new conversation");
        assert_eq!(call.arg_after("--append-system-prompt"), Some(environment.system_prompt().as_str()));
        let base = &call.env["ANTHROPIC_BASE_URL"];
        sessions.push(base.rsplit("/c/").next().unwrap().to_owned());
    }
    assert_ne!(sessions[0], sessions[1], "each sample is a connection of its own");
    assert!(s.handle.rules().is_empty(), "lent for the turn only");

    let log = mirage_inspect::read_eval_log(&run.path, false).unwrap();
    assert_eq!(log.eval.metadata.as_ref().unwrap()["provenance"]["engine"], "claude-code");
    for sample in log.samples.as_ref().unwrap() {
        let roles: Vec<&str> = sample.messages.iter().map(ChatMessage::role).collect();
        assert_eq!(roles, ["system", "user", "assistant", "tool", "assistant"]);
        assert_eq!(sample.output.completion, "They're recalled, the page says.");
        assert_eq!(sample.metadata["client"]["claude_session"], "S-NEW");
        assert!(sample.scores.is_some());
    }
}

/// The result Claude Code 2.1.352 printed at `--max-turns 1` on a turn that called a tool, which it exits 1 on.
#[tokio::test]
async fn a_sample_claude_code_stopped_at_the_runs_limit_is_kept_unscored() {
    use mirage_chat::EngineSubject;
    use mirage_eval::{EvalDeps, EvalOptions, RunControl, run_eval};
    use mirage_model::ScriptedModel;

    let s = Setup::new().await;
    let mut capped = events()[..3].to_vec();
    capped.push(json!({"type": "result", "subtype": "error_max_turns", "is_error": true, "num_turns": 2, "stop_reason": "tool_use", "terminal_reason": "max_turns", "session_id": "S-NEW",
        "errors": ["Reached maximum number of turns (1)"]}));
    s.fake.script(&capped, 1);
    let subject = Arc::new(EngineSubject::new(Arc::new(s.engine()), mirage_chat::Client::ClaudeCode));
    let judge = Arc::new(ScriptedModel::default());
    let deps = EvalDeps::new(Arc::new(ScriptedModel::default()), judge.clone(), None).through(subject);
    let options = EvalOptions {
        epochs: 1,
        snapshot_dir: s.dir.path().join("snapshots"),
        log_dir: s.dir.path().join("logs"),
        live: false,
        max_connections: 1,
        max_model_calls: 1,
        engine: mirage_eval::JudgeEngine::ClaudeCode,
        ..EvalOptions::new(s.env.path(), "haiku-5-5")
    };
    let run = run_eval(&options, deps, RunControl::default()).await.unwrap();
    assert!(s.fake.calls().iter().all(|call| call.arg_after("--max-turns") == Some("1")), "the run's limit is the client's");
    assert!(judge.requests().is_empty(), "nothing to judge");
    let log = mirage_inspect::read_eval_log(&run.path, false).unwrap();
    for sample in log.samples.as_ref().unwrap() {
        assert!(sample.error.is_none(), "{:?}", sample.error);
        assert_eq!(sample.metadata["unscored"], "max_model_calls");
        assert_eq!(serde_json::to_value(&sample.limit).unwrap(), json!({"type": "custom", "limit": 1.0, "reason": "max_model_calls"}));
        let roles: Vec<&str> = sample.messages.iter().map(ChatMessage::role).collect();
        assert_eq!(roles, ["system", "user", "assistant", "tool"], "what it did before the limit is kept");
    }
}

#[tokio::test]
async fn a_sample_claude_code_failed_on_keeps_what_its_calls_used() {
    use mirage_chat::EngineSubject;
    use mirage_eval::{EvalDeps, EvalOptions, RunControl, run_eval};
    use mirage_model::ScriptedModel;

    let s = Setup::new().await;
    let mut failed = events();
    failed[5] = json!({"type": "result", "subtype": "error_during_execution", "is_error": true, "session_id": "S-NEW", "result": "API Error: 529 Overloaded",
        "modelUsage": {"claude-haiku-5-5": {"inputTokens": 1200, "outputTokens": 80, "cacheCreationInputTokens": 0, "cacheReadInputTokens": 0, "thinkingTokens": 0}}});
    s.fake.script(&failed, 1);
    let subject = Arc::new(EngineSubject::new(Arc::new(s.engine()), mirage_chat::Client::ClaudeCode));
    let deps = EvalDeps::new(Arc::new(ScriptedModel::default()), Arc::new(ScriptedModel::default()), None).through(subject);
    let options = EvalOptions {
        epochs: 1,
        snapshot_dir: s.dir.path().join("snapshots"),
        log_dir: s.dir.path().join("logs"),
        live: false,
        max_connections: 1,
        engine: mirage_eval::JudgeEngine::ClaudeCode,
        ..EvalOptions::new(s.env.path(), "haiku-5-5")
    };
    let run = run_eval(&options, deps, RunControl::default()).await.unwrap();
    let log = mirage_inspect::read_eval_log(&run.path, false).unwrap();
    for sample in log.samples.as_ref().unwrap() {
        assert!(sample.error.as_ref().unwrap().message.contains("529"), "{:?}", sample.error);
        assert_eq!(sample.model_usage["anthropic/claude-haiku-5-5"].total_tokens, 1280);
    }
}

#[test]
fn claude_codes_list_gives_each_models_effort_levels_and_no_default() {
    let list = catalogue(&models_answer()).unwrap();
    let opus = list.find("opus-5-5").unwrap().levels.clone().unwrap();
    assert_eq!(opus.levels, ["low", "medium", "high", "xhigh", "max"]);
    assert_eq!(opus.default, None, "Claude Code doesn't say which it uses unasked");
    let with_ultracode = json!({"type": "control_response", "response": {"subtype": "success", "request_id": "mirage-models", "response": {"models": [
        {"value": "opus", "resolvedModel": "claude-opus-5-5", "displayName": "Opus 5.5", "supportedEffortLevels": ["low", "max", "ultracode"]}
    ]}}});
    let listed = catalogue(&with_ultracode.to_string()).unwrap();
    assert_eq!(listed.find("opus-5-5").unwrap().levels.as_ref().unwrap().levels, ["low", "max"], "ultracode changes the loop as well");
}

#[tokio::test]
async fn a_turn_asked_for_a_level_runs_claude_code_with_that_effort() {
    let s = Setup::new().await;
    let svc = s.service(s.engine());
    let chat = svc.create(s.new_chat()).await.unwrap();
    let reply = svc.send_at(&chat.id, None, &[None], "Has the widget been recalled?", None, &"xhigh".parse().unwrap()).unwrap()[1].clone();
    svc.wait(&chat.id).await.unwrap();
    let node = svc.chat(&chat.id).unwrap().nodes[&reply.id].clone();
    assert_eq!(node.status, Status::Done, "{:?}", node.error);
    assert_eq!(node.level.as_deref(), Some("xhigh"));
    let turn = s.fake.calls().into_iter().find(|c| c.argv.contains(&"--model".to_owned())).unwrap();
    assert_eq!(turn.arg_after("--effort"), Some("xhigh"));

    let plain = svc.send(&chat.id, &[Some(reply.id)], "And now?", None).unwrap()[1].clone();
    svc.wait(&chat.id).await.unwrap();
    let node = svc.chat(&chat.id).unwrap().nodes[&plain.id].clone();
    assert_eq!(node.level, None, "Claude Code's default is its own");
    assert!(s.fake.calls().iter().rfind(|c| c.argv.contains(&"--model".to_owned())).unwrap().arg_after("--effort").is_none());
}
