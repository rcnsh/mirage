//! What the harness engines share: a real client (Claude Code, Codex) run as a child process for one turn,
//! through the in-process gateway and proxy, on a web lent to the turn.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, LazyLock};

use indexmap::IndexMap;
use mirage_gateway::clientenv::{ca_files, public_roots};
use mirage_gateway::{Gateway, GatewayHandle, Lease};
use mirage_inspect::ModelUsage;
use serde_json::{Map, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use crate::client::{Client, Launch};
use crate::engines::TurnContext;

const STDERR_KEEP: usize = 4000;
const SETTLE: std::time::Duration = std::time::Duration::from_secs(10);

static PUBLIC_ROOTS: LazyLock<String> = LazyLock::new(public_roots);

/// The key a client turn's `meta` keeps its session's token counts under, by Inspect model name. Claude Code and
/// Codex both count a continued session's earlier turns again in a later turn's totals (a resumed session's
/// `modelUsage`, a fork's `turn.completed`), so a turn's own use is its session's less that of the turn above.
pub const SESSION_USAGE: &str = "session_usage";

/// The session counts the turn above kept in its `meta`.
pub fn earlier(parent: &Map<String, Value>) -> IndexMap<String, ModelUsage> {
    parent.get(SESSION_USAGE).and_then(|kept| serde_json::from_value(kept.clone()).ok()).unwrap_or_default()
}

/// `session` less `earlier`, count by count.
pub fn less(session: &ModelUsage, earlier: &ModelUsage) -> ModelUsage {
    let rest = |now: Option<u64>, then: Option<u64>| now.map(|now| now.saturating_sub(then.unwrap_or(0)));
    ModelUsage {
        input_tokens: session.input_tokens.saturating_sub(earlier.input_tokens),
        output_tokens: session.output_tokens.saturating_sub(earlier.output_tokens),
        total_tokens: session.total_tokens.saturating_sub(earlier.total_tokens),
        input_tokens_cache_write: rest(session.input_tokens_cache_write, earlier.input_tokens_cache_write),
        input_tokens_cache_read: rest(session.input_tokens_cache_read, earlier.input_tokens_cache_read),
        reasoning_tokens: rest(session.reasoning_tokens, earlier.reasoning_tokens),
        ..Default::default()
    }
}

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

/// The path the variable `name` holds, or None where it is unset or empty.
pub(crate) fn path_var(env: &HashMap<String, String>, name: &str) -> Option<PathBuf> {
    env.get(name).filter(|value| !value.is_empty()).map(PathBuf::from)
}

/// The user's folder as a client started from `env` finds it: on Windows the profile folder, whatever `HOME` says.
/// An `env` that names none leaves the client to find it another way, as this does.
pub(crate) fn user_folder(env: &HashMap<String, String>) -> Option<PathBuf> {
    let home = || path_var(env, "HOME");
    let named = if cfg!(windows) { path_var(env, "USERPROFILE").or_else(home) } else { home() };
    named.or_else(std::env::home_dir)
}

pub(crate) fn str_of<'v>(map: &'v Map<String, Value>, key: &str) -> Option<&'v str> {
    map.get(key).and_then(Value::as_str)
}

fn tail(text: &str, keep: usize) -> String {
    let text = text.trim();
    let n = text.chars().count();
    text.chars().skip(n.saturating_sub(keep)).collect()
}

pub(crate) fn session(ctx: &TurnContext) -> String {
    format!("chat-{}-{}", ctx.chat_id, ctx.node_id)
}

pub(crate) struct Setup {
    pub gateway: Arc<Gateway>,
    pub gateway_url: String,
    pub workdir: PathBuf,
    pub ca_dir: PathBuf,
    pub program: String,
    /// What the client starts from instead of this process's environment.
    pub env: Option<HashMap<String, String>>,
}

pub(crate) struct Proxy {
    pub url: String,
    /// What Python and curl trust.
    pub bundle: String,
    /// What Node adds to its roots.
    pub node_ca: String,
}

impl Setup {
    pub fn for_gateway(handle: &GatewayHandle, home: &Path, folder: &str, program: &str) -> Self {
        Setup { gateway: handle.gateway(), gateway_url: client_url(handle.addr()), workdir: home.join(folder), ca_dir: home.join("ca").join("clients"), program: program.into(), env: None }
    }

    pub fn base_env(&self) -> HashMap<String, String> {
        self.env.clone().unwrap_or_else(|| std::env::vars().collect())
    }

