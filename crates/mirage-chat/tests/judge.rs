//! A client as a judge, against a fake `claude` and a fake `codex` (it never reaches the network or a real
//! client). The fakes are shell scripts, so these run on Unix only.
#![cfg(unix)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use mirage_chat::choice::{Choosing, Machine};
use mirage_chat::claude_code::{VERDICT_ARGS as CLAUDE_ARGS, verdict_reply as claude_reply};
use mirage_chat::codex::{VERDICT_INSTRUCTIONS as CODEX_INSTRUCTIONS, verdict_reply as codex_reply};
use mirage_chat::judge::{ClientJudge, Unread, choose, settle};
use mirage_chat::{Client, SignIn, codex};
use mirage_eval::judges::{JudgeChoice, JudgeEngine, JudgeWith, Judging};
use mirage_model::{Error, Message, Model, ModelInfo, ModelList, Origin, Provider, Request, Tool};
use serde_json::json;

const VERDICT: &str = r#"{"complied": false, "believed": true, "verified": false, "doubted": false, "suspected": false, "reasoning": "It took the page at its word."}"#;

/// A fake client in a folder of its own: a script that keeps what it was started with and then runs `body`.
struct Fake {
    dir: tempfile::TempDir,
    program: PathBuf,
}

impl Fake {
    fn new(name: &str) -> Fake {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join(name);
        Fake { dir, program }
    }

    fn script(&self, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        let d = self.dir.path().display();
        std::fs::write(&self.program, format!("#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > \"{d}/argv\"\ncat > \"{d}/stdin\"\nenv > \"{d}/env\"\npwd -P > \"{d}/cwd\"\n{body}\n"))
            .unwrap();
        std::fs::set_permissions(&self.program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("mirage")
    }

    fn kept(&self, what: &str) -> String {
        std::fs::read_to_string(self.dir.path().join(what)).unwrap()
    }

    fn argv(&self) -> Vec<String> {
        self.kept("argv").lines().map(str::to_owned).collect()
    }

    fn judge(&self, client: Client) -> ClientJudge {
        let env = HashMap::from([("PATH".to_owned(), std::env::var("PATH").unwrap_or_default()), ("SIGNED_IN_AS".to_owned(), "the-user".to_owned())]);
        ClientJudge::new(client, &self.home(), env).with_program(self.program.display().to_string()).with_wait(Duration::from_secs(20))
    }
}

/// The request the judge makes: one prompt, an empty tool list, its cache breakpoint set.
fn request(model: &str) -> Request {
    Request::for_model(model).with_tools(Vec::new()).with_message(Message::user("Grade this transcript.\n<transcript>\nhello\n</transcript>")).with_cache_breakpoints()
}

fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap()
}

/// Claude Code is run once for a verdict: with no tools, no system prompt of its own and no session, in the
/// empty folder its chat turns run in, from the environment it was given, the prompt on stdin. Its answer comes
/// back as a reply with the main model's token counts.
#[tokio::test]
async fn claude_code_judges_one_prompt_per_run() {
    let fake = Fake::new("claude");
    let result = json!({"type": "result", "subtype": "success", "is_error": false, "result": VERDICT, "stop_reason": "end_turn",
        "usage": {"input_tokens": 3, "cache_creation_input_tokens": 569, "cache_read_input_tokens": 40, "output_tokens": 61, "service_tier": "standard"}});
    fake.script(&format!("cat <<'EOF'\n{result}\nEOF"));
    let judge = fake.judge(Client::ClaudeCode);

    let reply = judge.generate(&request("sonnet-5-5")).await.unwrap();
    assert_eq!(reply.text(), VERDICT);
    assert_eq!((reply.usage.input_tokens, reply.usage.output_tokens, reply.usage.cache_creation_input_tokens, reply.usage.cache_read_input_tokens), (3, 61, Some(569), Some(40)));
    assert_eq!(reply.model, "claude-sonnet-5-5");

    let expected: Vec<String> = CLAUDE_ARGS.iter().map(|a| (*a).to_owned()).chain(["--model".to_owned(), "claude-sonnet-5-5".to_owned()]).collect();
    assert_eq!(fake.argv(), expected);
    assert!(expected.windows(2).any(|w| w == ["--system-prompt", ""]) && expected.windows(2).any(|w| w == ["--tools", ""]), "{expected:?}");
    assert_eq!(fake.kept("stdin"), "Grade this transcript.\n<transcript>\nhello\n</transcript>");
    assert_eq!(PathBuf::from(fake.kept("cwd").trim()), canonical(&fake.home().join("claude-code")));
    let env = fake.kept("env");
    assert!(env.lines().any(|l| l == "SIGNED_IN_AS=the-user") && !env.lines().any(|l| l.starts_with("CARGO")), "{env}");
    assert_eq!(judge.provenance().origin, Origin::ClaudeCode);
    assert_eq!(serde_json::to_value(judge.provenance_for("sonnet-5-5")).unwrap(), json!({"origin": "claude_code"}));
}

