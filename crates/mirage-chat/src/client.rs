//! A client mirage runs: Claude Code or Codex, a real program on this machine that signs in for itself and runs
//! its own provider's models. [`Client`] is the one type that names one, and the one place a caller asks
//! anything of it, whatever it is for: a chat's turns (the chat engines), a run's samples
//! ([`crate::subject`]), a verdict ([`crate::judge`]), Settings' sign-in and the model picker's list (the app,
//! through its `Outside`).
//!
//! Each client's own facts and code are its adapter's ([`crate::claude_code`], [`crate::codex`]): its program,
//! the folder of mirage's home it runs in, the command that signs it in, its command lines, how its answers
//! read. A method here picks the adapter; nothing outside this file matches on a client to do that.
//!
//! What a client is as a setting (its spelling, its label, the provider it runs, where provenance says its
//! calls went, the model it judges with by default) is `mirage_eval`'s [`JudgeEngine`], which can't see this
//! crate: [`Client::of`] and [`Client::engine`] are the one mapping between the two, and the facts are read
//! through it.
//!
//! # Where it runs from
//!
//! Every run of a client (a turn, a verdict, a question about its sign-in or its models) starts in its folder
//! of mirage's home ([`Client::workdir`]) from [`Client::launch_env`]: for Codex, a Codex home of mirage's own
//! (`codex::own_home`), for Claude Code the environment as given. A run that would read instructions of this
//! machine's own (Codex in the user's home, where mirage could make no link, with an `AGENTS.md` there) is
//! refused, in the words [`Client::unfit`] gives.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mirage_eval::judges::JudgeEngine;
use mirage_gateway::GatewayHandle;
use mirage_model::{ModelList, Origin, Provider, Response};

use crate::engines::Engine;
use crate::harness::SignIn;
use crate::judge::Unread;
use crate::{ClaudeCodeEngine, CodexEngine, claude_code, codex};

/// A client mirage runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Client {
    ClaudeCode,
    Codex,
}

impl Client {
    pub const ALL: [Client; 2] = [Client::ClaudeCode, Client::Codex];

    /// The client behind `engine`, or none for the API.
    pub fn of(engine: JudgeEngine) -> Option<Client> {
        match engine {
            JudgeEngine::Api => None,
            JudgeEngine::ClaudeCode => Some(Client::ClaudeCode),
            JudgeEngine::Codex => Some(Client::Codex),
        }
    }

    /// The client whose chat engine is named `engine` (`claude-code`, `codex`), or none for
    /// another engine. Both tell their model the real date, which no flag changes, so a chat on
    /// either is dated the day it runs ([`mirage_core::Environment::as_of`]).
    pub fn named(engine: &str) -> Option<Client> {
        Client::ALL.into_iter().find(|client| client.name() == engine)
    }

    /// The client as a judge's or a run's engine.
    pub const fn engine(self) -> JudgeEngine {
        match self {
            Client::ClaudeCode => JudgeEngine::ClaudeCode,
            Client::Codex => JudgeEngine::Codex,
        }
    }