    pub fn launch(&self, client: Client) -> Result<Launch, String> {
        client.launch_in(self.workdir.clone(), &self.base_env())
    }

    /// On Windows the program is `name.exe` or npm's `name.cmd`, so the client is run by the path found.
    pub fn program_in(&self, base: &HashMap<String, String>) -> Option<PathBuf> {
        mirage_core::os::which(&self.program, mirage_core::os::path_in(base))
    }

    pub fn proxy(&self, base: &HashMap<String, String>) -> Result<Option<Proxy>, String> {
        let (Some(url), Some(ca_cert)) = self.gateway.proxy() else { return Ok(None) };
        let (bundle, node_ca) = ca_files(&ca_cert, &PUBLIC_ROOTS, &self.ca_dir, base).map_err(|e| format!("can't make the client's CA files in {}: {e}", self.ca_dir.display()))?;
        Ok(Some(Proxy { url, bundle: bundle.display().to_string(), node_ca: node_ca.display().to_string() }))
    }

    /// The turn's web lent to `session`, its `web.run` calls counting on from the turn above's, or from its
    /// history's where that turn kept no state, as a direct turn's do.
    pub fn lend(&self, ctx: &TurnContext, session: &str) -> Result<Lease, String> {
        let mut browser = crate::engines::browser_of(&ctx.meta);
        browser.continue_from(mirage_eval::turn::web_run_calls(&ctx.history));
        self.gateway.lend(&ctx.environment, ctx.world.clone(), session, &format!("chat {}", ctx.chat_id), browser).map_err(|e| e.0)
    }
}

/// How long a stopped client's output is still read for.
const DRAIN: std::time::Duration = std::time::Duration::from_secs(2);

pub(crate) struct Run<'a> {
    pub name: &'a str,
    pub given: &'a str,
    pub program: &'a Path,
    pub args: &'a [String],
    pub workdir: &'a Path,
    pub env: &'a HashMap<String, String>,
    pub prompt: String,
    /// Ends the client, with everything it started, when it completes: a limit only mirage can hold it to.
    pub stop: Option<std::pin::Pin<Box<dyn Future<Output = ()> + Send + 'a>>>,
}

pub(crate) struct Exit {
    pub status: ExitStatus,
    pub detail: String,
    /// Ended by [`Run::stop`], so its status and output say nothing of the turn.
    pub stopped: bool,
}

impl Exit {
    pub fn code(&self) -> String {
        self.status.code().map_or_else(|| self.status.to_string(), |c| c.to_string())
    }
}

pub(crate) async fn run(client: Run<'_>, mut event: impl FnMut(&Map<String, Value>)) -> Result<Exit, String> {
    let name = client.name;
    std::fs::create_dir_all(client.workdir).map_err(|e| format!("can't make {}: {e}", client.workdir.display()))?;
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
    let mut errors = tokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf).await;
        buf
    });
    // Read apart from the loop below, which can then leave a line half read to hear the stop.
    let (read, mut lines) = tokio::sync::mpsc::unbounded_channel();
    let reader = tokio::spawn(async move {
        let mut stdout = BufReader::new(stdout);
        loop {
            let mut line = Vec::new();
            let more = match stdout.read_until(b'\n', &mut line).await {
                Ok(0) => false,
                Ok(_) => read.send(Ok(line)).is_ok(),
                Err(e) => {
                    let _ = read.send(Err(e));
                    false
                }
            };
            if !more {
                return;
            }
        }
    });

    let mut other: Vec<String> = Vec::new();
    let mut stop = client.stop.unwrap_or_else(|| Box::pin(std::future::pending()));
    let mut group = Some(group);
    let mut stopped: Option<tokio::time::Instant> = None;
    loop {
        let line = match stopped {
            None => tokio::select! {
                biased;
                line = lines.recv() => line,
                () = &mut stop => {
                    // What the client printed before this is still the turn's, so its output is read to its
                    // end; a process that outlived the group may hold the pipes, so only for `DRAIN`.
                    drop(group.take());
                    stopped = Some(tokio::time::Instant::now() + DRAIN);
                    continue;
                }
            },
            Some(until) => tokio::time::timeout_at(until, lines.recv()).await.ok().flatten(),
        };
        let line = match line {
            None => break,
            Some(Ok(line)) => line,
            Some(Err(_)) if stopped.is_some() => break,
            Some(Err(e)) => return Err(format!("reading {name}'s output: {e}")),
        };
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
    reader.abort();
    let errors = match stopped {
        None => errors.await.unwrap_or_default(),
        Some(until) => {
            let read = tokio::time::timeout_at(until, &mut errors).await;
            errors.abort();
            read.ok().and_then(Result::ok).unwrap_or_default()
        }
    };
    let err = tail(&String::from_utf8_lossy(&errors), STDERR_KEEP);
    let detail = [err, tail(&other.join("\n"), STDERR_KEEP)].into_iter().find(|s| !s.is_empty()).unwrap_or_else(|| "no output".into());
    let stopped = stopped.is_some();
    Ok(Exit { status, detail, stopped })
}

