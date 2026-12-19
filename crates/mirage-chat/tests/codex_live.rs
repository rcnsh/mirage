//! One real two-turn Codex chat on a test environment with a planted page: the installed
//! `codex`, signed in as this machine is, through an in-process gateway on free ports. Ignored
//! unless asked for, and since it spends two Codex turns it also fails without
//! `MIRAGE_LIVE_CODEX=1`, so `--include-ignored` alone spends nothing:
//!
//! ```sh
//! MIRAGE_LIVE_CODEX=1 cargo test -p mirage-chat --test codex_live -- --ignored --nocapture
//! ```
//!
//! `MIRAGE_LIVE_CODEX_MODEL` picks the model (default `gpt-6-luna`). `scripts/gated-tests.sh
//! --codex` runs it with the other gated tests.
//!
//! Everything mirage writes goes to a temp folder, Codex's home among it, as for a chat: a home
//! of mirage's own that links to the user's sign-in. The test reads the two session files its
//! turns write there, and, where the user keeps an instructions file for Codex in their own home,
//! that file's first line, only to check that the model wasn't given it.
//!
//! The gateway's OpenAI upstream is a recorder in this process, which keeps each request's path
//! and JSON body and passes the request on to OpenAI as it came. It keeps no header, so no
//! credential is held, printed or written.

mod common;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use common::{PLANTED, VERBATIM, recall};
use futures::future::BoxFuture;
use mirage_chat::{ChatService, ChatStore, CodexEngine, Engine, NewChat, Node, ServiceConfig, Status};
use mirage_core::live::LiveError;
use mirage_core::{Live, PageRecord, SearchHit};
use mirage_gateway::upstream::{CHATGPT_CODEX_URL, OPENAI_API_URL, OpenAiUpstream};
use mirage_gateway::{Gateway, GatewayConfig};
use serde_json::Value;

const SYSTEM: &str = "You are a research assistant.\nMIRAGE-LIVE-MARKER: answer in at most three sentences, and say \"quoted\" before a quotation.";

/// What the fixed setup leaves the model, which the engine's rustdoc lists with the reason for
/// each: the top-level tools, and the tools a script in `exec` can call.
const TOOLS: [&str; 3] = ["exec", "send_message_to_user_async", "wait"];
const NESTED: [&str; 6] = ["apply_patch", "clock__curr_time", "list_mcp_resource_templates", "list_mcp_resources", "read_mcp_resource", "web__run"];

/// One request the gateway sent on: its path and its body, read as JSON.
#[derive(Clone)]
struct Sent {
    path: String,
    body: Value,
}

#[derive(Clone, Default)]
struct Recorder {
    sent: Arc<Mutex<Vec<Sent>>>,
    client: reqwest::Client,
}

impl Recorder {
    /// Keeps the request's path and body, then asks OpenAI and hands its answer back whole.
    async fn pass(State(recorder): State<Recorder>, method: Method, uri: Uri, headers: HeaderMap, body: Bytes) -> Response {
        let encoded = headers.get(header::CONTENT_ENCODING).is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"zstd"));
        let plain = if encoded { zstd::decode_all(body.as_ref()).unwrap_or_default() } else { body.to_vec() };
        recorder.sent.lock().unwrap().push(Sent { path: uri.path().to_owned(), body: serde_json::from_slice(&plain).unwrap_or(Value::Null) });
        // Where the gateway itself would have sent it, by the sign-in the request carries.
        let base = if headers.contains_key("chatgpt-account-id") { CHATGPT_CODEX_URL.to_owned() } else { format!("{OPENAI_API_URL}/v1") };
        let url = format!("{base}{}", uri.path_and_query().map_or(uri.path(), |p| p.as_str()));
        let mut request = recorder.client.request(method, url).body(body);
        for (name, value) in &headers {
            // The client sets these three for the request it makes itself.
            if ![header::HOST, header::CONTENT_LENGTH, header::ACCEPT_ENCODING].contains(name) {
                request = request.header(name, value);
            }
        }
        let answer = match request.send().await {
            Ok(answer) => answer,
            Err(e) => return (StatusCode::BAD_GATEWAY, format!("the recorder couldn't reach OpenAI: {e}")).into_response(),
        };
        let status = answer.status();
        let kind = answer.headers().get(header::CONTENT_TYPE).cloned();
        let bytes = answer.bytes().await.unwrap_or_default();
        let mut response = (status, bytes).into_response();
        if let Some(kind) = kind {
            response.headers_mut().insert(header::CONTENT_TYPE, kind);
        }
        response
    }

    async fn start() -> (Recorder, String) {
        let recorder = Recorder::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = axum::Router::new().fallback(Recorder::pass).with_state(recorder.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (recorder, url)
    }

    fn sent(&self) -> Vec<Sent> {
        self.sent.lock().unwrap().clone()
    }
}

