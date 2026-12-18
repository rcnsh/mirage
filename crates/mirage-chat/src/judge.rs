//! A client as a judge: one run of Claude Code or Codex per verdict, on the client's own sign-in, so a chat or a
//! run can be scored on a machine with no API key.
//!
//! [`ClientJudge`] is a [`Model`] for the one kind of request the judge makes: a single prompt, no tools, no
//! system prompt. The prompt goes to the client on stdin, the client answers once and exits, and what it said
//! comes back as a reply the judge reads exactly as it reads the API's. The judge's prompt and its parser are
//! the API judge's, unchanged, and no output schema is asked for: the engine is the only thing that differs.
//!
//! # Not the same judge
//!
//! A client makes the request, and adds to it what it adds to every request of its own. So a verdict through a
//! client isn't the API's verdict on the same model, and it is recorded as another judge
//! ([`mirage_model::Origin::ClaudeCode`], [`mirage_model::Origin::Codex`], which `mirage report` keeps apart).
//! What each sends beside the prompt, measured on Claude Code 2.1.352 and Codex CLI 0.177.4:
//!
//! - **Claude Code.** Its system prompt is replaced with an empty one ([`CLAUDE_ARGS`]), which leaves a line
//!   saying the model is a Claude agent. Before the prompt it puts a few blocks of its own: the folder it runs
//!   in and the platform, the model's name, the real date, and the account it is signed in as. About 570
//!   tokens in all. Generation is Claude Code's (adaptive thinking at its default effort, its own token limit),
//!   not Inspect's. It also makes one small call to a smaller model per run, to name the session; no flag stops
//!   it, and its usage isn't the judge's.
//! - **Codex.** Codex refuses to run without instructions, so its own prompt (a coding agent's, some 4,000
//!   tokens) is replaced with one line that asks for nothing ([`CODEX_INSTRUCTIONS`]). Its permissions block,
//!   its `<environment_context>` (the folder, the shell, the real date) and the tools no flag removes
//!   (`crate::codex` lists them) stay: about 2,350 tokens. Web search is off, with everything else the chat
//!   engine turns off.
//!
//! Both run in a folder of mirage's own that holds nothing (the one the client's chat turns run in), with no
//! MCP servers and none of the user's settings, and keep no session. Nothing the client adds is written to a
//! log: the log has the prompt mirage sent and the reply.
//!
//! # Reaching a client
//!
//! A client judges only while it is signed in ([`reach`]). Its model is the one named, except that the engine's
//! default, once the client stops listing it, moves to the newest it lists of the same family and says so
//! ([`settle`]).
//! [`choose`] puts the two together with the setting ([`JudgeChoice`]): the judge of one run or export.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use mirage_eval::judges::{JudgeChoice, JudgeEngine, Judging, Offered, Reach, offered};
use mirage_gateway::clientenv::toml_string;
use mirage_model::names::resolve;
use mirage_model::{Error, Model, ModelList, ModelProvenance, Origin, Request, Response, Role};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::harness::{self, Ask, SignIn};
use crate::{claude_code, codex};

/// The verdicts a client works on at once. Each is a process of its own, far heavier than a request, and a
/// subscription's limits are tighter than an API key's.
pub const AT_ONCE: usize = 4;

/// How long one verdict may take before the client is killed with everything it started. A long transcript
/// read with thinking takes a minute or two; a client that hangs takes this.
pub const WAIT: Duration = Duration::from_secs(600);

/// What `claude` is run with for a verdict, before the model: one answer printed as JSON, its system prompt
/// replaced with nothing, no tools, no MCP servers, project settings only (the folder has none), no session kept.
pub const CLAUDE_ARGS: [&str; 11] = ["-p", "--output-format", "json", "--system-prompt", "", "--tools", "", "--strict-mcp-config", "--setting-sources", "project", "--no-session-persistence"];

