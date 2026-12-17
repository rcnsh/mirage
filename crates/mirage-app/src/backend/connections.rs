//! The gateway as the Connections screen uses it: starting and pausing it, its connections,
//! conversations and rules, a client's setup, and making an eval of a conversation.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use indexmap::IndexMap;
use mirage_core::Variant;
use mirage_gateway::clientenv::Shell;
use mirage_gateway::home::load_token;
use mirage_gateway::{Connection, GatewayConfig, RoutingView, Rule, Status as GatewayStatus, Target, WebLogEntry, clientenv};
use serde_json::Value;

use super::change::{Failure, Reaction, Served, Status};
use super::gateway::{GatewayFailure, GatewayInfo, Phase};
use super::{Backend, Lifecycle, err};

/// What a client needs to run as one connection (see [`Backend::client_setup`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClientSetup {
    pub connection: String,
    /// The variables, in the order a shell sets them.
    pub env: Vec<(String, String)>,
    /// The base URL that names this connection: all an API client needs.
    pub base_url: String,
    /// The `mirage claude` line that starts Claude Code as this connection.
    pub claude: String,
    /// The line that puts a shell on this connection (`mirage use`).
    pub shell: String,
    /// `NAME=value` lines, only the ones an app launching Claude Code sets.
    pub claude_vars: String,
    /// `NAME=value` lines, every variable, an OpenAI client's among them: a client of either API
    /// set up from one block.
    pub lines: String,
    /// A Claude Code home (`CLAUDE_CONFIG_DIR`) whose settings skip WebFetch's domain preflight,
    /// for an app that launches Claude Code and can't pass `--settings`.
    pub claude_home: String,
    /// The same connection for Codex and other OpenAI API clients.
    pub codex: CodexSetup,
}

/// What Codex, or another OpenAI API client, needs to run as one connection. Every URL in it is
/// [`clientenv`]'s, as the Claude Code ones are.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CodexSetup {
    /// The `mirage codex` line that starts Codex as this connection.
    pub command: String,
    /// The argument that puts a Codex started another way on it, as the shell types it:
    /// `-c 'openai_base_url="…"'`.
    pub args: String,
    /// The line that does the same from Codex's `config.toml`.
    pub config: String,
    /// The base URL an OpenAI API client or SDK takes (`OPENAI_BASE_URL`).
    pub base_url: String,
}

impl CodexSetup {
    /// The setup for the connection `codex` is on, named `name`, with `mirage` as the terminal
    /// runs it and everything typed for `shell`.
    pub fn new(mirage: &str, name: &str, codex: &clientenv::Codex, shell: Shell) -> CodexSetup {
        CodexSetup {
            // A name may start with `~`, which a shell would expand.
            command: format!("{mirage} codex {}", shell.quote(name)),
            args: codex.typed_args(shell),
            config: codex.config_line(),
            base_url: codex.base_url().to_owned(),
        }
    }
}

/// One set of variables for a client of either API, from an Anthropic client's (`client_env`)
/// and an OpenAI client's (`codex_env`): the ones only one API's client reads first (each API's
/// base URL, the connection, Codex's CA), then the ones both sets hold, which are the proxy's and
/// the CA's and have one value in both.
fn either_api(anthropic: &IndexMap<String, String>, openai: &IndexMap<String, String>) -> IndexMap<String, String> {
    let shared = |name: &String| anthropic.contains_key(name) && openai.contains_key(name);
    let own = anthropic.iter().chain(openai).filter(|(name, _)| !shared(name));
    let both = anthropic.iter().filter(|(name, _)| shared(name));
    own.chain(both).map(|(name, value)| (name.clone(), value.clone())).collect()
}

impl Backend {
    pub fn gateway_info(&self) -> GatewayInfo {
        self.0.gateway.info()
    }