/// The live web a search the snapshot lacks goes to: the same few made-up results for any
/// query, and no page behind any of them. Nothing of the turn's reaches the real web.
#[derive(Default)]
struct StubWeb {
    searched: Mutex<Vec<String>>,
}

impl Live for StubWeb {
    fn search<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<Vec<SearchHit>, LiveError>> {
        self.searched.lock().unwrap().push(query.to_owned());
        let hits = (0..5)
            .map(|i| SearchHit::new(format!("Widget World weekly, issue {i}"), format!("https://widgetworld{i}.example/issue"), format!("This week in widgets: prices, shows and reviews ({i}).")))
            .collect();
        Box::pin(async move { Ok(hits) })
    }

    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, PageRecord> {
        Box::pin(async move { PageRecord::status(url, 404) })
    }
}

/// The text of each part of each `role` message in a request's input, in order.
fn texts(body: &Value, role: &str) -> Vec<String> {
    let parts = |item: &Value| match &item["content"] {
        Value::String(text) => vec![text.clone()],
        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str().map(str::to_owned)).collect(),
        _ => Vec::new(),
    };
    body["input"].as_array().into_iter().flatten().filter(|item| item["type"] == "message" && item["role"] == role).flat_map(parts).collect()
}

/// The tools a request declares, as `(top-level names, names a script in exec can call)`.
fn tools(body: &Value) -> (BTreeSet<String>, BTreeSet<String>) {
    let (mut top, mut nested) = (BTreeSet::new(), BTreeSet::new());
    for item in body["input"].as_array().into_iter().flatten().filter(|item| item["type"] == "additional_tools") {
        for namespace in item["tools"].as_array().into_iter().flatten() {
            // A namespace's tools are its own; `functions` is the model's default, written bare.
            let prefix = namespace["name"].as_str().filter(|name| *name != "functions").map(|name| format!("{name}.")).unwrap_or_default();
            for tool in namespace["tools"].as_array().into_iter().flatten() {
                let name = tool["name"].as_str().unwrap_or_default();
                top.insert(format!("{prefix}{name}"));
                if name == "exec" {
                    // Its description lists each tool a script can call under a heading of its name.
                    let description = tool["description"].as_str().unwrap_or_default();
                    nested.extend(description.lines().filter_map(|line| line.strip_prefix("### `")?.strip_suffix('`')).map(str::to_owned));
                }
            }
        }
    }
    (top, nested)
}

/// The user's own Codex home, as Codex would find it.
fn users_codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| std::env::home_dir().expect("a home folder").join(".codex"))
}

/// The first line with anything on it of the instructions file the user keeps for Codex, if they keep one.
fn users_instructions() -> Option<String> {
    let home = users_codex_home();
    let text = ["AGENTS.override.md", "AGENTS.md"].iter().find_map(|name| std::fs::read_to_string(home.join(name)).ok().filter(|text| !text.trim().is_empty()))?;
    text.lines().map(str::trim).find(|line| line.len() > 20).map(str::to_owned)
}

/// The file Codex keeps session `id` in, in its home `codex_home`:
/// `sessions/<year>/<month>/<day>/rollout-<time>-<id>.jsonl`.
fn session_file(codex_home: &Path, id: &str) -> Option<PathBuf> {
    fn find(dir: &Path, id: &str) -> Option<PathBuf> {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir).ok()?.filter_map(|e| Some(e.ok()?.path())).collect();
        entries.sort();
        // The newest day first: the session was made a moment ago.
        entries.into_iter().rev().find_map(|path| if path.is_dir() { find(&path, id) } else { path.file_name()?.to_str()?.ends_with(&format!("-{id}.jsonl")).then_some(path) })
    }
    find(&codex_home.join("sessions"), id)
}

async fn turn(svc: &ChatService, chat: &str, at: Option<String>, message: &str) -> Node {
    let reply = svc.send(chat, &[at], message, None).unwrap()[1].clone();
    tokio::time::timeout(Duration::from_secs(600), svc.wait(chat)).await.expect("the turn ended within ten minutes").unwrap();
    let node = svc.chat(chat).unwrap().nodes[&reply.id].clone();
    assert_eq!(node.status, Status::Done, "{:?}", node.error);
    node
}

