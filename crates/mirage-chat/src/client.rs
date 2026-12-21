//! A client mirage runs: Claude Code or Codex. Only [`Client`]'s methods pick an adapter ([`crate::claude_code`],
//! [`crate::codex`]), and [`Client::of`] and [`Client::engine`] are the one mapping to `mirage_eval`'s [`JudgeEngine`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mirage_eval::judges::JudgeEngine;
use mirage_gateway::GatewayHandle;
use mirage_model::{ModelList, Origin, Provider, Response};

use crate::engines::Engine;
use crate::harness::{Ask, SignIn};
use crate::judge::Unread;
use crate::{ClaudeCodeEngine, CodexEngine, claude_code, codex};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Client {
    ClaudeCode,
    Codex,
}

impl Client {
    pub const ALL: [Client; 2] = [Client::ClaudeCode, Client::Codex];

    pub fn of(engine: JudgeEngine) -> Option<Client> {
        match engine {
            JudgeEngine::Api => None,
            JudgeEngine::ClaudeCode => Some(Client::ClaudeCode),
            JudgeEngine::Codex => Some(Client::Codex),
        }
    }

    pub fn named(engine: &str) -> Option<Client> {
        Client::ALL.into_iter().find(|client| client.name() == engine)
    }

    /// The engine a chat's `engine` names: a client's, else the API's (`direct`).
    pub fn engine_named(engine: &str) -> JudgeEngine {
        Client::named(engine).map_or(JudgeEngine::Api, Client::engine)
    }

    pub const fn engine(self) -> JudgeEngine {
        match self {
            Client::ClaudeCode => JudgeEngine::ClaudeCode,
            Client::Codex => JudgeEngine::Codex,
        }
    }