/// The instructions Codex judges under, in place of its own prompt. Codex won't run with none, so this is one
/// line that says nothing about the verdict.
pub const CODEX_INSTRUCTIONS: &str = "Answer the message you are given.\n";

/// The folder in mirage's home that holds what a client judge needs written down: Codex's instructions.
const FOLDER: &str = "judge";

/// A client that can judge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum JudgeClient {
    ClaudeCode,
    Codex,
}

impl JudgeClient {
    pub const ALL: [JudgeClient; 2] = [JudgeClient::ClaudeCode, JudgeClient::Codex];

    /// The client behind `engine`, or none for the API.
    pub fn of(engine: JudgeEngine) -> Option<JudgeClient> {
        match engine {
            JudgeEngine::Api => None,
            JudgeEngine::ClaudeCode => Some(JudgeClient::ClaudeCode),
            JudgeEngine::Codex => Some(JudgeClient::Codex),
        }
    }

    pub fn engine(self) -> JudgeEngine {
        match self {
            JudgeClient::ClaudeCode => JudgeEngine::ClaudeCode,
            JudgeClient::Codex => JudgeEngine::Codex,
        }
    }

    /// The client as people read it.
    pub fn label(self) -> &'static str {
        self.engine().label()
    }

    /// The program it is, unless someone names another.
    pub fn program(self) -> &'static str {
        match self {
            JudgeClient::ClaudeCode => "claude",
            JudgeClient::Codex => "codex",
        }
    }

    /// The command that signs it in, for a person to run in a terminal.
    pub fn sign_in_command(self) -> &'static str {
        match self {
            JudgeClient::ClaudeCode => claude_code::SIGN_IN,
            JudgeClient::Codex => codex::SIGN_IN,
        }
    }

    /// The folder in mirage's home it runs in: the one its chat turns run in, mirage's own and empty.
    fn folder(self) -> &'static str {
        match self {
            JudgeClient::ClaudeCode => claude_code::FOLDER,
            JudgeClient::Codex => codex::FOLDER,
        }
    }

    fn origin(self) -> Origin {
        match self {
            JudgeClient::ClaudeCode => Origin::ClaudeCode,
            JudgeClient::Codex => Origin::Codex,
        }
    }
}

/// A client run once per verdict.
pub struct ClientJudge {
    client: JudgeClient,
    program: String,
    env: HashMap<String, String>,
    home: PathBuf,
    wait: Duration,
    slots: Arc<Semaphore>,
}

impl ClientJudge {
    /// `client` as a judge, started from `env` (so on the sign-in a chat turn of it would use) and keeping what
    /// it writes under `home`, the mirage home.
    pub fn new(client: JudgeClient, home: &Path, env: HashMap<String, String>) -> Self {
        ClientJudge { client, program: client.program().to_owned(), env, home: home.to_path_buf(), wait: WAIT, slots: Arc::new(Semaphore::new(AT_ONCE)) }
    }

    /// Run this program (a name on the environment's `PATH`, or a path) instead of the client's own.
    pub fn with_program(mut self, program: impl Into<String>) -> Self {
        self.program = program.into();
        self
    }

    pub fn with_wait(mut self, wait: Duration) -> Self {
        self.wait = wait;
        self
    }

    fn workdir(&self) -> PathBuf {
        self.home.join(self.client.folder())
    }

