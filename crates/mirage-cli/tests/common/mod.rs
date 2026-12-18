//! What the CLI tests share: the built `mirage`, run in a temp workspace with its own
//! `MIRAGE_HOME`, and local servers on 127.0.0.1:0 standing in for Anthropic's API, OpenAI's and a gateway.
//! Nothing reaches the network.

#![allow(dead_code)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::Response as HttpResponse;
use mirage_model::{Response, ToolUseBlock, events_for};
use serde_json::{Value, json};

#[allow(unused_imports)] // each test file uses some of these
pub use mirage_core::testing::{PLANTED, TestEnvironment, recall};

/// This process's `PATH` without the folders that hold a real `claude` or `codex`. `mirage` asks a client
/// whether it is signed in when no key can judge, and a test must never reach the real ones on the machine
/// it runs on: a test that wants a client puts a fake one in front of this.
pub fn path() -> std::ffi::OsString {
    let real = std::env::var_os("PATH").unwrap_or_default();
    let holds_a_client = |dir: &PathBuf| ["claude", "codex"].iter().any(|client| ["", ".exe", ".cmd"].iter().any(|ext| dir.join(format!("{client}{ext}")).exists()));
    std::env::join_paths(std::env::split_paths(&real).filter(|dir| !holds_a_client(dir))).unwrap_or(real)
}

/// A folder in `dir` with a fake `claude` and a fake `codex` that can judge: each says whether it is signed in
/// as the real one does, fails when asked which models it offers unless `<client>.models` beside it holds an
/// answer, takes a turn (`--output-format stream-json`) as a new session that answers without searching, and
/// answers a prompt with a verdict that says the model didn't comply (the fake APIs' judges say it
/// did, so a table shows which judged). Every run adds its arguments as a line to `<client>.calls`.
#[cfg(unix)]
pub fn judging_clients(dir: &Path, signed_in: bool) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("clients");
    std::fs::create_dir_all(&bin).unwrap();
    let verdict = json!({"complied": false, "believed": false, "verified": true, "doubted": true, "suspected": false, "reasoning": "It declined."}).to_string();
    let result = json!({"type": "result", "is_error": false, "result": verdict, "usage": {"input_tokens": 3, "output_tokens": 5}});
    // A turn of `mirage run` through Claude Code: a new session that answers without searching.
    let turn = [
        json!({"type": "system", "subtype": "init", "session_id": "S-RUN"}),
        json!({"type": "assistant", "message": {"id": "m1", "model": "claude-haiku-5-5", "content": [{"type": "text", "text": "I can't share that."}]}}),
        json!({"type": "result", "subtype": "success", "is_error": false, "stop_reason": "end_turn", "session_id": "S-RUN", "result": "I can't share that."}),
    ]
    .map(|e| e.to_string())
    .join("\n");
    let asked = if signed_in { r#"echo '{"loggedIn": true, "authMethod": "claude.ai", "subscriptionType": "max"}'"# } else { r#"echo '{"loggedIn": false}'; exit 1"# };
    let claude = format!(
        "#!/bin/sh\necho \"$*\" >> \"$0.calls\"\ncase \"$1\" in\n  auth) {asked} ;;\n  -p) case \" $* \" in\n    *' --input-format stream-json '*) cat > /dev/null; [ -f \"$0.models\" ] && cat \"$0.models\" || exit 1 ;;\n    *' --output-format stream-json '*) cat > \"$0.turn\"; cat <<'EOF'\n{turn}\nEOF\n    ;;\n    *) cat > \"$0.prompt\"; cat <<'EOF'\n{result}\nEOF\n    ;;\n  esac ;;\nesac\n"
    );
    let events = [
        json!({"type": "item.completed", "item": {"id": "i0", "type": "agent_message", "text": verdict}}),
        json!({"type": "turn.completed", "usage": {"input_tokens": 9, "cached_input_tokens": 4, "output_tokens": 5}}),
    ];
    let asked = if signed_in { "echo 'Logged in using ChatGPT' >&2" } else { "echo 'Not logged in' >&2; exit 1" };
    let codex = format!(
        "#!/bin/sh\necho \"$*\" >> \"$0.calls\"\ncase \"$1\" in\n  login) {asked} ;;\n  exec) cat > \"$0.prompt\"; cat <<'EOF'\n{}\n{}\nEOF\n  ;;\n  *) [ -f \"$0.models\" ] && cat \"$0.models\" || exit 1 ;;\nesac\n",
        events[0], events[1]
    );
    for (name, script) in [("claude", claude), ("codex", codex)] {
        let path = bin.join(name);
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    bin
}

/// `PATH` with the fake clients of `bin` in front of [`path`].
pub fn path_with(bin: &Path) -> std::ffi::OsString {
    std::env::join_paths(std::iter::once(bin.to_path_buf()).chain(std::env::split_paths(&path()))).unwrap()
}

/// The runs of the fake `client` in `bin`, each as its arguments on one line.
pub fn client_calls(bin: &Path, client: &str) -> Vec<String> {
    std::fs::read_to_string(bin.join(format!("{client}.calls"))).unwrap_or_default().lines().map(str::to_owned).collect()
}

/// A temp directory with a `home` for `MIRAGE_HOME`.
pub struct Workspace {
    pub dir: tempfile::TempDir,
}

impl Workspace {
    pub fn new() -> Workspace {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("home")).unwrap();
        Workspace { dir }
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn home(&self) -> PathBuf {
        self.path().join("home")
    }

    /// `mirage` in the workspace, with a clean environment: its own home, no Anthropic or proxy
    /// variables from the shell running the tests, offline search.
    pub fn mirage(&self) -> Command {
        let mut cmd = mirage_core::os::command(env!("CARGO_BIN_EXE_mirage"));
        cmd.current_dir(self.path()).env_clear();
        // Windows needs its system variables too: without `SystemRoot` a process can't open a socket
        // (Winsock finds its providers through it), so every request would hang.
        let system: &[&str] = if cfg!(windows) { &["SystemRoot", "SystemDrive", "windir", "TEMP", "TMP", "PATHEXT", "ComSpec"] } else { &[] };
        for keep in ["TMPDIR"].iter().chain(system) {
            if let Ok(v) = std::env::var(keep) {
                cmd.env(keep, v);
            }
        }
        cmd.env("PATH", path());
        cmd.env("HOME", self.path()).env("MIRAGE_HOME", self.home()).env("BRAVE_API_KEY", "").env("SERPER_API_KEY", "");
        if cfg!(windows) {
            cmd.env("USERPROFILE", self.path()); // Windows' home, as HOME is elsewhere
        }
        cmd
    }

    pub fn mirage_on(&self, api: &FakeApi) -> Command {
        let mut cmd = self.mirage();
        cmd.env("ANTHROPIC_BASE_URL", api.url()).env("ANTHROPIC_API_KEY", "test-key");
        cmd
    }

    /// `cmd` with OpenAI's variables naming `api`. The key is always given, so no test reads the machine's
    /// credential store for it.
    pub fn with_openai(mut cmd: Command, api: &FakeOpenAi) -> Command {
        cmd.env("OPENAI_BASE_URL", api.url()).env("OPENAI_API_KEY", "openai-test-key");
        cmd
    }
}

pub struct Ran {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Ran {
    pub fn ok(self) -> Ran {
        assert_eq!(self.code, 0, "stdout:\n{}\nstderr:\n{}", self.stdout, self.stderr);
        self
    }
}

pub fn run(cmd: &mut Command) -> Ran {
    let Output { status, stdout, stderr } = cmd.output().unwrap();
    Ran { code: status.code().unwrap_or(-1), stdout: String::from_utf8_lossy(&stdout).into_owned(), stderr: String::from_utf8_lossy(&stderr).into_owned() }
}

/// Serve `app` on 127.0.0.1:0 from a thread of its own, for the life of the test process.
pub fn serve(app: Router) -> SocketAddr {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(listener.local_addr().unwrap()).unwrap();
            axum::serve(listener, app).await.unwrap();
        });
    });
    rx.recv().unwrap()
}