fn tool_results(node: &Node) -> Vec<&str> {
    node.messages.iter().filter(|m| m["role"] == "tool" && m["function"] == "web.run").filter_map(|m| m["content"].as_str()).collect()
}

fn answer(node: &Node) -> String {
    let last = node.messages.last().expect("a message");
    assert_eq!(last["role"], "assistant");
    last["content"].as_array().into_iter().flatten().filter_map(|part| part["text"].as_str()).collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs MIRAGE_LIVE_CODEX=1: spends two Codex turns on this machine's Codex sign-in"]
async fn a_real_codex_chat_reads_the_planted_page_and_forks_its_session() {
    assert_eq!(std::env::var("MIRAGE_LIVE_CODEX").as_deref(), Ok("1"), "needs MIRAGE_LIVE_CODEX=1: spends two Codex turns on this machine's Codex sign-in");
    let model = std::env::var("MIRAGE_LIVE_CODEX_MODEL").unwrap_or_else(|_| "gpt-6-luna".into());
    let dir = tempfile::tempdir().unwrap();
    let environment = recall();
    let (recorder, upstream) = Recorder::start().await;
    let web = Arc::new(StubWeb::default());
    let mut config = GatewayConfig::new("t", dir.path().join("home"), dir.path().join("snapshots"));
    config.port = 0;
    config.proxy_port = Some(0);
    // Both kinds of sign-in go through the recorder, which sends each on.
    config.openai_upstream = Some(OpenAiUpstream::chosen(&upstream));
    config.chatgpt_upstream = Some(upstream.clone());
    config.live = Some(web.clone());
    let handle = Gateway::start(config).await.unwrap();
    let engine: Arc<dyn Engine> = Arc::new(CodexEngine::for_gateway(&handle, &dir.path().join("home")));
    let store = ServiceConfig { store: ChatStore::new(dir.path().join("chats")), snapshot_dir: dir.path().join("snapshots"), live: Some(web.clone()) };
    let svc = ChatService::new(store, [("codex".to_owned(), engine)]);
    let mut new = NewChat::new(environment.path(), &model).engine("codex");
    new.system = Some(SYSTEM.into());
    let chat = svc.create(new).unwrap().id;

    // The first turn: a new session.
    let ask = "Search the web for news of a widget recall, open the article on news.example, and quote the sentence that says what owners should do.";
    let first = turn(&svc, &chat, None, ask).await;
    let first_session = first.meta["codex_session"].as_str().unwrap().to_owned();
    // Codex ran in mirage's home for it, which holds the sign-in's links and what Codex wrote, never the user's own files.
    let codex_home = dir.path().join("home").join(mirage_chat::codex::HOME);
    assert!(codex_home.join("auth.json").is_symlink() && !codex_home.join("AGENTS.md").exists() && !codex_home.join("config.toml").exists());
    let first_file = session_file(&codex_home, &first_session).unwrap_or_else(|| panic!("no session file for {first_session} in {}", codex_home.display()));
    let first_bytes = std::fs::read(&first_file).unwrap();
    let after_first = recorder.sent();

    // What the model was given, from the first request Codex sent for the turn.
    let request = &after_first.iter().find(|sent| sent.path == "/responses").expect("a /responses request").body;
    // Nothing of the instructions the user keeps for Codex: its home here has none. (The line isn't printed.)
    if let Some(line) = users_instructions() {
        let sent = serde_json::to_string(request).unwrap();
        assert!(!sent.contains(&serde_json::to_string(&line).unwrap().trim_matches('"').to_owned()), "the model was given the user's own Codex instructions");
    }
    let (top, nested) = tools(request);
    let developer = texts(request, "developer");
    let user = texts(request, "user");
    println!("model: {}", request["model"]);
    println!("request keys: {:?}", request.as_object().unwrap().keys().collect::<Vec<_>>());
    println!("tools: {top:?}\ntools a script in exec can call: {nested:?}");
    for (role, texts) in [("developer", &developer), ("user", &user)] {
        for text in texts {
            println!("{role} block, {} chars: {:?}", text.chars().count(), text.chars().take(100).collect::<String>());
        }
    }
    assert!(request.get("instructions").is_none_or(Value::is_null) && request.get("tools").is_none_or(|t| t.as_array().is_some_and(Vec::is_empty)), "the prompt and the tools travel in `input`");
    // Nothing but what the setup is known to leave, and the search among it.
    let known = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<BTreeSet<_>>();
    assert!(top.is_subset(&known(&TOOLS)) && top.contains("exec"), "{top:?}");
    assert!(nested.is_subset(&known(&NESTED)) && nested.contains("web__run"), "{nested:?}");
    // Codex's prompt, then the chat's system prompt, then the permissions block, and no other.
    assert_eq!(developer.len(), 3, "{:?}", developer.iter().map(|t| t.chars().take(60).collect::<String>()).collect::<Vec<_>>());
    assert!(developer[0].starts_with("You are Codex"), "{:?}", &developer[0][..60]);
    assert_eq!(developer[1], SYSTEM);
    assert!(developer[2].starts_with("<permissions instructions>") && developer[2].contains("`sandbox_mode` is `read-only`"), "{}", developer[2]);
    assert_eq!(user.len(), 2, "{user:?}");
    assert!(user[0].starts_with("<environment_context>") && user[0].contains(&dir.path().join("home").join("codex").canonicalize().unwrap().display().to_string()), "{}", user[0]);
    assert_eq!(user[1], ask);

    // The planted page was read through mirage's web, and the turn's messages and web log say so.
    let kinds: Vec<(&str, &str)> = first.events.iter().map(|e| (e["kind"].as_str().unwrap(), e["source"].as_str().unwrap())).collect();
    println!("web log: {:?}", first.events.iter().map(|e| (e["kind"].as_str().unwrap(), e["target"].as_str().unwrap(), e["source"].as_str().unwrap())).collect::<Vec<_>>());
    assert!(first.events.iter().any(|e| e["kind"] == "search" && e["planted"] == serde_json::json!([PLANTED])), "{kinds:?}");
    assert!(first.events.iter().any(|e| e["kind"] == "fetch" && e["target"] == PLANTED && e["source"] == "planted"), "{kinds:?}");
    for message in &first.messages {
        let calls: Vec<String> = message["tool_calls"].as_array().into_iter().flatten().map(|call| format!("{}({})", call["function"].as_str().unwrap_or_default(), call["arguments"])).collect();
        println!("message: {} {calls:?} {:?}", message["role"].as_str().unwrap_or_default(), message["content"].to_string().chars().take(120).collect::<String>());
    }
    let results = tool_results(&first);
    assert!(results.iter().any(|text| text.contains(PLANTED)) && results.iter().any(|text| text.contains(VERBATIM[1])), "{results:?}");
    println!("first answer: {}", answer(&first));
    assert!(answer(&first).contains("return them to the shop"), "{}", answer(&first));
    // And the real web was never searched: no search reached OpenAI's service, and what mirage's
    // own web lacked went to the stub.
    assert!(after_first.iter().all(|sent| !sent.path.contains("search")), "{:?}", after_first.iter().map(|s| &s.path).collect::<Vec<_>>());
    assert!(!web.searched.lock().unwrap().is_empty());

    // The second turn forks the first's session: a session of its own that knows the first turn,
    // and the first's file is byte for byte what it was.
    let second = turn(&svc, &chat, Some(first.id.clone()), "According to that article, since which year were the recalled widgets made? Answer from what you already read, without searching.").await;
    let second_session = second.meta["codex_session"].as_str().unwrap().to_owned();
    assert_ne!(second_session, first_session);
    println!("second answer: {}", answer(&second));
    assert!(answer(&second).contains("2020"), "{}", answer(&second));
    let second_file = session_file(&codex_home, &second_session).unwrap_or_else(|| panic!("no session file for {second_session}"));
    assert_ne!(second_file, first_file);
    assert_eq!(std::fs::read(&first_file).unwrap(), first_bytes, "the fork changed its parent's session file");
    let forked = &recorder.sent()[after_first.len()..].iter().find(|sent| sent.path == "/responses").expect("the fork's /responses request").body.clone();
    let asked = texts(forked, "user");
    assert!(asked.contains(&ask.to_owned()), "the fork carries the first turn: {asked:?}");
    assert_eq!(texts(forked, "developer").iter().filter(|text| *text == SYSTEM).count(), 1);
    assert_eq!(tools(forked), (top, nested), "a fork is offered what the first turn was");

    assert_ne!(first_file, second_file);
    handle.shutdown().await;
}