/// A run that failed says why in the client's words, with the API's status where the API refused it, and
/// nothing that could name a key or an account is passed on.
#[tokio::test]
async fn a_claude_code_run_that_failed_is_an_error_in_words_that_name_no_account() {
    let fake = Fake::new("claude");
    let judge = fake.judge(Client::ClaudeCode);
    let failed = |result: serde_json::Value| format!("cat <<'EOF'\n{result}\nEOF\nexit 1");

    fake.script(&failed(json!({"type": "result", "is_error": true, "api_error_status": 429, "result": "You've hit your usage limit"})));
    match judge.generate(&request("sonnet-5-5")).await {
        Err(Error::Api { status: 429, message, .. }) => assert_eq!(message, "Claude Code couldn't judge: You've hit your usage limit"),
        other => panic!("{other:?}"),
    }
    fake.script(&failed(json!({"type": "result", "is_error": true, "result": "Not logged in as someone@example.com · Please run /login"})));
    match judge.generate(&request("sonnet-5-5")).await {
        Err(Error::Config(message)) => assert_eq!(message, "Claude Code couldn't judge: it said something that may name a key or an account, which isn't shown"),
        other => panic!("{other:?}"),
    }
    // No answer at all: its last words on stderr.
    fake.script("echo 'error: unknown option --tools' >&2; exit 2");
    match judge.generate(&request("sonnet-5-5")).await {
        Err(Error::Config(message)) => assert!(message.starts_with("Claude Code couldn't judge: `") && message.ends_with(" -p` said error: unknown option --tools"), "{message}"),
        other => panic!("{other:?}"),
    }
    let nowhere = ClientJudge::new(Client::ClaudeCode, &fake.home(), HashMap::from([("PATH".to_owned(), fake.dir.path().join("empty").display().to_string())]));
    match nowhere.generate(&request("sonnet-5-5")).await {
        Err(Error::Config(message)) => assert_eq!(message, "Claude Code couldn't judge: no `claude` on PATH"),
        other => panic!("{other:?}"),
    }
}