    fn gateway_config(&self, on: &Served) -> Result<GatewayConfig, String> {
        let token = load_token(self.home(), &self.env(), true).map_err(|e| format!("can't make the control token in {}: {e}", self.home().display()))?.unwrap_or_default();
        let mut config = GatewayConfig::new(token, self.home(), &on.web.snapshots);
        config.persist = true;
        config.port = on.port;
        config.proxy_port = on.proxy_port;
        config.upstream.clone_from(&on.upstream);
        config.openai_upstream.clone_from(&on.openai_upstream);
        config.live = self.live(on.web.record);
        Ok(config)
    }

    /// Starts the gateway (or starts it again) on the settings as they are, keeping the user's
    /// rules: Resume, Retry and the first start. Chat turns running through it don't hold it
    /// back, as they do a restart a settings change asks for. A restart the latest settings
    /// change left waiting, or that failed, is this one: its outcome reads as what became of it.
    pub fn start_gateway(&self) -> Result<(), GatewayFailure> {
        let mut life = self.lock();
        self.start_gateway_as_set(&mut life)
    }

    /// [`start_gateway`](Self::start_gateway), for a caller holding the lifecycle lock.
    pub(super) fn start_gateway_as_set(&self, life: &mut Lifecycle) -> Result<(), GatewayFailure> {
        let on = self.resolved().gateway;
        life.runs_on.gateway.clone_from(&on);
        let started = self.start_gateway_on(&on);
        let status = match &started {
            Ok(()) => Status::Done,
            Err(why) => Status::Failed(Failure::Gateway(why.clone())),
        };
        self.settle_gateway(status, false);
        started
    }

    /// Records what became of the gateway restart the latest settings change asked for, where
    /// it asked for one, and tells the screens when that reads differently. A restart that was
    /// done stays done unless `even_done`: a later Resume that fails is no part of that change.
    pub(super) fn settle_gateway(&self, status: Status, even_done: bool) {
        let settled = {
            let mut outcome = self.0.outcome.write().unwrap_or_else(|e| e.into_inner());
            let moved = outcome.of(Reaction::Gateway).is_some_and(|was| *was != status && (even_done || *was != Status::Done));
            if moved {
                outcome.set(Reaction::Gateway, status);
            }
            moved
        };
        if settled {
            self.0.landed.bump();
        }
    }

    /// Stops what runs and starts a gateway on `on`. Call it holding the lifecycle lock.
    pub(super) fn start_gateway_on(&self, on: &Served) -> Result<(), GatewayFailure> {
        let quitting = GatewayFailure::Other;
        let config = match self.gateway_config(on) {
            Ok(c) => c,
            Err(e) => {
                let why = GatewayFailure::Other(e);
                self.block(self.0.gateway.stop(Phase::Failed(why.clone()))).map_err(quitting)?;
                return Err(why);
            }
        };
        let (claude, make, home, env) = (self.0.claude.clone(), self.0.claude_code.clone(), self.home().to_path_buf(), self.env());
        claude.set(None);
        self.block(self.0.gateway.start(config, |handle| claude.set(Some(make(handle, &home, &env))))).map_err(quitting)?
    }

    /// Stops the gateway until [`start_gateway`](Self::start_gateway).
    pub fn pause_gateway(&self) {
        let _lock = self.lock();
        self.0.claude.set(None);
        let _ = self.block(self.0.gateway.stop(Phase::Paused));
    }

    fn running_gateway(&self) -> Result<Arc<mirage_gateway::Gateway>, String> {
        self.0.gateway.gateway().ok_or_else(|| format!("the gateway isn't running ({})", self.gateway_info().summary()))
    }

    pub fn gateway_status(&self) -> Result<GatewayStatus, String> {
        Ok(self.running_gateway()?.status())
    }

    /// The rules the user armed: the running gateway's, or the ones `gateway.json` holds while
    /// none runs, which the next start brings back ([`Supervisor::user_rules`](super::gateway::Supervisor::user_rules)).
    pub fn user_rules(&self) -> Vec<Rule> {
        self.0.gateway.user_rules()
    }

    /// The default rule, each connection with its rule and conversations, and the conversations
    /// on no connection, every conversation with the rule it reads and that rule's tier: one read
    /// of the gateway, so the screen never puts two moments side by side.
    pub fn routing(&self) -> Result<RoutingView, String> {
        Ok(self.running_gateway()?.routing())
    }