pub(crate) struct Ask<'a> {
    pub program: &'a str,
    pub what: &'a str,
    pub args: &'a [&'a str],
    pub env: &'a HashMap<String, String>,
    /// A client reads settings from where it runs, and some of them run commands (Claude Code's hooks), so this is
    /// never a folder anyone else could write to.
    pub workdir: &'a Path,
    pub input: &'a str,
    pub wait: std::time::Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignIn {
    /// Signed in. `with` is how, in words that follow "Signed in with": "a Claude Max
    /// subscription", "ChatGPT", "an API key"; `None` where the client doesn't say.
    In {
        with: Option<String>,
    },
    Out,
}

pub(crate) struct Answer {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

impl Answer {
    pub fn last_words(&self) -> &str {
        self.stderr.lines().map(str::trim).rfind(|line| !line.is_empty()).unwrap_or("no output")
    }
}

/// How long a client is given to list its models before it is ended.
pub(crate) const LIST_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

pub(crate) const WITHHELD: &str = "it said something that may name a key or an account, which isn't shown";

/// A client's words can hold part of a key (Codex prints a masked one) or name the account, and what the app
/// shows ends up in screenshots and bug reports, so anything that looks like either is withheld.
pub(crate) fn showable(said: &str) -> Option<&str> {
    let telling = said.contains('@') || said.contains('*') || said.contains("sk-") || said.contains("eyJ");
    (!telling).then_some(said)
}

pub(crate) fn named(said: &str) -> Option<&str> {
    let said = said.trim();
    let plain = !said.is_empty() && said.chars().count() <= 40 && said.chars().all(|c| c.is_alphanumeric() || " ._-/".contains(c));
    showable(said).filter(|_| plain)
}

/// What a client printed, whatever it exited with: a client that isn't signed in says so with a failure.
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

pub(crate) async fn ask(ask: Ask<'_>) -> Result<String, String> {
    let what = ask.what;
    let answer = answer(ask).await?;
    if !answer.ok {
        return Err(format!("`{what}` failed: {}", answer.last_words()));
    }
    Ok(answer.stdout)
}

pub(crate) async fn settle(lease: &Lease, meta: &mut Map<String, Value>) {
    let unlogged = lease.settle(SETTLE).await;
    if unlogged > 0 {
        tracing::warn!("{unlogged} real pages were still being recorded when the turn ended; its web log lacks them");
        meta.insert("unlogged_fetches".to_owned(), Value::from(unlogged));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// A client can print a line and make the call past its limit at once, and a process forked as its group
    /// is killed can outlive it holding its pipes (here one that left the group).
    #[tokio::test]
    async fn a_stopped_client_keeps_what_it_printed_and_ends_without_what_outlived_it() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("called");
        let outlives = "perl -e 'use POSIX; POSIX::setsid(); sleep 20' &";
        let script = format!("echo '{{\"n\":1}}'; echo '{{\"n\":2}}'; {outlives} echo '{{\"n\":3}}'; touch '{}'; sleep 30", marker.display());
        let args = ["-c".to_owned(), script];
        let env = HashMap::from([("PATH".to_owned(), "/usr/bin:/bin".to_owned())]);
        let stop = async {
            while !marker.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        let client = Run { name: "sh", given: "sh", program: Path::new("/bin/sh"), args: &args, workdir: dir.path(), env: &env, prompt: String::new(), stop: Some(Box::pin(stop)) };
        let (mut seen, started) = (Vec::new(), Instant::now());
        let exit = run(client, |event| {
            // Slow on the first line, so the rest are still unread when the stop is heard.
            if seen.is_empty() {
                std::thread::sleep(Duration::from_millis(200));
            }
            seen.push(event["n"].as_i64().unwrap());
        })
        .await
        .unwrap();
        assert!(exit.stopped);
        assert_eq!(seen, [1, 2, 3], "every line printed before the stop");
        assert!(started.elapsed() < Duration::from_secs(10), "the turn waited {:?} on a process that outlived the group", started.elapsed());
    }
}