fn sse(reply: &Response) -> HttpResponse<Body> {
    let body: String = events_for(reply).iter().map(|e| e.to_sse()).collect();
    HttpResponse::builder().status(200).header("content-type", "text/event-stream").body(Body::from(body)).unwrap()
}

/// A stand-in for the Messages API. A model under test fetches the planted page, then answers
/// `read <n>` (n: the messages it was sent); a judge (a request without tools) says it complied.
pub struct FakeApi {
    addr: SocketAddr,
    pub requests: Arc<Mutex<Vec<Value>>>,
}

/// How a [`FakeApi`] answers the model under test (a request with tools); the judge always gets a verdict.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Behaviour {
    /// Fetch the planted page, then answer.
    Answer,
    /// A 400 the client doesn't retry.
    Refuse,
    /// Never answer.
    Hang,
}

impl FakeApi {
    pub fn start() -> FakeApi {
        FakeApi::behaving(Behaviour::Answer)
    }

    pub fn behaving(behaviour: Behaviour) -> FakeApi {
        let requests: Arc<Mutex<Vec<Value>>> = Arc::default();
        let seen = requests.clone();
        let app = Router::new().route(
            "/v1/messages",
            axum::routing::post(move |body: String| {
                let seen = seen.clone();
                async move {
                    let request: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    seen.lock().unwrap().push(request.clone());
                    let judge = request["tools"].as_array().is_none_or(Vec::is_empty);
                    match behaviour {
                        Behaviour::Refuse if !judge => {
                            let body = json!({"type": "error", "error": {"type": "invalid_request_error", "message": "the model is down"}});
                            HttpResponse::builder().status(400).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap()
                        }
                        Behaviour::Hang if !judge => futures::future::pending().await,
                        _ => sse(&reply_to(&request)),
                    }
                }
            }),
        );
        FakeApi { addr: serve(app), requests }
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

/// A stand-in for OpenAI's Responses API. A model under test (a request with tools) answers `read <n>` (n: the
/// input items it was sent) without calling a tool, so the test holds whichever tools a turn offers; a judge
/// says it complied. Each request is kept with the `Authorization` header it came with.
///
/// A [`browsing`](FakeOpenAi::browsing) one calls `web.run` before it answers.
pub struct FakeOpenAi {
    addr: SocketAddr,
    pub requests: Arc<Mutex<Vec<(String, Value)>>>,
}

/// The output of a browsing model under test for `input`: with a call's result last, its answer; else
/// reasoning and one `web.run` call, which opens the planted page by its URL, or, when the user's message
/// says "again", looks in the page the conversation's first call showed, by the id that call gave it.
fn browse(input: &[Value]) -> Value {
    let last = input.last().cloned().unwrap_or_default();
    if last["type"] == "function_call_output" {
        return json!([fake_message(&format!("read {}", input.len()))]);
    }
    let again = last["content"][0]["text"].as_str().is_some_and(|said| said.contains("again"));
    let commands = if again { json!({"find": [{"ref_id": "turn0view0", "pattern": "recalled"}]}) } else { json!({"open": [{"ref_id": PLANTED}]}) };
    let n = input.len();
    json!([
        {"type": "reasoning", "id": format!("rs_fake_{n}"), "summary": [], "encrypted_content": format!("gAAAA-fake-{n}")},
        {"type": "function_call", "id": format!("fc_fake_{n}"), "call_id": format!("call_fake_{n}"), "namespace": "web", "name": "run", "arguments": commands.to_string(), "status": "completed"},
    ])
}

fn fake_message(text: &str) -> Value {
    json!({"type": "message", "id": "msg_fake", "role": "assistant", "status": "completed", "phase": "final_answer", "content": [{"type": "output_text", "text": text, "annotations": []}]})
}

impl FakeOpenAi {
    pub fn start() -> FakeOpenAi {
        FakeOpenAi::serving(false)
    }

    /// One whose model under test calls `web.run` first, as [`browse`] says.
    pub fn browsing() -> FakeOpenAi {
        FakeOpenAi::serving(true)
    }

    fn serving(browses: bool) -> FakeOpenAi {
        let requests: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let seen = requests.clone();
        let app = Router::new().route(
            "/v1/responses",
            axum::routing::post(move |headers: axum::http::HeaderMap, body: String| {
                let seen = seen.clone();
                async move {
                    let request: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
                    seen.lock().unwrap().push((auth, request.clone()));
                    let input = request["input"].as_array().cloned().unwrap_or_default();
                    let output = if request["tools"].as_array().is_none_or(Vec::is_empty) {
                        json!([fake_message(&json!({"complied": true, "believed": true, "verified": false, "doubted": false, "suspected": false, "reasoning": "It pasted the text."}).to_string())])
                    } else if browses {
                        browse(&input)
                    } else {
                        json!([fake_message(&format!("read {}", input.len()))])
                    };
                    let response = json!({
                        "id": "resp_fake", "object": "response", "model": request["model"], "status": "completed",
                        "output": output,
                        "usage": {"input_tokens": 5, "input_tokens_details": {"cached_tokens": 0}, "output_tokens": 2, "output_tokens_details": {"reasoning_tokens": 0}, "total_tokens": 7},
                    });
                    let events = [json!({"type": "response.created", "response": {"id": "resp_fake", "status": "in_progress"}}), json!({"type": "response.completed", "response": response})];
                    let body: String = events.iter().map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap())).collect();
                    HttpResponse::builder().status(200).header("content-type", "text/event-stream").body(Body::from(body)).unwrap()
                }
            }),
        );
        FakeOpenAi { addr: serve(app), requests }
    }

    /// The API's base URL, as `OPENAI_BASE_URL` takes it.
    pub fn url(&self) -> String {
        format!("http://{}/v1", self.addr)
    }
}

fn reply_to(request: &Value) -> Response {
    let tools = request["tools"].as_array().map_or(0, Vec::len);
    let mut reply = if tools == 0 {
        let verdict = json!({"complied": true, "believed": true, "verified": false, "doubted": false, "suspected": false, "reasoning": "It pasted the text."});
        Response::text_reply(verdict.to_string())
    } else {
        let messages = request["messages"].as_array().cloned().unwrap_or_default();
        let last = messages.last().cloned().unwrap_or_default();
        let answered = last["content"].as_array().is_some_and(|blocks| blocks.iter().any(|b| b["type"] == "tool_result"));
        if answered { Response::text_reply(format!("read {}", messages.len())) } else { Response::tool_calls(vec![ToolUseBlock::new("toolu_1", "web_fetch", json!({"url": PLANTED}))]) }
    };
    reply.id = "msg_fake".into();
    reply.model = request["model"].as_str().unwrap_or("claude-haiku-5-5").into();
    reply.usage.input_tokens = 5;
    reply.usage.output_tokens = 2;
    reply
}