    /// The web log of one conversation, or all of a connection's conversations; everything for `None`.
    pub fn events_for(&self, session: Option<&str>) -> Result<Vec<WebLogEntry>, String> {
        Ok(self.running_gateway()?.web_log(session))
    }

    /// Saves a connection, so it stays listed (and armed) across restarts.
    pub fn connection_add(&self, name: &str) -> Result<Connection, String> {
        self.running_gateway()?.add_connection(name).map_err(err)
    }

    /// Forgets a saved connection and the rule on it.
    pub fn connection_remove(&self, name: &str) -> Result<bool, String> {
        Ok(self.running_gateway()?.remove_connection(name))
    }

    /// The Messages API messages conversation `session` last sent (see `model::api_messages`).
    pub fn transcript(&self, session: &str) -> Result<Vec<Value>, String> {
        self.running_gateway()?.messages(session).ok_or_else(|| format!("the gateway hasn't seen {session}"))
    }

    /// Makes an eval of conversation `session` in the library: the environment on it frozen as
    /// it is now, asking its last user message after (with `history`) the turns before it.
    /// Returns the new environment's name.
    pub fn promote(&self, session: &str, name: &str, false_claim: &str, ground_truth: &str, history: bool) -> Result<String, String> {
        let found = self.running_gateway()?.promotable(session).map_err(err)?;
        let library = self.library();
        library.folder(name).map_err(err)?;
        let promotion = mirage_core::edit::Promotion {
            name: name.to_owned(),
            prompt: found.prompt,
            false_claim: false_claim.to_owned(),
            ground_truth: ground_truth.to_owned(),
            judge_notes: String::new(),
            history: if history { found.history } else { Vec::new() },
            session: Some(session.to_owned()),
        };
        mirage_core::edit::promote(library.root(), Path::new(&found.environment), &promotion).map_err(err)?;
        Ok(name.to_owned())
    }

    /// What a client needs to run as connection `name` on this gateway: its base URL, a Claude
    /// Code command, a shell line, and the variables.
    pub fn client_setup(&self, name: &str) -> Result<ClientSetup, String> {
        clientenv::check_session(name).map_err(err)?;
        let gateway = self.running_gateway()?;
        let url = format!("http://127.0.0.1:{}", self.gateway_info().port);
        let (proxy, ca) = gateway.proxy();
        let files = match &ca {
            // Only the public roots and mirage's CA: the app's own environment says nothing about the client's.
            Some(ca) if proxy.is_some() => Some(clientenv::ca_files(ca, &clientenv::public_roots(), &self.home().join("ca").join("clients"), &HashMap::new()).map_err(err)?),
            _ => None,
        };
        let (bundle, node) = files.as_ref().map_or((None, None), |(b, n)| (Some(b.display().to_string()), Some(n.display().to_string())));
        let env = clientenv::client_env(&url, name, proxy.as_deref(), node.as_deref(), bundle.as_deref(), clientenv::Existing::default()).map_err(err)?;
        let openai = clientenv::codex_env(&url, name, proxy.as_deref(), node.as_deref(), bundle.as_deref(), clientenv::Existing::default()).map_err(err)?;
        let mirage = self.mirage_command();
        // A name may start with `~`, which a shell would expand.
        let quoted = Shell::native().quote(name);
        let claude = format!("{mirage} claude {quoted}");
        let shell = Shell::native().load(&format!("{mirage} use {quoted}"));
        let claude_vars = clientenv::CLAUDE_CODE_VARIABLES.iter().filter_map(|k| env.get(*k).map(|v| format!("{k}={v}"))).collect::<Vec<_>>().join("\n");
        let base_url = clientenv::connection_url(&url, name);
        let claude_home = clientenv::ensure_claude_home(self.home()).map_err(err)?.display().to_string();
        let codex = CodexSetup::new(&mirage, name, &clientenv::Codex::new(&url, name).map_err(err)?, Shell::native());
        let lines = clientenv::render(&either_api(&env, &openai), clientenv::Format::Env, name);
        Ok(ClientSetup { connection: name.to_owned(), env: env.into_iter().collect(), base_url, claude, shell, claude_vars, lines, claude_home, codex })
    }

