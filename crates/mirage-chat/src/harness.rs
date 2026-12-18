//! What the harness engines share: a real client (Claude Code, Codex) run as a child process for
//! one turn, through the in-process gateway and proxy, on a web lent to the turn.
//!
//! Each engine keeps what is its own: its command line, the variables its client reads, its
//! event reader, the key it keeps its session under, its error kind and which models it runs.
//! Here is the rest. Where the client runs and on which gateway ([`Setup`]); the session a turn
//! is named ([`session`]) and the web lent to it for as long as it runs ([`Setup::lend`]); the
//! child itself ([`run`]): started from a cleared environment, given the prompt on stdin, its
//! stdout read a line at a time as JSON events, whatever else it printed kept for the error, and
//! killed with every process it started when the turn ends or its future is dropped (a cancelled
//! turn), so nothing of it is left on a connection whose lease is gone; and the wait for the
//! pages the proxy is still recording into the turn's web ([`settle`]).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, LazyLock};

use mirage_gateway::clientenv::{ca_files, public_roots};
use mirage_gateway::{Gateway, GatewayHandle, Lease};
use serde_json::{Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use crate::engines::TurnContext;

/// How much of a client's stderr a failed turn keeps, from the end.
const STDERR_KEEP: usize = 4000;
/// How long a finished turn waits for the real pages the proxy is still recording into its web.
const SETTLE: std::time::Duration = std::time::Duration::from_secs(10);

static PUBLIC_ROOTS: LazyLock<String> = LazyLock::new(public_roots);

/// The URL a client on this machine reaches a server bound to `addr` at: a wildcard bind is
/// reached on the loopback of its own family.
pub fn client_url(addr: SocketAddr) -> String {
    let ip = addr.ip();
    let host = if ip.is_unspecified() {
        if ip.is_ipv6() { "[::1]".to_owned() } else { "127.0.0.1".to_owned() }
    } else if ip.is_ipv6() {
        format!("[{ip}]")
    } else {
        ip.to_string()
    };
    format!("http://{host}:{}", addr.port())
}

/// The last `keep` characters of `text`, trimmed.
fn tail(text: &str, keep: usize) -> String {
    let text = text.trim();
    let n = text.chars().count();
    text.chars().skip(n.saturating_sub(keep)).collect()
}

/// An engine that runs a real client through a gateway: what a caller that starts the gateway
/// only when a chat needs it (the CLI, the app) asks of the engine before one runs.
pub trait Harness: crate::engines::Engine + Sized {
    /// The engine's name, as chats record it.
    const NAME: &'static str;
    /// The kind its turn errors carry.
    const ERROR: &'static str;

    /// Why the engine can't run `model`, if it can't: what its
    /// [`check_model`](crate::engines::Engine::check_model) answers, without an engine to ask.
    fn model_problem(model: &str) -> Option<String>;

    /// An engine on a running gateway, keeping what it writes under `home` (the mirage home).
    fn for_gateway(handle: &GatewayHandle, home: &Path) -> Self;
}

/// The session a turn's client runs as: the connection its web is lent to.
pub(crate) fn session(ctx: &TurnContext) -> String {
    format!("chat-{}-{}", ctx.chat_id, ctx.node_id)
}

/// Where a harness engine runs its client, and on which gateway.
pub(crate) struct Setup {
    pub gateway: Arc<Gateway>,
    /// The gateway's URL, as a client on this machine reaches it.
    pub gateway_url: String,
    /// The folder the client runs in (made when needed).
    pub workdir: PathBuf,
    /// Where the CA files the client trusts are written.
    pub ca_dir: PathBuf,
    /// The client's program: a name on `PATH`, or a path.
    pub program: String,
    /// What the client starts from instead of this process's environment.
    pub env: Option<HashMap<String, String>>,
}

/// What a client needs to fetch through the gateway's proxy: the proxy's URL and the two CA
/// files ([`ca_files`]).
pub(crate) struct Proxy {
    pub url: String,
    /// What Python and curl trust.
    pub bundle: String,
    /// What Node adds to its roots.
    pub node_ca: String,
}

impl Setup {
    /// A setup on a running gateway, with the client `program` working in `<home>/<folder>` and
    /// its CA files in `<home>/ca/clients`.
    pub fn for_gateway(handle: &GatewayHandle, home: &Path, folder: &str, program: &str) -> Self {
        Setup { gateway: handle.gateway(), gateway_url: client_url(handle.addr()), workdir: home.join(folder), ca_dir: home.join("ca").join("clients"), program: program.into(), env: None }
    }

    /// The environment the client starts from, before the engine points it at the gateway.
    pub fn base_env(&self) -> HashMap<String, String> {
        self.env.clone().unwrap_or_else(|| std::env::vars().collect())
    }

    /// The program's path, found on `base`'s `PATH`: on Windows that is `name.exe` or npm's
    /// `name.cmd`, and the client is run by the path found.
    pub fn program_in(&self, base: &HashMap<String, String>) -> Option<PathBuf> {
        mirage_core::os::which(&self.program, mirage_core::os::path_in(base))
    }

    /// The gateway's proxy and the CA files a client starting from `base` trusts it by, or
    /// `None` when the gateway runs no proxy.
    pub fn proxy(&self, base: &HashMap<String, String>) -> Result<Option<Proxy>, String> {
        let (Some(url), Some(ca_cert)) = self.gateway.proxy() else { return Ok(None) };
        let (bundle, node_ca) = ca_files(&ca_cert, &PUBLIC_ROOTS, &self.ca_dir, base).map_err(|e| format!("can't write the CA files to {}: {e}", self.ca_dir.display()))?;
        Ok(Some(Proxy { url, bundle: bundle.display().to_string(), node_ca: node_ca.display().to_string() }))
    }

    /// Lends the turn's web to `session` until the lease drops, however the turn ends: the
    /// gateway and the proxy serve the session from it and log into it. Then makes the folder
    /// the client runs in.
    pub fn lend(&self, ctx: &TurnContext, session: &str) -> Result<Lease, String> {
        let lease = self.gateway.lend(&ctx.environment, ctx.world.clone(), session, &format!("chat {}", ctx.chat_id)).map_err(|e| e.0)?;
        std::fs::create_dir_all(&self.workdir).map_err(|e| format!("can't make {}: {e}", self.workdir.display()))?;
        Ok(lease)
    }
}

/// One run of a client.
pub(crate) struct Client<'a> {
    /// What messages call the client: `claude`, `codex`.
    pub name: &'a str,
    /// The program as the engine was given it, which a failure to start it names.
    pub given: &'a str,
    /// The program's path ([`Setup::program_in`]).
    pub program: &'a Path,
    pub args: &'a [String],
    pub workdir: &'a Path,
    /// The whole environment it starts from.
    pub env: &'a HashMap<String, String>,
    /// What it reads on stdin.
    pub prompt: String,
}

