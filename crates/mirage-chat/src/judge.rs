//! A client as a judge: one run of Claude Code or Codex per verdict, with the API judge's prompt and parser.
//!
//! # Not the same judge
//!
//! A client adds to the request what it adds to every request of its own, so a verdict through it is recorded as
//! another judge. What each sends beside the prompt, measured on Claude Code 2.1.352 and Codex CLI 0.177.4:
//!
//! - **Claude Code.** Its system prompt is replaced with an empty one ([`crate::claude_code::VERDICT_ARGS`]), which leaves a line
//!   saying the model is a Claude agent. Before the prompt it puts a few blocks of its own: the folder it runs
//!   in and the platform, the model's name, the real date, and the account it is signed in as. About 570
//!   tokens in all. Generation is Claude Code's (adaptive thinking at its default effort, its own token limit),
//!   not Inspect's.
//! - **Codex.** Codex refuses to run without instructions, so its own prompt (a coding agent's, some 4,000
//!   tokens) is replaced with one line that asks for nothing ([`crate::codex::VERDICT_INSTRUCTIONS`]). Its permissions block,
//!   its `<environment_context>` (the folder, the shell, the real date) and the tools no flag removes
//!   (`crate::codex` lists them) stay: about 2,350 tokens. Web search is off, with everything else the chat
//!   engine turns off.
//!
//! Nothing the client adds is written to a log: the log has the prompt mirage sent and the reply.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use mirage_eval::Routed;
use mirage_eval::credentials::Calls;
use mirage_eval::judges::{JudgeChoice, JudgeEngine, Judging, Offered, offered};
use mirage_model::names::{endpoint, resolve};
use mirage_model::{Api, Error, Levels, Model, ModelList, ModelProvenance, Request, Response, Role};
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::choice::{Choosing, Machine, decide};
use crate::client::{Client, Launch};
use crate::harness;

/// The verdicts a client works on at once. Each is a process of its own, far heavier than a request, and a
/// subscription's limits are tighter than an API key's.
pub const AT_ONCE: usize = 4;

/// A long transcript read with thinking takes a minute or two; a client that hangs takes this.
pub const WAIT: Duration = Duration::from_secs(600);

/// The folder in mirage's home that holds what a client judge needs written down: Codex's instructions.
pub(crate) const FOLDER: &str = "judge";

pub struct ClientJudge {
    client: Client,
    program: String,
    env: HashMap<String, String>,
    home: PathBuf,
    wait: Duration,
    slots: Arc<Semaphore>,
}

impl ClientJudge {
    pub fn new(client: Client, home: &Path, env: HashMap<String, String>) -> Self {
        ClientJudge { client, program: client.program().to_owned(), env, home: home.to_path_buf(), wait: WAIT, slots: Arc::new(Semaphore::new(AT_ONCE)) }
    }

    pub fn with_program(mut self, program: impl Into<String>) -> Self {
        self.program = program.into();
        self
    }

    pub fn with_wait(mut self, wait: Duration) -> Self {
        self.wait = wait;
        self
    }

    pub fn args(&self, model: &str, level: Option<&str>) -> Vec<String> {
        self.client.verdict_args(model, level, &self.home)
    }
}

#[async_trait]
impl Model for ClientJudge {
    async fn generate(&self, request: &Request) -> Result<Response, Error> {
        let prompt = prompt(request)?;
        self.client.prepare_verdict(&self.home).map_err(Error::Config)?;
        let _slot = self.slots.acquire().await.map_err(|_| Error::Config("the judge was shut down".to_owned()))?;
        let args = self.args(&request.model, request.reasoning_level());
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let what = format!("{} {}", self.program, args[0]);
        let cant = |why: String| Error::Config(format!("{} can't judge: {why}", self.client.label()));
        let launch = self.client.launch(&self.home, &self.env).and_then(Launch::fit).map_err(cant)?;
        let answer = harness::answer(launch.ask(&self.program, &what, &args, &prompt, self.wait)).await.map_err(|e| Error::Config(format!("{} couldn't judge: {e}", self.client.label())))?;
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

    async fn levels(&self, model: &str) -> Option<Levels> {
        let list = self.client.ask_models(&self.home, &self.env, harness::LIST_WAIT).await.ok()?;
        list.find(model)?.levels.clone()
    }
}

/// Anything a client couldn't be given as the API is (tools, a system prompt, a conversation) is refused, so no
/// request is quietly answered as something else.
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

#[derive(Debug)]
pub enum Unread {
    Said(Error),
    Nothing,
}

/// An API's error names the account it refused (an organisation's id, a request's), and these words go into a
/// job's output and a log's error, so every such id is left out before [`harness::showable`] checks the rest.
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

/// The API named for an endpoint's judge, and who named it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JudgeApi {
    /// For this run or export (`--judge HOST/MODEL@responses`, the Run sheet): an endpoint that doesn't serve it
    /// refuses the judge.
    Requested(Api),
    /// Kept in Settings, where the keys file may have changed since: spoken while the endpoint serves it, else
    /// the endpoint's first.
    Saved(Api),
}

/// The judge a run or an export settled on, as `mirage run`, `mirage chat export` and the app all settle it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Chosen {
    pub judging: Judging,
    /// The API spoken to the judge's endpoint; None for its first, and for any judge that isn't an endpoint's
    /// model on the API.
    pub api: Option<Api>,
    /// Said when a client judges with another model than the one named.
    pub note: Option<String>,
}

impl Chosen {
    /// The judge `choice` comes to on `machine` ([`choose`]), spoken to in `api` where it is an endpoint's model
    /// on the API.
    pub async fn of(choice: &JudgeChoice, api: Option<JudgeApi>, machine: &dyn Machine) -> Result<Chosen, String> {
        let (judging, note) = choose(choice, machine).await?;
        let api = api.filter(|_| judging.engine == JudgeEngine::Api && endpoint(&judging.model).is_some());
        let api = match api {
            None => None,
            Some(JudgeApi::Requested(api)) => Some(machine.speaks(&judging.model, api).map(|()| api).map_err(|why| format!("the judge {why}"))?),
            Some(JudgeApi::Saved(api)) => machine.speaks(&judging.model, api).is_ok().then_some(api),
        };
        Ok(Chosen { judging, api, note })
    }

    /// What judges: its client on its sign-in, made by `client_judge`, or `calls` in the judge's API.
    pub fn model(&self, calls: &dyn Calls, client_judge: impl FnOnce(Client) -> Arc<dyn Model>) -> Arc<dyn Model> {
        match Client::of(self.judging.engine) {
            Some(client) => client_judge(client),
            None => calls.model(self.api),
        }
    }

    /// Named with its route, as a log and a Copy command name it.
    pub fn routed(&self) -> Routed {
        Routed { model: self.judging.model.clone(), engine: self.judging.engine, api: self.api }
    }
}

/// The judge `choice` comes to on `machine`, and a line to show when a client judges with another model than
/// the one named ([`settle`]).
pub async fn choose(choice: &JudgeChoice, machine: &dyn Machine) -> Result<(Judging, Option<String>), String> {
    let (engine, model) = decide(&Choosing::Judge(choice), machine).await?;
    let Some(client) = Client::of(engine) else { return Ok((Judging { engine, model }, None)) };
    let offers = machine.models(client).await.ok();
    let (model, note) = settle(client, &model, offers.as_ref());
    Ok((Judging { engine, model }, note))
}

/// The model a client judges with when `wanted` is named, given the models it `offers`, and a line to show when
/// that is another. Only the engine's default moves.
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