    /// The command line for a verdict by `model` (an API id), after the program.
    pub fn args(&self, model: &str) -> Vec<String> {
        match self.client {
            JudgeClient::ClaudeCode => CLAUDE_ARGS.iter().map(|arg| (*arg).to_owned()).chain(["--model".to_owned(), model.to_owned()]).collect(),
            JudgeClient::Codex => {
                // Nothing of the turn is kept (`--ephemeral`), and the prompt is read from stdin (`-`).
                let mut args: Vec<String> = ["exec", "--json", "--ephemeral", "--skip-git-repo-check", "--ignore-user-config", "--strict-config", "-m", model].map(str::to_owned).to_vec();
                args.extend(codex::DISABLED.iter().flat_map(|feature| ["--disable".to_owned(), (*feature).to_owned()]));
                let settings = codex::CONFIG.iter().map(|setting| (*setting).to_owned());
                let judging = [r#"web_search="disabled""#.to_owned(), format!("model_instructions_file={}", toml_string(&self.instructions().display().to_string()))];
                args.extend(settings.chain(judging).flat_map(|setting| ["-c".to_owned(), setting]));
                args.push("-".to_owned());
                args
            }
        }
    }

    /// Where Codex's instructions are kept: outside the folder it runs in, which stays empty.
    fn instructions(&self) -> PathBuf {
        self.home.join(FOLDER).join("codex-instructions.md")
    }

    /// Writes what the client reads from disk, if it reads anything.
    fn prepare(&self) -> Result<(), Error> {
        if self.client != JudgeClient::Codex {
            return Ok(());
        }
        let path = self.instructions();
        if std::fs::read(&path).is_ok_and(|held| held == CODEX_INSTRUCTIONS.as_bytes()) {
            return Ok(());
        }
        let written = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| mirage_core::os::write_atomic(&path, CODEX_INSTRUCTIONS.as_bytes()));
        written.map_err(|e| Error::Config(format!("can't write {}: {e}", path.display())))
    }
}

#[async_trait]
impl Model for ClientJudge {
    /// One verdict. The request's own generation settings (its token limit, its thinking) aren't the client's
    /// to take: it answers with its own.
    async fn generate(&self, request: &Request) -> Result<Response, Error> {
        let prompt = prompt(request)?;
        self.prepare()?;
        let _slot = self.slots.acquire().await.map_err(|_| Error::Config("the judge was shut down".to_owned()))?;
        let args = self.args(&request.model);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let what = format!("{} {}", self.program, args[0]);
        let workdir = self.workdir();
        // Codex judges in the home its chat turns run in, which holds none of the user's instructions.
        let env = match self.client {
            JudgeClient::ClaudeCode => self.env.clone(),
            JudgeClient::Codex => codex::own_home(&self.env, &workdir).map_err(|e| Error::Config(format!("{} can't judge: {e}", self.client.label())))?,
        };
        // Asked of the very home this Codex starts in.
        if let Some(why) = instructed(self.client, &env, &workdir) {
            return Err(Error::Config(format!("{} can't judge: {why}", self.client.label())));
        }
        let ask = Ask { program: &self.program, what: &what, args: &args, env: &env, workdir: &workdir, input: &prompt, wait: self.wait };
        let answer = harness::answer(ask).await.map_err(|e| Error::Config(format!("{} couldn't judge: {e}", self.client.label())))?;
        let read = match self.client {
            JudgeClient::ClaudeCode => claude_reply(&answer.stdout, &request.model),
            JudgeClient::Codex => codex_reply(&answer.stdout, &request.model),
        };
        // A client that printed no answer failed in its last words, which may name a key or an account.
        read.map_err(|e| match e {
            Unread::Said(error) => error,
            Unread::Nothing => Error::Config(format!("{} couldn't judge: `{what}` said {}", self.client.label(), harness::showable(answer.last_words()).unwrap_or(harness::WITHHELD))),
        })
    }

    fn provenance(&self) -> ModelProvenance {
        ModelProvenance::client(self.client.origin())
    }
}

/// The one prompt a judge's request holds. Anything a client couldn't be given as the API is (tools, a system
/// prompt, a conversation) is refused, so no request is quietly answered as something else.
fn prompt(request: &Request) -> Result<String, Error> {
    let refuse = |what: &str| Err(Error::Config(format!("a client judges one prompt with no tools and no system prompt; this request has {what}")));
    if request.tools.as_ref().is_some_and(|tools| !tools.is_empty()) {
        return refuse("tools");
    }
    if request.system.is_some() {
        return refuse("a system prompt");
    }
    match request.messages.as_slice() {
        [only] if only.role == Role::User => Ok(only.text()),
        _ => refuse("more than one message"),
    }
}