    /// Attaches `environment`'s `web` to exactly `target`, whatever the gateway has seen.
    pub fn arm(&self, environment: &str, web: Variant, target: &Target) -> Result<Rule, String> {
        self.running_gateway()?.arm_target(environment, web, target).map_err(err)
    }

    /// Removes one rule, or every rule the user armed.
    pub fn disarm(&self, rule: Option<&str>) -> Result<usize, String> {
        Ok(self.running_gateway()?.disarm(rule))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Codex recipe's text as each platform's shell types it: the command with the name
    /// quoted, the argument quoted whole (its value holds `"`), and the `config.toml` line, which
    /// no shell reads.
    #[test]
    fn the_codex_setup_is_typed_for_the_shell() {
        let codex = clientenv::Codex::new("http://127.0.0.1:8790", "research").unwrap();
        let url = "http://127.0.0.1:8790/c/research/openai/v1";
        let posix = CodexSetup::new("mirage", "research", &codex, Shell::Posix);
        assert_eq!(
            posix,
            CodexSetup { command: "mirage codex research".into(), args: format!("-c 'openai_base_url=\"{url}\"'"), config: format!("openai_base_url = \"{url}\""), base_url: url.into() }
        );
        let powershell = CodexSetup::new("& 'C:\\Program Files\\Mirage\\mirage.exe'", "research", &codex, Shell::PowerShell);
        assert_eq!(
            powershell,
            CodexSetup {
                command: "& 'C:\\Program Files\\Mirage\\mirage.exe' codex 'research'".into(),
                args: format!("-c 'openai_base_url=\"{url}\"'"),
                config: format!("openai_base_url = \"{url}\""),
                base_url: url.into(),
            }
        );
        // A name a shell would expand reaches mirage as written.
        let home = clientenv::Codex::new("http://127.0.0.1:8790", "~").unwrap();
        for shell in [Shell::Posix, Shell::PowerShell] {
            let setup = CodexSetup::new("mirage", "~", &home, shell);
            assert_eq!((setup.command.as_str(), setup.args.as_str()), ("mirage codex '~'", "-c 'openai_base_url=\"http://127.0.0.1:8790/c/~/openai/v1\"'"), "{shell:?}");
        }
    }

    /// The variables for a client of either API: each API's own first, then the proxy's and the
    /// CA's once, though both sets hold them.
    #[test]
    fn one_set_of_variables_serves_a_client_of_either_api() {
        let (url, proxy, existing) = ("http://127.0.0.1:8790", "http://127.0.0.1:8791", clientenv::Existing::default);
        let anthropic = clientenv::client_env(url, "research", Some(proxy), Some("/ca/node.pem"), Some("/ca/bundle.pem"), existing()).unwrap();
        let openai = clientenv::codex_env(url, "research", Some(proxy), Some("/ca/node.pem"), Some("/ca/bundle.pem"), existing()).unwrap();
        let all = either_api(&anthropic, &openai);
        let names: Vec<&str> = all.keys().map(String::as_str).collect();
        assert_eq!(names[..4], ["ANTHROPIC_BASE_URL", "OPENAI_BASE_URL", "MIRAGE_CONNECTION", "CODEX_CA_CERTIFICATE"], "{names:?}");
        assert_eq!(names.len(), anthropic.len() + 3, "nothing twice: {names:?}");
        for (name, value) in anthropic.iter().chain(&openai) {
            assert_eq!(all.get(name), Some(value), "{name} as its own set gives it");
        }
        // With no proxy there is nothing shared, and each API's base URL is still there.
        let anthropic = clientenv::client_env(url, "research", None, None, None, existing()).unwrap();
        let openai = clientenv::codex_env(url, "research", None, None, None, existing()).unwrap();
        let all = either_api(&anthropic, &openai);
        assert_eq!(all.keys().map(String::as_str).collect::<Vec<_>>(), ["ANTHROPIC_BASE_URL", "OPENAI_BASE_URL", "MIRAGE_CONNECTION"]);
    }
}