/// How a client's run ended.
pub(crate) struct Exit {
    pub status: ExitStatus,
    /// What it said that wasn't an event, for the error of a run that failed: the end of its
    /// stderr, else the end of what its stdout held that wasn't an event, else `no output`.
    pub detail: String,
}

impl Exit {
    /// The exit code, or how the process ended without one.
    pub fn code(&self) -> String {
        self.status.code().map_or_else(|| self.status.to_string(), |c| c.to_string())
    }
}

/// Runs `client` to its end, handing each JSON object it prints on a line of stdout to `event`.
/// Nothing of the client outlives the run: however it ends, and when the future is dropped, the
/// client and every process it started are killed (`mirage_core::os::spawn_group`). An error is
/// why it couldn't be started, read or waited for, worded for the turn's error.
pub(crate) async fn run(client: Client<'_>, mut event: impl FnMut(&Map<String, Value>)) -> Result<Exit, String> {
    let name = client.name;
    let mut command = mirage_core::os::command(client.program);
    command.args(client.args).current_dir(client.workdir).env_clear().envs(client.env).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    // The program is often a launcher that runs the real client as its child, so the turn holds
    // the whole group: dropped with this future or at its end, it kills every process of it.
    let (mut child, group) = mirage_core::os::spawn_group(command).map_err(|e| format!("can't start {}: {e}", client.given))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    let prompt = client.prompt;
    let writer = tokio::spawn(async move {
        // The client may quit before reading its prompt; its exit code and stderr say why.
        let _ = stdin.write_all(prompt.as_bytes()).await;
        let _ = stdin.shutdown().await;
    });
    let errors = tokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf).await;
        buf
    });

    let mut other: Vec<String> = Vec::new(); // anything on stdout that isn't an event, kept for the error
    let mut stdout = BufReader::new(stdout);
    let mut line = Vec::new();
    loop {
        line.clear();
        match stdout.read_until(b'\n', &mut line).await {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) => return Err(format!("reading {name}'s output: {e}")),
        }
        if line.trim_ascii().is_empty() {
            continue;
        }
        // Read as bytes: a line that isn't UTF-8 JSON is kept for the error, not fatal.
        match serde_json::from_slice::<Value>(&line) {
            Ok(Value::Object(object)) => event(&object),
            Ok(_) => {}
            Err(_) => other.push(String::from_utf8_lossy(&line).trim().to_owned()),
        }
    }
    let status = child.wait().await.map_err(|e| format!("waiting for {name}: {e}"))?;
    // The client has exited and is reaped; anything it left running ends here, before the turn's
    // lease does, since a process still on the connection would then be forwarded untested.
    drop(group);
    writer.abort();
    let err = tail(&String::from_utf8_lossy(&errors.await.unwrap_or_default()), STDERR_KEEP);
    let detail = [err, tail(&other.join("\n"), STDERR_KEEP)].into_iter().find(|s| !s.is_empty()).unwrap_or_else(|| "no output".into());
    Ok(Exit { status, detail })
}