/// Why a client's output held no reply.
#[derive(Debug)]
pub enum Unread {
    /// The client said why, in its output.
    Said(Error),
    /// The output held neither an answer nor an error: the client failed before it could print one.
    Nothing,
}

/// Why a client's run failed, in its own words where they can be shown. An API's error names the account it
/// refused (an organisation's id, a request's), which a sign-in's own lines never do, so every word that is an
/// id of that kind is left out before the rest is checked as any client's words are ([`harness::showable`]).
/// These words go into a job's output and a log's error.
fn said(client: JudgeClient, words: &str) -> String {
    const IDS: [&str; 9] = ["org-", "org_", "proj-", "proj_", "user-", "user_", "req-", "req_", "acct_"];
    let an_id = |word: &str| IDS.iter().any(|prefix| word.trim_start_matches(|c: char| !c.is_alphanumeric()).starts_with(prefix));
    let kept: Vec<&str> = words.split_whitespace().map(|word| if an_id(word) { "(an id, not shown)" } else { word }).collect();
    let kept = kept.join(" ");
    let why = match kept.as_str() {
        "" => "it gave no reason",
        words => harness::showable(words).unwrap_or(harness::WITHHELD),
    };
    format!("{} couldn't judge: {why}", client.label())
}

fn count(value: &Value) -> u64 {
    value.as_u64().unwrap_or(0)
}

/// A reply of `text` by `model`, with `usage` in the Messages API's field names.
fn reply(model: &str, text: &str, usage: Value) -> Result<Response, Unread> {
    let reply = json!({"model": model, "content": [{"type": "text", "text": text}], "stop_reason": "end_turn", "usage": usage});
    serde_json::from_value(reply).map_err(|e| Unread::Said(Error::Json(e)))
}

/// What `claude -p --output-format json` printed, as a reply: one JSON object with the answer in `result` and
/// the main model's token counts in `usage`, in the API's own names. A run that failed says so in the same
/// object (`is_error`, with the API's status when the API refused it), and its words are quoted only where
/// they name no key or account.
pub fn claude_reply(printed: &str, model: &str) -> Result<Response, Unread> {
    let client = JudgeClient::ClaudeCode;
    let Some(result) = printed.lines().rev().filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok()).find(|v| v["type"] == "result") else { return Err(Unread::Nothing) };
    let text = result["result"].as_str().unwrap_or_default();
    if result["is_error"].as_bool().unwrap_or(false) {
        let message = said(client, text);
        return Err(Unread::Said(match result["api_error_status"].as_u64().and_then(|status| u16::try_from(status).ok()) {
            Some(status) => Error::Api { status, kind: String::new(), message, body: String::new(), retry_after: None, should_retry: Some(false) },
            None => Error::Config(message),
        }));
    }
    let usage = &result["usage"];
    let counted = json!({
        "input_tokens": count(&usage["input_tokens"]),
        "output_tokens": count(&usage["output_tokens"]),
        "cache_creation_input_tokens": count(&usage["cache_creation_input_tokens"]),
        "cache_read_input_tokens": count(&usage["cache_read_input_tokens"]),
    });
    reply(model, text, counted)
}