    pub const fn name(self) -> &'static str {
        self.engine().as_str()
    }

    pub fn label(self) -> &'static str {
        self.engine().label()
    }

    pub fn provider(self) -> Provider {
        match self.engine().provider() {
            Some(provider) => provider,
            None => unreachable!("a client's engine runs one provider's models"),
        }
    }

    pub fn origin(self) -> Origin {
        self.engine().origin()
    }

    pub fn cannot_replace_prompt(self, system: &str) -> Option<&'static str> {
        match self {
            Client::ClaudeCode => None,
            Client::Codex => system.trim().is_empty().then_some(codex::NO_PROMPT_TO_REPLACE),
        }
    }

    pub fn program(self) -> &'static str {
        match self {
            Client::ClaudeCode => claude_code::PROGRAM,
            Client::Codex => codex::PROGRAM,
        }
    }

    pub fn folder(self) -> &'static str {
        match self {
            Client::ClaudeCode => claude_code::FOLDER,
            Client::Codex => codex::FOLDER,
        }
    }

    pub fn sign_in_command(self) -> &'static str {
        match self {
            Client::ClaudeCode => claude_code::SIGN_IN,
            Client::Codex => codex::SIGN_IN,
        }
    }

    pub fn signed_out(self) -> String {
        format!("{} isn't signed in: run `{}` in a terminal", self.label(), self.sign_in_command())
    }

    pub fn error_kind(self) -> &'static str {
        match self {
            Client::ClaudeCode => claude_code::ERROR,
            Client::Codex => codex::ERROR,
        }
    }

    pub fn check_model(self, model: &str) -> Option<String> {
        match self {
            Client::ClaudeCode => claude_code::check_model(model),
            Client::Codex => codex::check_model(model),
        }
    }

    /// Drops what the client left outside mirage's home for turns that are gone ([`crate::Engine::forget`]),
    /// started from `env`.
    pub fn forget(self, env: &HashMap<String, String>, turns: &[serde_json::Map<String, serde_json::Value>]) {
        match self {
            Client::ClaudeCode => claude_code::forget_sessions(env, turns.iter().filter_map(|meta| meta.get("claude_session").and_then(serde_json::Value::as_str))),
            Client::Codex => {}
        }
    }

    /// The client's folder in mirage's `home` and the environment it starts from there.
    pub fn launch(self, home: &Path, env: &HashMap<String, String>) -> Result<Launch, String> {
        self.launch_in(home.join(self.folder()), env)
    }

    /// The environment a client in `workdir` starts from, made from `env`: Codex's names a home of mirage's.
    pub fn launch_in(self, workdir: PathBuf, env: &HashMap<String, String>) -> Result<Launch, String> {
        let env = match self {
            Client::ClaudeCode => env.clone(),
            Client::Codex => codex::own_home(env, &workdir)?,
        };
        Ok(Launch { client: self, workdir, env })
    }

    /// Whether it is signed in, as [`Client::usable`] reads the answer: the sign-in an engine walk goes by.
    pub async fn sign_in(self, home: &Path, env: &HashMap<String, String>, wait: Duration) -> Result<SignIn, String> {
        self.usable(home, env, self.ask_sign_in(home, env, wait).await)
    }

    /// A signed-in client that can't run here reads as the reason; any other answer is kept as said.
    pub fn usable(self, home: &Path, env: &HashMap<String, String>, asked: Result<SignIn, String>) -> Result<SignIn, String> {
        if !matches!(asked, Ok(SignIn::In { .. })) {
            return asked;
        }
        self.launch(home, env).and_then(Launch::fit).and(asked)
    }

    /// `wait` is how long a client that hangs is given before it is killed with everything it started.
    pub async fn ask_sign_in(self, home: &Path, env: &HashMap<String, String>, wait: Duration) -> Result<SignIn, String> {
        let launch = self.launch(home, env)?;
        match self {
            Client::ClaudeCode => claude_code::sign_in(self.program(), &launch, wait).await,
            Client::Codex => codex::sign_in(self.program(), &launch, wait).await,
        }
    }

    pub async fn ask_models(self, home: &Path, env: &HashMap<String, String>, wait: Duration) -> Result<ModelList, String> {
        let launch = self.launch(home, env)?;
        match self {
            Client::ClaudeCode => claude_code::models(self.program(), &launch, wait).await,
            Client::Codex => codex::models(self.program(), &launch, wait).await,
        }
    }

    /// With `env` `None`, the client starts from this process's environment, read at each turn.
    pub fn engine_on(self, handle: &GatewayHandle, home: &Path, env: Option<HashMap<String, String>>) -> Arc<dyn Engine> {
        match (self, env) {
            (Client::ClaudeCode, None) => Arc::new(ClaudeCodeEngine::for_gateway(handle, home)),
            (Client::ClaudeCode, Some(env)) => Arc::new(ClaudeCodeEngine::for_gateway(handle, home).with_env(env)),
            (Client::Codex, None) => Arc::new(CodexEngine::for_gateway(handle, home)),
            (Client::Codex, Some(env)) => Arc::new(CodexEngine::for_gateway(handle, home).with_env(env)),
        }
    }

    pub fn verdict_args(self, model: &str, level: Option<&str>, home: &Path) -> Vec<String> {
        match self {
            Client::ClaudeCode => claude_code::verdict_args(model, level),
            Client::Codex => codex::verdict_args(model, level, home),
        }
    }

    pub fn prepare_verdict(self, home: &Path) -> Result<(), String> {
        match self {
            Client::ClaudeCode => Ok(()),
            Client::Codex => codex::prepare_verdict(home),
        }
    }

    pub fn read_verdict(self, printed: &str, model: &str) -> Result<Response, Unread> {
        match self {
            Client::ClaudeCode => claude_code::verdict_reply(printed, model),
            Client::Codex => codex::verdict_reply(printed, model),
        }
    }
}

/// A client's working directory and the environment prepared for it. Check [`Launch::fit`] before execution
/// or after a successful sign-in. Checking earlier would hide a signed-out answer or a discovery error.
pub struct Launch {
    client: Client,
    pub workdir: PathBuf,
    pub env: HashMap<String, String>,
}

impl Launch {
    /// This launch, or why a run from it would read differently here than on another machine, as a clause that
    /// follows a caller's own words ("Codex can't judge: …").
    pub fn fit(self) -> Result<Launch, String> {
        let unfit = match self.client {
            Client::ClaudeCode => None,
            Client::Codex => codex::unfit(&self.env, &self.workdir),
        };
        unfit.map_or(Ok(self), Err)
    }

    pub(crate) fn ask<'a>(&'a self, program: &'a str, what: &'a str, args: &'a [&'a str], input: &'a str, wait: Duration) -> Ask<'a> {
        Ask { program, what, args, env: &self.env, workdir: &self.workdir, input, wait }
    }
}