/// A question put to a client outside any turn: which models it offers, whether it is signed in.
pub(crate) struct Ask<'a> {
    /// The client's program as it was given: a name on `env`'s `PATH`, or a path.
    pub program: &'a str,
    /// What is being run, as a failure names it: `codex debug models`.
    pub what: &'a str,
    pub args: &'a [&'a str],
    /// The whole environment it starts from, as a turn's client does.
    pub env: &'a HashMap<String, String>,
    /// The folder it runs in (made when needed): the one the client's turns run in, which is
    /// mirage's own and empty. A client reads settings from where it runs, and some of them run
    /// commands (Claude Code's hooks), so it is never a folder anyone else could write to.
    pub workdir: &'a Path,
    /// What it reads on stdin, which is then closed.
    pub input: &'a str,
    /// How long it may take before it is killed with everything it started.
    pub wait: std::time::Duration,
}

/// Whether a client is signed in, as the client itself says when asked. mirage reads no
/// credential to learn it, and keeps nothing that names the account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignIn {
    /// Signed in. `with` is how, in words that follow "Signed in with": "a Claude Max
    /// subscription", "ChatGPT", "an API key"; `None` where the client doesn't say.
    In { with: Option<String> },
    /// Not signed in: a turn on this client would fail until the person signs in.
    Out,
}

/// What a client printed in answer to an [`Ask`], and whether it exited with success.
pub(crate) struct Answer {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Answer {
    /// The last thing it said on stderr, as a failure quotes it.
    pub fn last_words(&self) -> &str {
        self.stderr.lines().map(str::trim).rfind(|line| !line.is_empty()).unwrap_or("no output")
    }
}

/// What stands in for words a client said that [`showable`] withholds.
pub(crate) const WITHHELD: &str = "it said something that may name a key or an account, which isn't shown";

/// What a client said about its sign-in, when it can be shown. A client's own words there can
/// hold part of a key (Codex prints a masked one) or name the account, and what the app shows
/// ends up in screenshots and bug reports, so anything that looks like either is withheld: an
/// address, a masked or whole key, a token.
pub(crate) fn showable(said: &str) -> Option<&str> {
    let telling = said.contains('@') || said.contains('*') || said.contains("sk-") || said.contains("eyJ");
    (!telling).then_some(said)
}

/// A short name a client gave (a way of signing in, a plan, where a key came from), when it
/// reads as a name: a few plain words, and nothing [`showable`] withholds.
pub(crate) fn named(said: &str) -> Option<&str> {
    let said = said.trim();
    let plain = !said.is_empty() && said.chars().count() <= 40 && said.chars().all(|c| c.is_alphanumeric() || " ._-/".contains(c));
    showable(said).filter(|_| plain)
}

/// Runs a client once for an answer and gives back what it printed, whatever it exited with
/// (some answers are an exit code: a client that isn't signed in says so with a failure).
/// Nothing of it outlives the question: the program is often a launcher, so its whole group is
/// killed when the wait runs out and when it has answered ([`mirage_core::os::spawn_group`]). An
/// error says why there is no answer, in words a picker can show.
pub(crate) async fn answer(ask: Ask<'_>) -> Result<Answer, String> {
    let Ask { program, what, .. } = ask;
    let Some(path) = mirage_core::os::which(program, mirage_core::os::path_in(ask.env)) else {
        return Err(format!("no `{program}` on PATH"));
    };
    std::fs::create_dir_all(ask.workdir).map_err(|e| format!("can't make {}: {e}", ask.workdir.display()))?;
    let mut command = mirage_core::os::command(&path);
    command.args(ask.args).current_dir(ask.workdir).env_clear().envs(ask.env).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let (mut child, _group) = mirage_core::os::spawn_group(command).map_err(|e| format!("can't start {program}: {e}"))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let input = ask.input.to_owned();
    let answered = async {
        // The client may quit before it reads this; its exit code and stderr say why.
        let _ = stdin.write_all(input.as_bytes()).await;
        drop(stdin);
        child.wait_with_output().await
    };
    let Ok(output) = tokio::time::timeout(ask.wait, answered).await else {
        return Err(format!("`{what}` didn't finish in {} seconds", ask.wait.as_secs_f32()));
    };
    let output = output.map_err(|e| format!("waiting for {program}: {e}"))?;
    Ok(Answer { ok: output.status.success(), stdout: String::from_utf8_lossy(&output.stdout).into_owned(), stderr: String::from_utf8_lossy(&output.stderr).into_owned() })
}

/// [`answer`] for a question a failure can't answer: what the client printed, or why it failed
/// in its own last words.
pub(crate) async fn ask(ask: Ask<'_>) -> Result<String, String> {
    let what = ask.what;
    let answer = answer(ask).await?;
    if !answer.ok {
        return Err(format!("`{what}` failed: {}", answer.last_words()));
    }
    Ok(answer.stdout)
}

/// Waits a while for the real pages the model read through the proxy to land in the lent web's
/// log (each is logged once mirage has recorded it too), since the turn's log is saved when the
/// turn returns. Those that never came are counted in `meta` as `unlogged_fetches`.
pub(crate) async fn settle(lease: &Lease, meta: &mut Map<String, Value>) {
    let unlogged = lease.settle(SETTLE).await;
    if unlogged > 0 {
        tracing::warn!("{unlogged} real pages were still being recorded when the turn ended; its web log lacks them");
        meta.insert("unlogged_fetches".to_owned(), Value::from(unlogged));
    }
}