    /// The name its chat engine is recorded by, as a setting and a flag spell its engine: `claude-code`, `codex`.
    pub const fn name(self) -> &'static str {
        self.engine().as_str()
    }

    /// The client as people read it: `Claude Code`, `Codex`.
    pub fn label(self) -> &'static str {
        self.engine().label()
    }

    /// The one provider whose models it runs.
    pub fn provider(self) -> Provider {
        match self.engine().provider() {
            Some(provider) => provider,
            None => unreachable!("a client's engine runs one provider's models"),
        }
    }

    /// Where its calls go, as provenance records it.
    pub fn origin(self) -> Origin {
        self.engine().origin()
    }

    /// Why a chat with `system` as its system prompt can't run with this client's own prompt
    /// replaced by it ([`ClientPrompt::Replace`](crate::ClientPrompt)): Codex won't run with no
    /// instructions at all (it refuses an empty or blank `model_instructions_file`), so a chat
    /// whose system prompt is empty has nothing to put in its prompt's place. Claude Code
    /// takes an empty `--system-prompt`.
    pub fn cannot_replace_prompt(self, system: &str) -> Option<&'static str> {
        match self {
            Client::ClaudeCode => None,
            Client::Codex => system.trim().is_empty().then_some(codex::NO_PROMPT_TO_REPLACE),
        }
    }

    /// The program it is, unless someone names another.
    pub fn program(self) -> &'static str {
        match self {
            Client::ClaudeCode => claude_code::PROGRAM,
            Client::Codex => codex::PROGRAM,
        }
    }

    /// The folder in mirage's home it runs in: mirage's own, and empty.
    pub fn folder(self) -> &'static str {
        match self {
            Client::ClaudeCode => claude_code::FOLDER,
            Client::Codex => codex::FOLDER,
        }
    }

    /// [`folder`](Self::folder) in `home`, the mirage home.
    pub fn workdir(self, home: &Path) -> PathBuf {
        home.join(self.folder())
    }

    /// The command that signs it in, for a person to run in a terminal: a sign-in opens a browser and may ask
    /// for a code on the client's own prompt, which mirage doesn't stand in for.
    pub fn sign_in_command(self) -> &'static str {
        match self {
            Client::ClaudeCode => claude_code::SIGN_IN,
            Client::Codex => codex::SIGN_IN,
        }
    }

    /// That it isn't signed in, and what to do about it: "Codex isn't signed in: run `codex login` in a terminal".
    pub fn signed_out(self) -> String {
        format!("{} isn't signed in: run `{}` in a terminal", self.label(), self.sign_in_command())
    }

    /// The kind its chat turns' errors carry: `ClaudeCodeError`, `CodexError`.
    pub fn error_kind(self) -> &'static str {
        match self {
            Client::ClaudeCode => claude_code::ERROR,
            Client::Codex => codex::ERROR,
        }
    }

    /// Why it can't run `model` (a name in any form `mirage_model::names` takes), if it can't: another provider's.
    pub fn check_model(self, model: &str) -> Option<String> {
        match self {
            Client::ClaudeCode => claude_code::check_model(model),
            Client::Codex => codex::check_model(model),
        }
    }

    /// The environment a run of it in `workdir` starts from, given `env`: Codex's in a home of mirage's own
    /// (`codex::own_home`), Claude Code's as it is. `Err` when that home can't be made, and no run starts.
    pub fn launch_env(self, env: &HashMap<String, String>, workdir: &Path) -> Result<HashMap<String, String>, String> {
        match self {
            Client::ClaudeCode => Ok(env.clone()),
            Client::Codex => codex::own_home(env, workdir),
        }
    }

    /// Why a run started from `env` (a [`launch_env`](Self::launch_env)) in `workdir` would read differently here
    /// than on any other machine, if it would: a clause a caller puts after its own words ("Codex can't judge: …").
    pub fn unfit(self, env: &HashMap<String, String>, workdir: &Path) -> Option<String> {
        match self {
            Client::ClaudeCode => None,
            Client::Codex => codex::unfit(env, workdir),
        }
    }

    /// `asked` (what it said of its sign-in, from `env` with `home` the mirage home) as a judge or a run reads it:
    /// a client that is signed in but would start where it can't run ([`launch_env`](Self::launch_env) fails) or
    /// would read this machine's instructions ([`unfit`](Self::unfit)) can't judge or run a sample either, since
    /// it would be another judge, or another model, under the same name. What it said of its sign-in otherwise
    /// stands.
    pub fn usable(self, home: &Path, env: &HashMap<String, String>, asked: Result<SignIn, String>) -> Result<SignIn, String> {
        if !matches!(asked, Ok(SignIn::In { .. })) {
            return asked;
        }
        let workdir = self.workdir(home);
        self.unfit(&self.launch_env(env, &workdir)?, &workdir).map_or(asked, Err)
    }

    /// Whether it is signed in, and how, as it says when asked: from `env`, in its folder of `home` (the mirage
    /// home), as a turn of it starts. mirage reads no credential for it. `wait` is how long one that hangs is
    /// given before it is killed with everything it started.
    pub async fn ask_sign_in(self, home: &Path, env: &HashMap<String, String>, wait: Duration) -> Result<SignIn, String> {
        let workdir = self.workdir(home);
        let env = self.launch_env(env, &workdir)?;
        match self {
            Client::ClaudeCode => claude_code::sign_in(self.program(), &env, &workdir, wait).await,
            Client::Codex => codex::sign_in(self.program(), &env, &workdir, wait).await,
        }
    }

    /// The models it offers, asked as [`ask_sign_in`](Self::ask_sign_in) asks: the client's own list, which no
    /// API key's says anything about.
    pub async fn ask_models(self, home: &Path, env: &HashMap<String, String>, wait: Duration) -> Result<ModelList, String> {
        let workdir = self.workdir(home);
        let env = self.launch_env(env, &workdir)?;
        match self {
            Client::ClaudeCode => claude_code::models(self.program(), &env, &workdir, wait).await,
            Client::Codex => codex::models(self.program(), &env, &workdir, wait).await,
        }
    }

    /// Its chat engine on the gateway behind `handle`, keeping what it writes under `home` (the mirage home), the
    /// client started from `env` (this process's environment, read at each turn, when `None`).
    pub fn engine_on(self, handle: &GatewayHandle, home: &Path, env: Option<HashMap<String, String>>) -> Arc<dyn Engine> {
        match (self, env) {
            (Client::ClaudeCode, None) => Arc::new(ClaudeCodeEngine::for_gateway(handle, home)),
            (Client::ClaudeCode, Some(env)) => Arc::new(ClaudeCodeEngine::for_gateway(handle, home).with_env(env)),
            (Client::Codex, None) => Arc::new(CodexEngine::for_gateway(handle, home)),
            (Client::Codex, Some(env)) => Arc::new(CodexEngine::for_gateway(handle, home).with_env(env)),
        }
    }

    /// The command line for a verdict by `model` (an API id), after the program, with `home` the mirage home.
    pub fn verdict_args(self, model: &str, home: &Path) -> Vec<String> {
        match self {
            Client::ClaudeCode => claude_code::verdict_args(model),
            Client::Codex => codex::verdict_args(model, home),
        }
    }

    /// Writes what a verdict reads from disk under `home`, if it reads anything.
    pub fn prepare_verdict(self, home: &Path) -> Result<(), String> {
        match self {
            Client::ClaudeCode => Ok(()),
            Client::Codex => codex::prepare_verdict(home),
        }
    }

    /// What a verdict's run printed, as a reply by `model`.
    pub fn read_verdict(self, printed: &str, model: &str) -> Result<Response, Unread> {
        match self {
            Client::ClaudeCode => claude_code::verdict_reply(printed, model),
            Client::Codex => codex::verdict_reply(printed, model),
        }
    }
}