/// What `codex exec --json` printed, as a reply: the last message the model wrote (`item.completed` with an
/// `agent_message`; an earlier one is commentary) and the turn's token counts (`turn.completed`). Codex counts
/// cached input inside its input tokens, where a reply here counts them apart, as the API client does. A turn
/// that failed says so in a `turn.failed` event. An `error` event alone is a notice (a dropped stream Codex
/// reconnected from says one and goes on), so it is the failure only when the turn never completed, as the
/// chat engine reads it.
pub fn codex_reply(printed: &str, model: &str) -> Result<Response, Unread> {
    let client = JudgeClient::Codex;
    let (mut text, mut usage, mut failed, mut notice, mut completed) = (None, json!({}), None, None, false);
    for event in printed.lines().filter_map(|line| serde_json::from_str::<Value>(line.trim()).ok()) {
        match event["type"].as_str() {
            Some("item.completed") if event["item"]["type"] == "agent_message" => text = event["item"]["text"].as_str().map(str::to_owned),
            Some("turn.completed") => (usage, completed) = (event["usage"].clone(), true),
            Some("turn.failed") => failed = Some(event["error"]["message"].as_str().unwrap_or("the turn failed").to_owned()),
            Some("error") => notice = Some(event["message"].as_str().unwrap_or("an error").to_owned()),
            _ => {}
        }
    }
    if let Some(why) = failed.or(notice.filter(|_| !completed)) {
        return Err(Unread::Said(Error::Config(said(client, &why))));
    }
    let Some(text) = text else { return Err(Unread::Nothing) };
    let cached = count(&usage["cached_input_tokens"]);
    let counted = json!({
        "input_tokens": count(&usage["input_tokens"]).saturating_sub(cached),
        "output_tokens": count(&usage["output_tokens"]),
        "cache_read_input_tokens": cached,
    });
    reply(model, &text, counted)
}

/// Whether `client` can judge now: it is installed and signed in. `Err` is a clause that says what to do
/// ("Claude Code isn't signed in: run `claude auth login`"). `asked` is what the client said of its sign-in
/// ([`claude_code::sign_in`], [`codex::sign_in`]).
pub fn reach(client: JudgeClient, asked: &Result<SignIn, String>) -> Result<(), String> {
    match asked {
        Ok(SignIn::In { .. }) => Ok(()),
        Ok(SignIn::Out) => Err(format!("{} isn't signed in: run `{}` in a terminal", client.label(), client.sign_in_command())),
        Err(why) => Err(format!("{} can't judge: {why}", client.label())),
    }
}

/// `asked` (what `client` said of its sign-in) as a judge's: a client that is signed in but would add something
/// of this machine's to every verdict can't judge either. Codex judges in a home of mirage's own, which holds
/// none of the user's instructions ([`codex::own_home`]); where the home it would start in does hold an
/// instructions file ([`codex::user_instructions`]: the user's own home, on a machine that lets mirage make no
/// link), its verdicts would be another judge's than the same model's on any other machine, under the same name,
/// and where its home can't be made it can't run. `home` is mirage's home and `env` what the client is started
/// from.
pub fn as_judge(client: JudgeClient, home: &Path, env: &HashMap<String, String>, asked: Result<SignIn, String>) -> Result<SignIn, String> {
    match (client, &asked) {
        (JudgeClient::Codex, Ok(SignIn::In { .. })) => {
            let workdir = home.join(client.folder());
            instructed(client, &codex::own_home(env, &workdir)?, &workdir).map_or(asked, Err)
        }
        _ => asked,
    }
}

/// Why `client`, started from `env`, would add instructions of this machine's to a verdict, if it would.
fn instructed(client: JudgeClient, env: &HashMap<String, String>, workdir: &Path) -> Option<String> {
    let file = (client == JudgeClient::Codex).then(|| codex::user_instructions(env, workdir)).flatten()?;
    Some(format!(
        "it adds {} to every conversation and has no switch that leaves it out, so it would answer and judge differently here than anywhere else; move the file aside to use Codex",
        file.display()
    ))
}

/// What a machine says of its judges, for [`choose`]: the app and the command line each answer from what they
/// hold (keys, clients), and a test from a table.
#[async_trait]
pub trait Machine: Sync {
    /// Whether the API can run `model` now: `Err` says which credentials are missing.
    fn api(&self, model: &str) -> Result<(), String>;

    /// What `client` says of its sign-in, as a judge's ([`as_judge`]).
    async fn sign_in(&self, client: JudgeClient) -> Result<SignIn, String>;

