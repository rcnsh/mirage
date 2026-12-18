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
//! - **Claude Code.** Its system prompt is replaced with an empty one ([`crate::claude_code::VERDICT_ARGS`]), which leaves a line
//!   saying the model is a Claude agent. Before the prompt it puts a few blocks of its own: the folder it runs
//!   in and the platform, the model's name, the real date, and the account it is signed in as. About 570
//!   tokens in all. Generation is Claude Code's (adaptive thinking at its default effort, its own token limit),
//!   not Inspect's. It also makes one small call to a smaller model per run, to name the session; no flag stops
//!   it, and its usage isn't the judge's.
//! - **Codex.** Codex refuses to run without instructions, so its own prompt (a coding agent's, some 4,000
//!   tokens) is replaced with one line that asks for nothing ([`crate::codex::VERDICT_INSTRUCTIONS`]). Its permissions block,
//!   its `<environment_context>` (the folder, the shell, the real date) and the tools no flag removes
//!   (`crate::codex` lists them) stay: about 2,350 tokens. Web search is off, with everything else the chat
//!   engine turns off.
//!
//! Both run in a folder of mirage's own that holds nothing (the one the client's chat turns run in), with no
//! MCP servers and none of the user's settings, and keep no session. Nothing the client adds is written to a
//! log: the log has the prompt mirage sent and the reply. How each is started and read is its adapter's
//! ([`Client::verdict_args`], [`Client::read_verdict`]); what is here is the same for both.
//!
//! # Reaching a client
//!
//! A client judges only while it is signed in and fit to run here ([`reach`], [`Client::usable`]). Its model is the one named, except that the engine's
//! default, once the client stops listing it, moves to the newest it lists of the same family and says so
//! ([`settle`]).
//! [`choose`] puts the two together with the setting ([`JudgeChoice`]): the judge of one run or export.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use mirage_eval::judges::{JudgeChoice, Judging, Offered, Reach, offered};
use mirage_model::names::resolve;
use mirage_model::{Error, Model, ModelList, ModelProvenance, Request, Response, Role};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::client::Client;
use crate::harness::{self, Ask, SignIn};

/// The verdicts a client works on at once. Each is a process of its own, far heavier than a request, and a
/// subscription's limits are tighter than an API key's.
pub const AT_ONCE: usize = 4;

/// How long one verdict may take before the client is killed with everything it started. A long transcript
/// read with thinking takes a minute or two; a client that hangs takes this.
pub const WAIT: Duration = Duration::from_secs(600);

/// The folder in mirage's home that holds what a client judge needs written down: Codex's instructions.
pub(crate) const FOLDER: &str = "judge";

/// A client run once per verdict.
pub struct ClientJudge {
    client: Client,
    program: String,
    env: HashMap<String, String>,
    home: PathBuf,
    wait: Duration,
    slots: Arc<Semaphore>,
}

impl ClientJudge {
    /// `client` as a judge, started from `env` (so on the sign-in a chat turn of it would use) and keeping what
    /// it writes under `home`, the mirage home.
    pub fn new(client: Client, home: &Path, env: HashMap<String, String>) -> Self {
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

    /// The command line for a verdict by `model` (an API id), after the program.
    pub fn args(&self, model: &str) -> Vec<String> {
        self.client.verdict_args(model, &self.home)
    }
}

#[async_trait]
impl Model for ClientJudge {
    /// One verdict. The request's own generation settings (its token limit, its thinking) aren't the client's
    /// to take: it answers with its own.
    async fn generate(&self, request: &Request) -> Result<Response, Error> {
        let prompt = prompt(request)?;
        self.client.prepare_verdict(&self.home).map_err(Error::Config)?;
        let _slot = self.slots.acquire().await.map_err(|_| Error::Config("the judge was shut down".to_owned()))?;
        let args = self.args(&request.model);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let what = format!("{} {}", self.program, args[0]);
        let workdir = self.client.workdir(&self.home);
        // The client judges from where its chat turns run (for Codex, a home that holds none of the user's
        // instructions), and is checked against that very environment.
        let cant = |why: String| Error::Config(format!("{} can't judge: {why}", self.client.label()));
        let env = self.client.launch_env(&self.env, &workdir).map_err(cant)?;
        if let Some(why) = self.client.unfit(&env, &workdir) {
            return Err(cant(why));
        }
        let ask = Ask { program: &self.program, what: &what, args: &args, env: &env, workdir: &workdir, input: &prompt, wait: self.wait };
        let answer = harness::answer(ask).await.map_err(|e| Error::Config(format!("{} couldn't judge: {e}", self.client.label())))?;
        let read = self.client.read_verdict(&answer.stdout, &request.model);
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
pub(crate) fn said(client: Client, words: &str) -> String {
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

pub(crate) fn count(value: &Value) -> u64 {
    value.as_u64().unwrap_or(0)
}

/// A reply of `text` by `model`, with `usage` in the Messages API's field names.
pub(crate) fn reply(model: &str, text: &str, usage: Value) -> Result<Response, Unread> {
    let reply = json!({"model": model, "content": [{"type": "text", "text": text}], "stop_reason": "end_turn", "usage": usage});
    serde_json::from_value(reply).map_err(|e| Unread::Said(Error::Json(e)))
}

/// Whether `client` can judge now: it is installed and signed in. `Err` is a clause that says what to do
/// ("Claude Code isn't signed in: run `claude auth login`"). `asked` is what the client said of its sign-in, as
/// a judge reads it ([`Client::usable`]).
pub fn reach(client: Client, asked: &Result<SignIn, String>) -> Result<(), String> {
    match asked {
        Ok(SignIn::In { .. }) => Ok(()),
        Ok(SignIn::Out) => Err(client.signed_out()),
        Err(why) => Err(format!("{} can't judge: {why}", client.label())),
    }
}

/// What a machine says of its judges, for [`choose`]: the app and the command line each answer from what they
/// hold (keys, clients), and a test from a table.
#[async_trait]
pub trait Machine: Sync {
    /// Whether the API can run `model` now: `Err` says which credentials are missing.
    fn api(&self, model: &str) -> Result<(), String>;

    /// What `client` says of its sign-in, as a judge or a run reads it ([`Client::usable`]).
    async fn sign_in(&self, client: Client) -> Result<SignIn, String>;

    /// The models `client` offers.
    async fn models(&self, client: Client) -> Result<ModelList, String>;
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
        let able = match Client::of(engine) {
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
    let Some(client) = Client::of(judging.engine) else { return Ok((judging, None)) };
    let offers = machine.models(client).await.ok();
    let (model, note) = settle(client, &judging.model, offers.as_ref());
    judging.model = model;
    Ok((judging, note))
}

/// The model a client judges with when `wanted` is the one named, given the models it `offers`, and a line to
/// show when that is another. Only the engine's default moves: once the client stops listing it, the judge is
/// the newest the client lists of the same family, so a setting nobody touched keeps judging after the client
/// retires a model. A model someone picked is kept whatever the list says, since a client runs models it
/// doesn't list (Codex's hidden ones; any Claude id, for Claude Code), and the client answers for it in its
/// own words. So is the default while the list couldn't be read or holds nothing of its family.
pub fn settle(client: Client, wanted: &str, offers: Option<&ModelList>) -> (String, Option<String>) {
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