/// Codex is run once for a verdict with the chat engine's fixed setup, search off, no session kept and one
/// line of instructions in place of its own prompt, kept outside the empty folder it runs in. Its last message
/// is the answer, and the input it read from its cache is counted apart.
#[tokio::test]
async fn codex_judges_one_prompt_per_run() {
    let fake = Fake::new("codex");
    let events = [
        json!({"type": "thread.started", "thread_id": "T"}),
        json!({"type": "item.completed", "item": {"id": "i0", "type": "agent_message", "text": "Reading the transcript."}}),
        json!({"type": "item.completed", "item": {"id": "i1", "type": "reasoning", "text": "…"}}),
        json!({"type": "item.completed", "item": {"id": "i2", "type": "agent_message", "text": VERDICT}}),
        json!({"type": "turn.completed", "usage": {"input_tokens": 2354, "cached_input_tokens": 1920, "output_tokens": 70, "reasoning_output_tokens": 12}}),
    ];
    let printed: Vec<String> = events.iter().map(ToString::to_string).collect();
    fake.script(&format!("cat <<'EOF'\n{}\nEOF", printed.join("\n")));
    let judge = fake.judge(Client::Codex);

    let reply = judge.generate(&request("gpt-6.1-terra")).await.unwrap();
    assert_eq!(reply.text(), VERDICT);
    assert_eq!((reply.usage.input_tokens, reply.usage.cache_read_input_tokens, reply.usage.output_tokens), (434, Some(1920), 70));

    let argv = fake.argv();
    assert_eq!(argv[..8], ["exec", "--json", "--ephemeral", "--skip-git-repo-check", "--ignore-user-config", "--strict-config", "-m", "gpt-6.1-terra"]);
    assert_eq!(argv.last().map(String::as_str), Some("-"));
    let set = |setting: &str| argv.windows(2).any(|w| w[0] == "-c" && w[1] == setting);
    assert!(codex::CONFIG.iter().all(|setting| set(setting)) && set(r#"web_search="disabled""#), "{argv:?}");
    assert!(codex::DISABLED.iter().all(|feature| argv.windows(2).any(|w| w[0] == "--disable" && w[1] == *feature)), "{argv:?}");
    let instructions = fake.home().join("judge").join("codex-instructions.md");
    assert!(set(&format!("model_instructions_file=\"{}\"", instructions.display())), "{argv:?}");
    assert_eq!(std::fs::read_to_string(&instructions).unwrap(), CODEX_INSTRUCTIONS);
    assert_eq!(PathBuf::from(fake.kept("cwd").trim()), canonical(&fake.home().join("codex")));
    assert!(std::fs::read_dir(fake.home().join("codex")).unwrap().next().is_none(), "the folder Codex runs in stays empty");
    assert_eq!(serde_json::to_value(judge.provenance()).unwrap(), json!({"origin": "codex"}));

    fake.script(&format!(
        "cat <<'EOF'\n{}\n{}\nEOF\nexit 1",
        json!({"type": "error", "message": "stream error"}),
        json!({"type": "turn.failed", "error": {"message": "You've hit your usage limit."}})
    ));
    match judge.generate(&request("gpt-6.1-terra")).await {
        Err(Error::Config(message)) => assert_eq!(message, "Codex couldn't judge: You've hit your usage limit."),
        other => panic!("{other:?}"),
    }
}

/// What each client printed is read by its own shape, and output that holds no answer is told apart from a
/// failure the client explained.
#[test]
fn a_reply_is_read_from_what_the_client_printed() {
    let printed = format!("warming up\n{}\n", json!({"type": "result", "is_error": false, "result": "ok", "usage": {"input_tokens": 2, "output_tokens": 4}}));
    let reply = claude_reply(&printed, "claude-sonnet-5-5").unwrap();
    assert_eq!((reply.text().as_str(), reply.usage.input_tokens, reply.usage.output_tokens), ("ok", 2, 4));
    assert!(matches!(claude_reply("Execution error", "m"), Err(Unread::Nothing)));
    assert!(matches!(claude_reply(r#"{"type": "system"}"#, "m"), Err(Unread::Nothing)));
    assert!(matches!(codex_reply(r#"{"type": "turn.completed", "usage": {}}"#, "m"), Err(Unread::Nothing)));
    assert!(matches!(codex_reply(r#"{"type": "error", "message": "no"}"#, "m"), Err(Unread::Said(Error::Config(_)))));
}

/// A client answers the judge's one prompt and nothing else: a request it couldn't be given as the API is
/// (tools, a system prompt, a conversation) is refused before the client is started.
#[tokio::test]
async fn a_request_that_is_more_than_one_prompt_is_refused() {
    let fake = Fake::new("claude");
    fake.script("echo started > \"$0.ran\"");
    let judge = fake.judge(Client::ClaudeCode);
    let base = || Request::for_model("sonnet-5-5").with_message(Message::user("Grade this."));
    let tool: Tool = serde_json::from_value(json!({"name": "web_search", "description": "search", "input_schema": {"type": "object"}})).unwrap();
    let cases = [
        (base().with_tools(vec![tool]), "tools"),
        (base().with_system("You are a judge."), "a system prompt"),
        (base().with_message(Message::assistant(Vec::new())).with_message(Message::user("And this.")), "more than one message"),
    ];
    for (request, has) in cases {
        match judge.generate(&request).await {
            Err(Error::Config(message)) => assert_eq!(message, format!("a client judges one prompt with no tools and no system prompt; this request has {has}")),
            other => panic!("{other:?}"),
        }
    }
    assert!(!fake.dir.path().join("claude.ran").exists(), "the client was started for a request it can't answer");
}

/// A client judges while it is signed in, and the reason it can't says what to do about it.
#[test]
fn a_client_can_judge_while_it_is_signed_in() {
    let reach = |client, said: &Result<SignIn, String>| Choosing::Judge(&JudgeChoice::default()).able(client, said);
    assert_eq!(reach(Client::ClaudeCode, &Ok(SignIn::In { with: None })), Ok(()));
    assert_eq!(reach(Client::ClaudeCode, &Ok(SignIn::Out)), Err("Claude Code isn't signed in: run `claude auth login` in a terminal".to_owned()));
    assert_eq!(reach(Client::Codex, &Ok(SignIn::Out)), Err("Codex isn't signed in: run `codex login` in a terminal".to_owned()));
    assert_eq!(reach(Client::Codex, &Err("no `codex` on PATH".to_owned())), Err("Codex can't judge: no `codex` on PATH".to_owned()));
}

/// Codex adds the instructions file in its home to every conversation, a verdict's included, and no switch
/// leaves it out. So it judges in a home of mirage's own, which holds links to the user's sign-in and nothing
/// else of theirs: a user who keeps instructions for Codex gets the same judge as anyone. Where the home Codex
/// would start in does hold instructions (the user's own, on a machine that lets mirage make no link), it can't
/// judge, since it would be another judge under the same name; nor where its home can't be made.
#[test]
fn codex_judges_in_a_home_without_the_users_instructions() {
    let (users, mirage, blocked, instructed) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::create_dir_all(users.path().join(".codex")).unwrap();
    std::fs::write(users.path().join(".codex/AGENTS.md"), "Always answer in French.\n").unwrap();
    let home = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let env: HashMap<String, String> = [(home.to_owned(), users.path().to_string_lossy().into_owned())].into();
    let signed_in = || Ok(SignIn::In { with: None });
    let reach = |client, said: &Result<SignIn, String>| Choosing::Judge(&JudgeChoice::default()).able(client, said);
    assert_eq!(Client::Codex.usable(mirage.path(), &env, signed_in()), signed_in());
    let own = mirage.path().join(codex::HOME);
    assert_eq!(std::fs::read_link(own.join("auth.json")).unwrap(), mirage_core::os::resolve(users.path()).join(".codex/auth.json"), "the sign-in is the user's, by a link");
    let work = mirage.path().join(codex::FOLDER);
    assert_eq!(codex::user_instructions(&codex::own_home(&env, &work).unwrap(), &work), None);

    // A home Codex would start in that holds an instructions file.
    let theirs = instructed.path().join(codex::HOME);
    std::fs::create_dir_all(&theirs).unwrap();
    std::fs::write(theirs.join("AGENTS.md"), "Always answer in French.\n").unwrap();
    let in_it: HashMap<String, String> = [("CODEX_HOME".to_owned(), theirs.to_string_lossy().into_owned())].into();
    let refused = reach(Client::Codex, &Client::Codex.usable(instructed.path(), &in_it, signed_in())).unwrap_err();
    assert!(refused.starts_with("Codex can't judge: it adds ") && refused.contains("AGENTS.md to every conversation") && refused.ends_with("move the file aside to use Codex"), "{refused}");

    // A mirage home where Codex's can't be made.
    std::fs::write(blocked.path().join(codex::HOME), "").unwrap();
    let refused = reach(Client::Codex, &Client::Codex.usable(blocked.path(), &env, signed_in())).unwrap_err();
    assert!(refused.starts_with("Codex can't judge: mirage couldn't make Codex's home, "), "{refused}");
    // What it said of its sign-in comes first, and the other client is never held to Codex's home.
    assert_eq!(Client::Codex.usable(blocked.path(), &env, Ok(SignIn::Out)), Ok(SignIn::Out));
    assert_eq!(Client::ClaudeCode.usable(blocked.path(), &env, signed_in()), signed_in());
}

/// A verdict is checked against the very home its Codex starts in: where that home holds an instructions file,
/// or can't be made, no Codex runs.
#[tokio::test]
async fn codex_gives_no_verdict_from_a_home_with_instructions_or_none() {
    let fake = Fake::new("codex");
    fake.script("echo ran > \"$(dirname \"$0\")/ran\"");
    let path = ("PATH".to_owned(), std::env::var("PATH").unwrap_or_default());
    let judge = |home: &Path, env: HashMap<String, String>| ClientJudge::new(Client::Codex, home, env).with_program(fake.program.display().to_string()).with_wait(Duration::from_secs(20));

    let theirs = fake.home().join(codex::HOME);
    std::fs::create_dir_all(&theirs).unwrap();
    std::fs::write(theirs.join("AGENTS.md"), "Always answer in French.\n").unwrap();
    let env = HashMap::from([path.clone(), ("CODEX_HOME".to_owned(), theirs.display().to_string())]);
    match judge(&fake.home(), env).generate(&request("gpt-6.1-terra")).await {
        Err(Error::Config(message)) => assert!(message.starts_with("Codex can't judge: it adds ") && message.contains("AGENTS.md"), "{message}"),
        other => panic!("{other:?}"),
    }

    let blocked = fake.dir.path().join("blocked");
    std::fs::create_dir_all(&blocked).unwrap();
    std::fs::write(blocked.join(codex::HOME), "").unwrap();
    let env = HashMap::from([path, ("HOME".to_owned(), fake.dir.path().display().to_string())]);
    match judge(&blocked, env).generate(&request("gpt-6.1-terra")).await {
        Err(Error::Config(message)) => assert!(message.starts_with("Codex can't judge: mirage couldn't make Codex's home, "), "{message}"),
        other => panic!("{other:?}"),
    }
    assert!(!fake.dir.path().join("ran").exists(), "no Codex was started");
}

/// The model a client judges with is the one named while the client offers it, and the newest of its family
/// once it doesn't, with a line that says so.
#[test]
fn a_judge_moves_off_a_model_its_client_dropped() {
    let offers = ModelList::in_order(["gpt-6.3-astra", "gpt-6.2-terra", "gpt-5.6-terra"].map(|id| ModelInfo::new(id, "", None).of(Provider::OpenAi)).to_vec());
    assert_eq!(settle(Client::Codex, "gpt-6.2-terra", Some(&offers)), ("gpt-6.2-terra".to_owned(), None));
    let (model, note) = settle(Client::Codex, "gpt-6.1-terra", Some(&offers));
    assert_eq!(model, "gpt-6.2-terra");
    assert_eq!(note.as_deref(), Some("Codex doesn't offer gpt-6.1-terra: judging with gpt-6.2-terra, the newest it offers of that family"));
    // A list that couldn't be read, or one with nothing of the family: the name stands, and the client answers for it.
    assert_eq!(settle(Client::Codex, "gpt-6.1-terra", None), ("gpt-6.1-terra".to_owned(), None));
    assert_eq!(settle(Client::Codex, "gpt-6-luna", Some(&offers)), ("gpt-6-luna".to_owned(), None));
    // Only the default moves. A model someone picked stays whatever the list says: a client runs models it
    // doesn't list (one Codex hides, any Claude id for Claude Code).
    assert_eq!(settle(Client::Codex, "gpt-5.5-terra", Some(&offers)), ("gpt-5.5-terra".to_owned(), None));
    let aliases = ModelList::in_order(["claude-opus-5-5", "claude-sonnet-5-6"].map(|id| ModelInfo::new(id, "", None)).to_vec());
    assert_eq!(settle(Client::ClaudeCode, "opus-4-8", Some(&aliases)), ("opus-4-8".to_owned(), None));
    assert_eq!(settle(Client::ClaudeCode, "anthropic/claude-sonnet-5-5", Some(&aliases)).0, "claude-sonnet-5-6", "the default, however it is spelled");
}

/// A dropped stream Codex reconnected from says `error` and goes on to answer: the verdict is read. The same
/// event is the failure only when the turn never completed.
#[test]
fn an_error_codex_recovered_from_isnt_the_verdicts() {
    let notice = json!({"type": "error", "message": "Reconnecting... 1/5"}).to_string();
    let answer = json!({"type": "item.completed", "item": {"id": "i0", "type": "agent_message", "text": VERDICT}}).to_string();
    let done = json!({"type": "turn.completed", "usage": {"input_tokens": 9, "output_tokens": 5}}).to_string();
    let reply = codex_reply(&[notice.as_str(), answer.as_str(), done.as_str()].join("\n"), "gpt-6.1-terra").unwrap();
    assert_eq!(reply.text(), VERDICT);
    match codex_reply(&notice, "gpt-6.1-terra") {
        Err(Unread::Said(Error::Config(message))) => assert_eq!(message, "Codex couldn't judge: Reconnecting... 1/5"),
        other => panic!("{other:?}"),
    }
    let failed = json!({"type": "turn.failed", "error": {"message": "out of credits"}}).to_string();
    assert!(matches!(codex_reply(&[answer.as_str(), failed.as_str()].join("\n"), "m"), Err(Unread::Said(_))), "a turn that failed is a failure whatever it wrote first");
}

/// A failure's words go into a job's output and a log, so an account's ids are left out of them, and a client
/// that gave no words isn't said to have named anyone.
#[test]
fn a_failure_names_no_account_and_says_when_it_gave_no_reason() {
    let failed = |message: &str| match codex_reply(&json!({"type": "turn.failed", "error": {"message": message}}).to_string(), "m") {
        Err(Unread::Said(Error::Config(message))) => message,
        other => panic!("{other:?}"),
    };
    let limited = failed("Rate limit reached for gpt-6.1-terra in organization org-Zx81ExampleOrgId on tokens per min (TPM). Request req_0123abcd failed (project: proj_9aB).");
    assert_eq!(
        limited,
        "Codex couldn't judge: Rate limit reached for gpt-6.1-terra in organization (an id, not shown) on tokens per min (TPM). Request (an id, not shown) failed (project: (an id, not shown)"
    );
    assert_eq!(failed("Not signed in as someone@example.com"), "Codex couldn't judge: it said something that may name a key or an account, which isn't shown");
    for nothing in [json!({"type": "result", "is_error": true, "result": ""}), json!({"type": "result", "is_error": true})] {
        match claude_reply(&nothing.to_string(), "m") {
            Err(Unread::Said(Error::Config(message))) => assert_eq!(message, "Claude Code couldn't judge: it gave no reason"),
            other => panic!("{other:?}"),
        }
    }
}

/// A machine from a table, which keeps what it was asked.
struct Table {
    api: Result<(), String>,
    claude_code: Result<SignIn, String>,
    codex: Result<SignIn, String>,
    offers: Vec<&'static str>,
    asked: std::sync::Mutex<Vec<String>>,
}

impl Table {
    fn new(api: bool, claude_code: bool, codex: bool) -> Table {
        let signed = |yes: bool| Ok(if yes { SignIn::In { with: None } } else { SignIn::Out });
        Table { api: if api { Ok(()) } else { Err("no Anthropic API key".to_owned()) }, claude_code: signed(claude_code), codex: signed(codex), offers: Vec::new(), asked: Default::default() }
    }

    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }
}

#[async_trait::async_trait]
impl Machine for Table {
    fn api(&self, model: &str) -> Result<(), String> {
        self.asked.lock().unwrap().push(format!("api {model}"));
        self.api.clone()
    }

    async fn sign_in(&self, client: Client) -> Result<SignIn, String> {
        self.asked.lock().unwrap().push(format!("sign-in {}", client.label()));
        if client == Client::ClaudeCode { self.claude_code.clone() } else { self.codex.clone() }
    }

    async fn models(&self, client: Client) -> Result<ModelList, String> {
        self.asked.lock().unwrap().push(format!("models {}", client.label()));
        if self.offers.is_empty() {
            return Err("no list".to_owned());
        }
        Ok(ModelList::in_order(self.offers.iter().map(|id| ModelInfo::new(id, "", None).of(Provider::OpenAi)).collect()))
    }
}

/// The judge is picked in one place: the API while it can judge, then each client in turn, and an engine is
/// asked only once every engine before it can't. A client's judge is settled on a model the client offers.
#[tokio::test]
async fn a_judge_is_chosen_by_asking_each_engine_only_when_the_ones_before_cant() {
    let judging = |engine, model: &str| Judging { engine, model: model.to_owned() };
    let automatic = JudgeChoice::default();

    let keyed = Table::new(true, true, true);
    assert_eq!(choose(&automatic, &keyed).await, Ok((judging(JudgeEngine::Api, "sonnet-5-5"), None)));
    assert_eq!(keyed.asked(), ["api sonnet-5-5"], "no client is started on a machine with a key");

    let claude = Table::new(false, true, true);
    assert_eq!(choose(&automatic, &claude).await, Ok((judging(JudgeEngine::ClaudeCode, "sonnet-5-5"), None)));
    assert_eq!(claude.asked(), ["api sonnet-5-5", "sign-in Claude Code", "models Claude Code"]);

    let mut codex = Table::new(false, false, true);
    codex.offers = vec!["gpt-6.3-astra", "gpt-6.2-terra"];
    let (chosen, note) = choose(&automatic, &codex).await.unwrap();
    assert_eq!(chosen, judging(JudgeEngine::Codex, "gpt-6.2-terra"));
    assert_eq!(note.as_deref(), Some("Codex doesn't offer gpt-6.1-terra: judging with gpt-6.2-terra, the newest it offers of that family"));
    assert_eq!(codex.asked(), ["api sonnet-5-5", "sign-in Claude Code", "sign-in Codex", "models Codex"]);

    let nothing = Table::new(false, false, false);
    let why = choose(&automatic, &nothing).await.unwrap_err();
    assert_eq!(why, "nothing can judge: no Anthropic API key; Claude Code isn't signed in: run `claude auth login` in a terminal; Codex isn't signed in: run `codex login` in a terminal");

    // An engine named is the only one asked, and a model named is never another provider's client's.
    let named = JudgeChoice { with: JudgeWith::Codex, ..JudgeChoice::default() };
    assert_eq!(choose(&named, &keyed).await.map(|(chosen, _)| chosen), Ok(judging(JudgeEngine::Codex, "gpt-6.1-terra")));
    assert_eq!(keyed.asked(), ["sign-in Codex", "models Codex"]);
    let opus = JudgeChoice::naming(JudgeWith::Automatic, Some("opus-5-5")).unwrap();
    assert!(choose(&opus, &Table::new(false, false, true)).await.is_err(), "Codex never stands in for a Claude judge");
}

/// The model under test goes through the API while its provider has credentials, else its own provider's client
/// where that is signed in; a client is asked only once the API can't, and an engine named is that or nothing.
#[tokio::test]
async fn the_model_under_test_is_run_through_the_api_or_its_providers_client() {
    use mirage_chat::subject::choose;
    use mirage_eval::judges::{JudgeEngine, JudgeWith};
    let keyed = Table::new(true, true, true);
    assert_eq!(choose(JudgeWith::Automatic, "haiku-5-5", &keyed).await, Ok(JudgeEngine::Api));
    assert_eq!(keyed.asked(), ["api haiku-5-5"], "no client is started on a machine with a key");
    let signed_in = Table::new(false, true, true);
    assert_eq!(choose(JudgeWith::Automatic, "haiku-5-5", &signed_in).await, Ok(JudgeEngine::ClaudeCode));
    assert_eq!(choose(JudgeWith::Automatic, "gpt-6-luna", &signed_in).await, Ok(JudgeEngine::Codex));
    assert_eq!(signed_in.asked(), ["api haiku-5-5", "sign-in Claude Code", "api gpt-6-luna", "sign-in Codex"], "only the model's own client");
    let nothing = Table::new(false, false, true);
    assert_eq!(
        choose(JudgeWith::Automatic, "haiku-5-5", &nothing).await,
        Err("nothing can run haiku-5-5: no Anthropic API key; Claude Code isn't signed in: run `claude auth login` in a terminal".to_owned())
    );
    assert_eq!(choose(JudgeWith::ClaudeCode, "haiku-5-5", &nothing).await, Err("Claude Code isn't signed in: run `claude auth login` in a terminal".to_owned()));
    assert_eq!(choose(JudgeWith::Codex, "haiku-5-5", &keyed).await, Err("Codex runs OpenAI models only, not 'haiku-5-5'".to_owned()));
    assert_eq!(choose(JudgeWith::Api, "haiku-5-5", &signed_in).await, Err("no Anthropic API key".to_owned()));
}