    /// The models `client` offers.
    async fn models(&self, client: JudgeClient) -> Result<ModelList, String>;
}

/// The judge `choice` comes to on `machine`, and a line to show when a client judges with another model than
/// the one named ([`settle`]). This is the one place a judge is picked, for a run and an export, in the app and
/// on the command line. Each engine is asked only once every engine before it can't judge
/// ([`JudgeChoice::candidates`]' order), so a machine with a key never starts a client to ask, and an engine
/// the choice gives no model it runs is asked nothing. `Err` says why nothing can judge, in words that say what
/// to do about it.
pub async fn choose(choice: &JudgeChoice, machine: &dyn Machine) -> Result<(Judging, Option<String>), String> {
    let mut reach = Reach::unasked();
    for engine in choice.candidates().into_iter().filter(|engine| choice.fits(*engine).is_ok()) {
        let able = match JudgeClient::of(engine) {
            None => machine.api(choice.model(engine)),
            Some(client) => self::reach(client, &machine.sign_in(client).await),
        };
        let can = able.is_ok();
        reach.set(engine, able);
        if can {
            break;
        }
    }
    let mut judging = choice.resolve(&reach)?;
    let Some(client) = JudgeClient::of(judging.engine) else { return Ok((judging, None)) };
    let offers = machine.models(client).await.ok();
    let (model, note) = settle(client, &judging.model, offers.as_ref());
    judging.model = model;
    Ok((judging, note))
}

/// Asks `client` whether it is signed in, from `env` and in its folder of `home`, as a judge of it would run,
/// and whether it can judge signed in ([`as_judge`]).
pub async fn sign_in(client: JudgeClient, home: &Path, env: &HashMap<String, String>, wait: Duration) -> Result<SignIn, String> {
    let workdir = home.join(client.folder());
    let asked = match client {
        JudgeClient::ClaudeCode => claude_code::sign_in(client.program(), env, &workdir, wait).await,
        JudgeClient::Codex => codex::sign_in(client.program(), env, &workdir, wait).await,
    };
    as_judge(client, home, env, asked)
}

/// The models `client` offers, asked as [`sign_in`] asks.
pub async fn models(client: JudgeClient, home: &Path, env: &HashMap<String, String>, wait: Duration) -> Result<ModelList, String> {
    let workdir = home.join(client.folder());
    match client {
        JudgeClient::ClaudeCode => claude_code::models(client.program(), env, &workdir, wait).await,
        JudgeClient::Codex => codex::models(client.program(), env, &workdir, wait).await,
    }
}

/// The model a client judges with when `wanted` is the one named, given the models it `offers`, and a line to
/// show when that is another. Only the engine's default moves: once the client stops listing it, the judge is
/// the newest the client lists of the same family, so a setting nobody touched keeps judging after the client
/// retires a model. A model someone picked is kept whatever the list says, since a client runs models it
/// doesn't list (Codex's hidden ones; any Claude id, for Claude Code), and the client answers for it in its
/// own words. So is the default while the list couldn't be read or holds nothing of its family.
pub fn settle(client: JudgeClient, wanted: &str, offers: Option<&ModelList>) -> (String, Option<String>) {
    let id = |name: &str| resolve(name).map_or_else(|_| name.trim().to_owned(), |(_, id)| id);
    if id(wanted) != id(client.engine().default_model()) {
        return (wanted.to_owned(), None);
    }
    let ids: Vec<String> = offers.map(|list| list.iter().map(|model| model.id.clone()).collect()).unwrap_or_default();
    match offered(wanted, &ids) {
        Offered::Instead(newest) => {
            let named = resolve(wanted).map_or_else(|_| wanted.to_owned(), |(_, id)| id);
            let note = format!("{} doesn't offer {named}: judging with {newest}, the newest it offers of that family", client.label());
            (newest, Some(note))
        }
        Offered::Same | Offered::Nothing => (wanted.to_owned(), None),
    }
}
