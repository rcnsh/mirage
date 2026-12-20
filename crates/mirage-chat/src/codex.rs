//! The Codex engine and adapter: each turn is a real `codex exec`, or `codex exec fork` of the parent turn's
//! session, run through the in-process gateway.
//!
//! # What no flag removes
//!
//! Beside [`DISABLED`] and [`CONFIG`], what the model is still offered, checked on a captured request (Codex CLI
//! 0.177.4, a ChatGPT sign-in, `gpt-6.3-astra`), and why each is left:
//!
//! - `exec` and `wait`: Codex's code mode. The model reaches every other tool, `web.run`
//!   among them, by a script in `exec`, and `wait` resumes one that is still running.
//! - Inside `exec`: `web__run`, the search this engine is for, and four tools no flag
//!   removes. `apply_patch` comes with the model's catalogue entry; the sandbox is read-only and
//!   approval is never given, so a patch fails. `list_mcp_resources`,
//!   `list_mcp_resource_templates` and `read_mcp_resource` are always there in code mode, and
//!   list nothing, since no MCP server is configured. `clock__curr_time` comes with the model's
//!   catalogue entry too, and tells the real time, as Codex's `<environment_context>` tells the
//!   real date.
//! - `send_message_to_user_async`, also from the catalogue: a note to the user mid-turn, which
//!   nobody answers.
//!
//! And the instructions: Codex's own prompt, the chat's system prompt, a three-line
//! `<permissions instructions>` block (read-only, no network, no approvals), and
//! `<environment_context>` (the working folder, the shell, the date and time zone).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use indexmap::IndexMap;
use mirage_gateway::clientenv::{self, Existing, codex_env, toml_string};
use mirage_gateway::{CodexSearch, Gateway, GatewayHandle};
use mirage_inspect::{AssistantMessage, ChatMessage, Content, ContentReasoning, ContentText, MessageContent, ModelUsage, ToolCall, ToolCallError, ToolMessage, short_uuid};
use mirage_model::names::{Provider, resolve};
use mirage_model::{Error, Levels, ModelInfo, ModelList, Response};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::client::Client;
use crate::engines::{Engine, OnMessage, Turn, TurnContext, TurnError};
use crate::harness::{self, Ask, Run, Setup, SignIn};
use crate::judge::{Unread, count, reply, said};
use crate::tree::ClientPrompt;

pub const CODEX: &str = Client::Codex.name();
pub const PROGRAM: &str = "codex";
pub const ERROR: &str = "CodexError";
/// The folder, beside the one Codex runs in, that holds the prompts chats put in place of Codex's own.
pub const PROMPTS: &str = "codex-prompts";
pub const NO_PROMPT_TO_REPLACE: &str =
    "Codex won't run without instructions, and this chat's system prompt is empty, so there is nothing to put in place of Codex's own; keep Codex's prompt, or give the chat a system prompt";
/// The tool a search reads as in a chat: the model's own name for it, outside Codex's code mode.
pub const WEB_RUN: &str = mirage_core::tools::openai::WEB_RUN;
pub const FOLDER: &str = "codex";
pub const SESSION_KEY: &str = "codex_session";

pub const DISABLED: [&str; 8] = ["shell_tool", "view_image", "image_generation", "apps", "plugins", "goals", "sleep_tool", "hooks"];

pub const CONFIG: [&str; 8] = [
    r#"sandbox_mode="read-only""#,
    r#"approval_policy="never""#,
    "agents.enabled=false",
    "tools.experimental_request_user_input.enabled=false",
    "skills.bundled.enabled=false",
    "skills.include_instructions=false",
    "project_doc_max_bytes=0",
    "project_root_markers=[]",
];

fn error(message: impl Into<String>) -> TurnError {
    TurnError::new(ERROR, message)
}

pub struct CodexEngine {
    setup: Setup,
}

impl CodexEngine {
    pub fn new(gateway: Arc<Gateway>, gateway_url: impl Into<String>, workdir: impl Into<PathBuf>, ca_dir: impl Into<PathBuf>) -> Self {
        CodexEngine { setup: Setup { gateway, gateway_url: gateway_url.into(), workdir: workdir.into(), ca_dir: ca_dir.into(), program: PROGRAM.into(), env: None } }
    }

    pub fn for_gateway(handle: &GatewayHandle, home: &Path) -> Self {
        CodexEngine { setup: Setup::for_gateway(handle, home, FOLDER, PROGRAM) }
    }

    pub fn with_codex(mut self, codex: impl Into<String>) -> Self {
        self.setup.program = codex.into();
        self
    }

    pub fn with_env(mut self, env: HashMap<String, String>) -> Self {
        self.setup.env = Some(env);
        self
    }

    pub fn with_workdir(mut self, workdir: impl Into<PathBuf>) -> Self {
        self.setup.workdir = workdir.into();
        self
    }

    pub fn command(&self, ctx: &TurnContext) -> Result<Vec<String>, TurnError> {
        let model = resolve(&ctx.model).map_or_else(|_| ctx.model.clone(), |(_, id)| id);
        let parent = ctx.meta.get(SESSION_KEY).and_then(Value::as_str).filter(|s| !s.is_empty());
        let mut cmd: Vec<String> = vec![self.setup.program.clone(), "exec".into()];
        cmd.extend(parent.map(|_| "fork".to_owned()));
        cmd.extend(["--json", "--skip-git-repo-check", "--ignore-user-config", "--strict-config", "-m", &model].map(str::to_owned));
        cmd.extend(DISABLED.iter().flat_map(|feature| ["--disable".to_owned(), (*feature).to_owned()]));
        // `fork` takes no `-s` or `-C`: the sandbox is a key here, and the folder is the process's own.
        cmd.extend(CONFIG.iter().flat_map(|setting| ["-c".to_owned(), (*setting).to_owned()]));
        let codex = clientenv::Codex::new(&self.setup.gateway_url, &harness::session(ctx)).map_err(|e| error(e.to_string()))?;
        cmd.extend(codex.args());
        if let Some(level) = ctx.reasoning.level() {
            cmd.extend(["-c".to_owned(), format!("model_reasoning_effort={}", clientenv::toml_string(level))]);
        }
        match ctx.client_prompt {
            ClientPrompt::Replace => {
                if let Some(problem) = Client::Codex.cannot_replace_prompt(&ctx.system) {
                    return Err(error(problem));
                }
                let file = self.instructions(&ctx.system);
                cmd.extend(["-c".to_owned(), format!("model_instructions_file={}", clientenv::toml_string(&file.display().to_string()))]);
            }
            ClientPrompt::Keep if !ctx.system.is_empty() => cmd.extend(["-c".to_owned(), format!("developer_instructions={}", clientenv::toml_string(&ctx.system))]),
            ClientPrompt::Keep => {}
        }
        cmd.extend(parent.map(str::to_owned));
        cmd.push("-".into());
        Ok(cmd)
    }

    /// One file per prompt, named by its digest, so every turn with that prompt reads the one file and nothing
    /// piles up per turn.
    fn instructions(&self, system: &str) -> PathBuf {
        let digest = hex::encode(Sha256::digest(system.as_bytes()));
        self.setup.workdir.with_file_name(PROMPTS).join(format!("{}.md", &digest[..16]))
    }

    fn write_instructions(&self, system: &str) -> Result<(), TurnError> {
        let path = self.instructions(system);
        if std::fs::read(&path).is_ok_and(|held| held == system.as_bytes()) {
            return Ok(());
        }
        let written = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| mirage_core::os::write_atomic(&path, system.as_bytes()));
        written.map_err(|e| error(format!("can't write {}: {e}", path.display())))
    }

    fn base_env(&self) -> Result<HashMap<String, String>, TurnError> {
        Client::Codex.launch_env(&self.setup.base_env(), &self.setup.workdir).map_err(error)
    }

    pub fn environment(&self, session: &str) -> Result<HashMap<String, String>, TurnError> {
        self.environment_from(self.base_env()?, session)
    }

    fn environment_from(&self, base: HashMap<String, String>, session: &str) -> Result<HashMap<String, String>, TurnError> {
        let proxy = self.setup.proxy(&base).map_err(error)?;
        let (url, node_ca, bundle) = match &proxy {
            Some(p) => (Some(p.url.as_str()), Some(p.node_ca.as_str()), Some(p.bundle.as_str())),
            None => (None, None, None),
        };
        // Only the gateway is exempt from the proxy, as for Claude Code: an inherited exclusion
        // would let a fetch reach the real site instead of the turn's web.
        let extra = codex_env(&self.setup.gateway_url, session, url, node_ca, bundle, Existing::default()).map_err(|e| error(e.to_string()))?;
        let mut env = base;
        env.extend(extra);
        Ok(env)
    }
}

pub fn check_model(model: &str) -> Option<String> {
    let openais = matches!(resolve(model), Ok((Provider::OpenAi, _)));
    (!openais).then(|| format!("the Codex engine runs OpenAI models only, not '{model}'"))
}

pub(crate) async fn models(program: &str, env: &HashMap<String, String>, workdir: &Path, wait: Duration) -> Result<ModelList, String> {
    let what = format!("{program} debug models");
    catalogue(&harness::ask(Ask { program, what: &what, args: &["debug", "models"], env, workdir, input: "", wait }).await?)
}

pub const SIGN_IN: &str = "codex login";

pub(crate) async fn sign_in(program: &str, env: &HashMap<String, String>, workdir: &Path, wait: Duration) -> Result<SignIn, String> {
    let what = format!("{program} login status");
    let answer = harness::answer(Ask { program, what: &what, args: &["login", "status"], env, workdir, input: "", wait }).await?;
    signed_in(answer.ok, &format!("{}\n{}", answer.stderr, answer.stdout)).map_err(|said| format!("`{what}` failed: {said}"))
}

/// `codex login status` says how on a line on stderr ("Logged in using ChatGPT", "API key configured", or "Not
/// logged in" with a failure). The line for an API key ends in part of the key, so only that it is a key is read.
pub fn signed_in(ok: bool, printed: &str) -> Result<SignIn, String> {
    let said: Vec<&str> = printed.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    if !ok {
        return match said.iter().any(|line| line.eq_ignore_ascii_case("not logged in")) {
            true => Ok(SignIn::Out),
            false => Err(said.last().map_or("no output", |last| harness::showable(last).unwrap_or(harness::WITHHELD)).to_owned()),
        };
    }
    let about_a_key = |words: &str| words.to_ascii_lowercase().contains("api key");
    // The line that says how comes before any other that mentions a key (a warning about one).
    let with = match said.iter().find_map(|line| line.strip_prefix("Logged in using ")) {
        Some(how) if about_a_key(how) => Some("an API key".to_owned()),
        Some(how) => harness::named(how.split(" - ").next().unwrap_or(how)).map(str::to_owned),
        None => said.iter().any(|line| line.to_ascii_lowercase().starts_with("api key configured")).then(|| "an API key".to_owned()),
    };
    Ok(SignIn::In { with })
}

/// Codex's model catalogue as `codex debug models` prints it, as a picker's list: the models with `visibility`
/// `list` (the hidden ones are internal and retired, which a typed slug still names), ranked by `priority`.
pub fn catalogue(printed: &str) -> Result<ModelList, String> {
    #[derive(Deserialize)]
    struct Catalogue {
        models: Vec<Value>,
    }
    let catalogue = serde_json::from_str::<Catalogue>(printed).map_err(|e| format!("`codex debug models` printed something that isn't a model catalogue: {e}"))?;
    // Each entry is read by the three fields this needs and for no more than its name: a field
    // of another shape in a later Codex costs that field, never the list.
    let mut entries: Vec<(f64, ModelInfo)> = catalogue
        .models
        .iter()
        .filter(|entry| entry.get("visibility").and_then(Value::as_str).is_none_or(|shown| shown == "list"))
        .filter_map(|entry| {
            let slug = entry.get("slug").and_then(Value::as_str).filter(|slug| !slug.trim().is_empty())?;
            let name = entry.get("display_name").and_then(Value::as_str).unwrap_or_default();
            let rank = entry.get("priority").and_then(Value::as_f64).unwrap_or(f64::INFINITY);
            let mut info = ModelInfo::new(slug, name, None).of(Provider::OpenAi);
            info.levels = reasoning_levels(entry);
            Some((rank, info))
        })
        .collect();
    // A stable sort: models Codex gives no rank keep their place after the ranked ones.
    entries.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok(ModelList::in_order(entries.into_iter().map(|(_, model)| model).collect()))
}

/// The levels `model_reasoning_effort` takes for a catalogue entry, and its default. `ultra` and `persistent` are
/// left out, since they change Codex's loop (delegation, long-running work) as well as the effort.
fn reasoning_levels(entry: &Value) -> Option<Levels> {
    const LOOP: [&str; 2] = ["ultra", "persistent"];
    let listed = entry.get("supported_reasoning_levels")?.as_array()?;
    let levels: Vec<String> = listed.iter().filter_map(|l| l.get("effort").and_then(Value::as_str)).filter(|l| !LOOP.contains(l)).map(str::to_owned).collect();
    let default = entry.get("default_reasoning_level").and_then(Value::as_str).filter(|d| levels.iter().any(|l| l == d)).map(str::to_owned);
    (!levels.is_empty()).then(|| Levels { levels, default, source: "Codex's model list".into() })
}

/// A user with a `CODEX_HOME` of their own gets a folder per home, this name and a digest of its path, so two
/// sign-ins never share one set of links.
pub const HOME: &str = "codex-home";

/// The sign-in, and the files Codex locks while it changes it, so a renewal here and one in the user's own Codex
/// take turns.
const LINKED: [&str; 3] = ["auth.json", "auth.lock", "auth.json.lock"];

fn set(env: &HashMap<String, String>, name: &str) -> Option<PathBuf> {
    env.get(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Codex's home where `CODEX_HOME` doesn't name one: `.codex` in the user's home, which on
/// Windows is the profile folder whatever `HOME` says, as Codex finds it. An `env` that names
/// no home leaves Codex to find the user's without one, as this does.
fn usual_home(env: &HashMap<String, String>) -> Option<PathBuf> {
    let users = if cfg!(windows) { set(env, "USERPROFILE").or_else(|| set(env, "HOME")) } else { set(env, "HOME") };
    Some(users.or_else(std::env::home_dir)?.join(".codex"))
}

/// Codex's home as Codex finds it: `CODEX_HOME` (a relative one from `workdir`), else the usual one. One folder
/// has one spelling here, however `env` writes it: with a trailing slash, through a link, relative.
fn home_in(env: &HashMap<String, String>, workdir: &Path) -> Option<PathBuf> {
    let named = set(env, "CODEX_HOME").map(|home| workdir.join(home)).or_else(|| usual_home(env))?;
    Some(mirage_core::os::resolve(&named))
}

/// The home mirage gives Codex, and the user's own it links to. `None` when `env` names no home to link to, or
/// one of mirage's already.
fn homes(env: &HashMap<String, String>, workdir: &Path) -> Option<(PathBuf, PathBuf)> {
    let (users, mirage) = (home_in(env, workdir)?, workdir.parent()?);
    let ours = |name: &std::ffi::OsStr| name.to_str().is_some_and(|name| name == HOME || name.strip_prefix(HOME).is_some_and(|rest| rest.starts_with('-')));
    if users.parent() == Some(&mirage_core::os::resolve(mirage)) && users.file_name().is_some_and(ours) {
        return None;
    }
    let usual = usual_home(env).is_some_and(|usual| mirage_core::os::resolve(&usual) == users);
    let name = match usual {
        true => HOME.to_owned(),
        false => format!("{HOME}-{}", &hex::encode(Sha256::digest(users.to_string_lossy().as_bytes()))[..12]),
    };
    Some((mirage.join(name), users))
}

/// A machine that never lets mirage make a link, not a failure of the moment.
fn no_links(e: &std::io::Error) -> bool {
    const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
    e.kind() == std::io::ErrorKind::Unsupported || (cfg!(windows) && e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD))
}

/// Every run of Codex gets its environment from here through [`Client::launch_env`], and from nowhere else.
pub fn own_home(env: &HashMap<String, String>, workdir: &Path) -> Result<HashMap<String, String>, String> {
    let mut env = env.clone();
    let Some((own, users)) = homes(&env, workdir) else { return Ok(env) };
    let linked = std::fs::create_dir_all(&own).and_then(|()| LINKED.iter().try_for_each(|name| link(&users.join(name), &own.join(name))));
    match linked {
        Ok(()) => {
            env.insert("CODEX_HOME".to_owned(), own.to_string_lossy().into_owned());
        }
        Err(e) if no_links(&e) => tracing::warn!("Codex runs in {} itself: {} couldn't be given a link to its sign-in ({e})", users.display(), own.display()),
        Err(e) => return Err(format!("mirage couldn't make Codex's home, {}: {e}", own.display())),
    }
    Ok(env)
}

fn symlink(target: &Path, at: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    return std::os::unix::fs::symlink(target, at);
    #[cfg(windows)]
    return std::os::windows::fs::symlink_file(target, at);
}

/// A file there that is no link, and newer than the user's own, is one Codex made (a sign-in made or renewed
/// here) and is left to it, since it may be the only copy that still works. One no newer than the user's is a copy
/// a restore or a sync left where the link was: it is kept beside as `<name>.kept` and the link put back, so this
/// Codex follows the user's sign-in again. A link, or such a copy, is replaced by a link made beside it and moved
/// over it, never removed first: removing it sent a concurrent caller to the user's own home. A reader can still
/// miss the name for the instant of the move (macOS doesn't hide it).
/// `target` needn't exist: a sign-in made later in the user's own home is found through the link.
fn link(target: &Path, at: &Path) -> std::io::Result<()> {
    static MADE: AtomicU64 = AtomicU64::new(0);
    let replace = || {
        let name = at.file_name().unwrap_or_default().to_string_lossy();
        let beside = at.with_file_name(format!(".{name}.{}.{}", std::process::id(), MADE.fetch_add(1, Ordering::Relaxed)));
        symlink(target, &beside)?;
        std::fs::rename(&beside, at).inspect_err(|_| drop(std::fs::remove_file(&beside)))
    };
    match std::fs::symlink_metadata(at) {
        Ok(found) if !found.file_type().is_symlink() => {
            let left_behind = found.is_file() && std::fs::metadata(target).and_then(|users| Ok(users.modified()? >= found.modified()?)).unwrap_or(false);
            if !left_behind {
                tracing::warn!("{} is a file of its own, not a link to {}: Codex here keeps that apart from the user's", at.display(), target.display());
                return Ok(());
            }
            // Several callers may be here at once. Each takes its own link to the file, and one that got the
            // link another caller has just put there instead has nothing left to do.
            let name = at.file_name().unwrap_or_default().to_string_lossy();
            let mine = at.with_file_name(format!(".{name}.kept.{}.{}", std::process::id(), MADE.fetch_add(1, Ordering::Relaxed)));
            match std::fs::hard_link(at, &mine) {
                // Linux refuses a link to what another caller's link has just been moved over, which has no
                // name left: that caller's link is there now, so look again.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return link(target, at),
                made => made?,
            }
            if std::fs::symlink_metadata(&mine).is_ok_and(|taken| taken.file_type().is_symlink()) {
                return std::fs::remove_file(&mine);
            }
            let kept = at.with_file_name(format!("{name}.kept"));
            // A rename onto another link to the same file succeeds and moves nothing, so `mine` may be left.
            let renamed = std::fs::rename(&mine, &kept);
            drop(std::fs::remove_file(&mine));
            renamed?;
            tracing::warn!("{} was a file older than {}, not a link to it: kept as {} and linked again", at.display(), target.display(), kept.display());
            replace()
        }
        Ok(_) if std::fs::read_link(at).is_ok_and(|leads| leads == target) => Ok(()),
        Ok(_) => replace(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => match symlink(target, at) {
            // Another caller made it first.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            made => made,
        },
        Err(e) => Err(e),
    }
}

/// A session's file under `home`, where Codex keeps it: `sessions/<year>/<month>/<day>/rollout-<time>-<id>.jsonl`.
fn session_file(home: &Path, session: &str) -> Option<PathBuf> {
    fn find(dir: &Path, ending: &str, depth: u8) -> Option<PathBuf> {
        let entries: Vec<PathBuf> = std::fs::read_dir(dir).ok()?.flatten().map(|entry| entry.path()).collect();
        let named = |path: &&PathBuf| path.file_name().is_some_and(|name| name.to_string_lossy().ends_with(ending));
        entries.iter().find(named).cloned().or_else(|| (depth > 0).then(|| entries.iter().filter(|path| path.is_dir()).find_map(|path| find(path, ending, depth - 1))).flatten())
    }
    let an_id = !session.is_empty() && session.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    an_id.then(|| find(&home.join("sessions"), &format!("-{session}.jsonl"), 3)).flatten()
}

/// The session a forked one continues, which its file names in its first line and holds none of.
fn forked_from(file: &Path) -> Option<String> {
    use std::io::BufRead;
    let first = std::io::BufReader::new(std::fs::File::open(file).ok()?).lines().next()?.ok()?;
    serde_json::from_str::<Value>(&first).ok()?["payload"]["forked_from_id"].as_str().map(str::to_owned)
}

/// Puts `session`'s file, and those of the sessions it was forked from, into the home `env` gives Codex when
/// another of mirage's homes, or the user's own (`users`, the environment before mirage's home was named), holds
/// them: `codex exec fork` needs only those files (checked on Codex CLI 0.177.4), and a chat's earlier turns ran in
/// another home when `CODEX_HOME` changed between them, or links couldn't be made then. Whether any was brought; a
/// fork whose session is nowhere fails as before.
pub fn bring_session(env: &HashMap<String, String>, users: &HashMap<String, String>, workdir: &Path, session: &str) -> bool {
    // A chat's turns each fork the one above, so a session's line is as long as its branch.
    const LONGEST_LINE: usize = 512;
    let Some(home) = home_in(env, workdir) else { return false };
    let (mut next, mut brought) = (Some(session.to_owned()), false);
    for _ in 0..LONGEST_LINE {
        let Some(session) = next.take() else { break };
        if session_file(&home, &session).is_none() {
            if !bring_one(&home, users, workdir, &session) {
                break;
            }
            brought = true;
        }
        next = session_file(&home, &session).as_deref().and_then(forked_from);
    }
    brought
}

fn bring_one(home: &Path, users: &HashMap<String, String>, workdir: &Path, session: &str) -> bool {
    let ours = |path: &PathBuf| path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name == HOME || name.strip_prefix(HOME).is_some_and(|rest| rest.starts_with('-')));
    let beside = workdir.parent().and_then(|mirage| std::fs::read_dir(mirage).ok()).into_iter().flatten().flatten().map(|entry| entry.path()).filter(ours);
    let others: Vec<PathBuf> = beside.chain(home_in(users, workdir)).map(|other| mirage_core::os::resolve(&other)).filter(|other| other.as_path() != home).collect();
    let Some((other, file)) = others.iter().find_map(|other| Some((other, session_file(other, session)?))) else { return false };
    let Ok(place) = file.strip_prefix(other).map(|within| home.join(within)) else { return false };
    let copied = std::fs::read(&file).and_then(|bytes| place.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| mirage_core::os::write_atomic(&place, &bytes)));
    copied.inspect_err(|e| tracing::warn!("couldn't copy Codex's session {session} from {} to {}: {e}", other.display(), home.display())).is_ok()
}

/// The instructions file Codex adds to every conversation from its home, with no switch to leave it out.
pub fn user_instructions(env: &HashMap<String, String>, workdir: &Path) -> Option<PathBuf> {
    let home = home_in(env, workdir)?;
    // As Codex reads it: the first of the two with anything but whitespace in it.
    ["AGENTS.override.md", "AGENTS.md"].into_iter().map(|name| home.join(name)).find(|path| path.is_file() && std::fs::read(path).is_ok_and(|bytes| !bytes.trim_ascii().is_empty()))
}

pub(crate) fn unfit(env: &HashMap<String, String>, workdir: &Path) -> Option<String> {
    let file = user_instructions(env, workdir)?;
    // Windows lets a program without the symlink right make links once Developer Mode is on.
    let way_out = if cfg!(windows) { "turn on Developer Mode in Windows' settings, which lets mirage make that home, or move the file aside to use Codex" } else { "move the file aside to use Codex" };
    Some(format!(
        "it adds {} to every conversation and has no switch that leaves it out, and mirage couldn't give it a home without that file here, so it would read differently here than anywhere else; {way_out}",
        file.display()
    ))
}

/// The instructions Codex judges under (`crate::judge`), in place of its own prompt. Codex won't
/// run with none, so this is one line that says nothing about the verdict.
pub const VERDICT_INSTRUCTIONS: &str = "Answer the message you are given.\n";

fn verdict_instructions(home: &Path) -> PathBuf {
    home.join(crate::judge::FOLDER).join("codex-instructions.md")
}

pub(crate) fn verdict_args(model: &str, level: Option<&str>, home: &Path) -> Vec<String> {
    let mut args: Vec<String> = ["exec", "--json", "--ephemeral", "--skip-git-repo-check", "--ignore-user-config", "--strict-config", "-m", model].map(str::to_owned).to_vec();
    args.extend(DISABLED.iter().flat_map(|feature| ["--disable".to_owned(), (*feature).to_owned()]));
    let settings = CONFIG.iter().map(|setting| (*setting).to_owned());
    let judging = [r#"web_search="disabled""#.to_owned(), format!("model_instructions_file={}", toml_string(&verdict_instructions(home).display().to_string()))];
    let effort = level.map(|level| format!("model_reasoning_effort={}", toml_string(level)));
    args.extend(settings.chain(judging).chain(effort).flat_map(|setting| ["-c".to_owned(), setting]));
    args.push("-".to_owned());
    args
}

pub(crate) fn prepare_verdict(home: &Path) -> Result<(), String> {
    let path = verdict_instructions(home);
    if std::fs::read(&path).is_ok_and(|held| held == VERDICT_INSTRUCTIONS.as_bytes()) {
        return Ok(());
    }
    let written = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| mirage_core::os::write_atomic(&path, VERDICT_INSTRUCTIONS.as_bytes()));
    written.map_err(|e| format!("can't write {}: {e}", path.display()))
}

/// The answer is the last `agent_message` (an earlier one is commentary). Codex counts cached input inside its
/// input tokens, where a reply here counts them apart. An `error` event alone is a notice (Codex says one for a
/// dropped stream it reconnects), so it is the failure only when the turn never completed.
pub fn verdict_reply(printed: &str, model: &str) -> Result<Response, Unread> {
    let client = Client::Codex;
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

#[async_trait]
impl Engine for CodexEngine {
    fn check_model(&self, model: &str) -> Option<String> {
        check_model(model)
    }

    async fn levels(&self, model: &str) -> Option<Levels> {
        let base = self.base_env().ok()?;
        let codex = self.setup.program_in(&base)?;
        let listed = models(&codex.display().to_string(), &base, &self.setup.workdir, harness::LIST_WAIT).await.ok()?;
        listed.find(model)?.levels.clone()
    }

    async fn turn(&self, ctx: TurnContext, on_message: OnMessage<'_>) -> Result<Turn, TurnError> {
        let base = self.base_env()?;
        let Some(codex) = self.setup.program_in(&base) else {
            return Err(error(format!("no `{}` on PATH: install Codex and sign in (`codex login`) to use this engine", self.setup.program)));
        };
        if let Some(problem) = check_model(&ctx.model) {
            return Err(error(problem));
        }
        if ctx.unseen.len() > 1 {
            // The forked session never saw the failed turn's messages; sending only the new one
            // would give the model a different conversation from the one the chat (and the judge) shows.
            return Err(error("a turn above this one failed or was cut short, so Codex's session lacks it; regenerate that turn, or send below the last finished one"));
        }
        if let Some(why) = Client::Codex.unfit(&base, &self.setup.workdir) {
            return Err(error(format!("Codex can't run here: {why}")));
        }
        let prompt = ctx.history.last().map(ChatMessage::text).unwrap_or_default();
        let session = harness::session(&ctx);
        if let Some(parent) = ctx.meta.get(SESSION_KEY).and_then(Value::as_str) {
            bring_session(&base, &self.setup.base_env(), &self.setup.workdir, parent);
        }
        let env = self.environment_from(base, &session)?;
        let cmd = self.command(&ctx)?;
        if ctx.client_prompt == ClientPrompt::Replace {
            self.write_instructions(&ctx.system)?;
        }
        let lease = self.setup.lend(&ctx, &session).map_err(error)?;

        let model = resolve(&ctx.model).map_or_else(|_| ctx.model.clone(), |(_, id)| id);
        let mut reader = EventReader::new(on_message, &model);
        // Codex takes no limit on its model calls, so the gateway counts them and the turn ends at one more.
        let stop = ctx.max_model_calls.map(|calls| Box::pin(lease.limit_calls(calls)) as std::pin::Pin<Box<dyn Future<Output = ()> + Send>>);
        let client = Run { name: PROGRAM, given: &self.setup.program, program: &codex, args: &cmd[1..], workdir: &self.setup.workdir, env: &env, prompt, stop };
        let exit = harness::run(client, |event| {
            // What the gateway answered since the last event: a search's event comes after its answer.
            reader.answered(lease.take_searches());
            reader.feed(event);
        })
        .await
        .map_err(error)?;
        if exit.stopped {
            // What Codex had said is the turn so far; its exit and any notice are of being ended.
            reader.stop_reason = Some(mirage_model::LoopEnd::MaxModelCalls.stop_reason().to_owned());
        }
        reader.finish();
        let mut meta = Map::new();
        harness::settle(&lease, &mut meta).await;
        crate::engines::keep_browser(&mut meta, &lease.browser().await);
        if exit.stopped {
            meta.insert("mirage_session".to_owned(), Value::from(session));
            if let Some(codex_session) = reader.session.clone() {
                meta.insert(SESSION_KEY.to_owned(), Value::from(codex_session));
            }
            return Ok(Turn { messages: reader.messages, stop_reason: reader.stop_reason, meta, usage: IndexMap::new() });
        }
        // What `codex exec fork` says of a session its home doesn't hold, in an event or as it exits.
        let no_session = |words: &str| words.contains("no rollout found for thread id");
        if reader.error.as_deref().is_some_and(no_session) || (!exit.status.success() && no_session(&exit.detail)) {
            return Err(error(
                "Codex's home holds no session for the turn above this one (the chat's turns ran on another machine, or in another Codex home), so Codex can't continue it: regenerate the chat from its first turn, or start a new one",
            ));
        }
        if let Some(failed) = reader.error.take() {
            return Err(error(failed));
        }
        if !exit.status.success() {
            return Err(error(format!("codex exited with {}: {}", exit.code(), exit.detail)));
        }
        let Some(codex_session) = reader.session.clone() else { return Err(error("codex reported no session id")) };
        let mut ids = Map::from_iter([(SESSION_KEY.to_owned(), Value::from(codex_session)), ("mirage_session".to_owned(), Value::from(session))]);
        ids.append(&mut meta);
        // One count for the session, under the turn's model: the turns above may have run on another.
        let mut before = ModelUsage::default();
        harness::earlier(&ctx.meta).values().for_each(|earlier| before += earlier);
        let usage = reader.usage.iter().map(|(model, counts)| (model.clone(), harness::less(counts, &before))).collect();
        if !reader.usage.is_empty() {
            ids.insert(harness::SESSION_USAGE.to_owned(), json!(reader.usage));
        }
        Ok(Turn { messages: reader.messages, stop_reason: reader.stop_reason, meta: ids, usage })
    }
}

/// `codex exec --json`'s events as Inspect messages. One model response becomes one assistant message, as on the
/// API: reasoning and commentary are gathered until the call they lead to completes. A `web_search` event never
/// says what its call returned, so its text is the gateway's record of it ([`answered`](Self::answered)).
pub struct EventReader<'a> {
    on_message: OnMessage<'a>,
    pub messages: Vec<ChatMessage>,
    pub session: Option<String>,
    pub stop_reason: Option<String>,
    pub error: Option<String>,
    /// The session's counts so far, a forked session's earlier turns among them.
    pub usage: IndexMap<String, ModelUsage>,
    model: String,
    pending: Vec<Content>,
    searches: VecDeque<CodexSearch>,
    /// The latest `error` event, which is the turn's failure only if the turn never completes:
    /// Codex also prints one for a stream it then retries.
    notice: Option<String>,
    ids: HashSet<String>,
}

fn str_of<'v>(map: &'v Map<String, Value>, key: &str) -> Option<&'v str> {
    map.get(key).and_then(Value::as_str)
}

/// Whether a call with `commands` could be the one a `web_search` event is about, by the kind
/// of call the event says it was. Codex names a search as one (`action.type` is `search`) and
/// every other command as `other`, so an event that says search is never a call that searched
/// for nothing; an event that says anything else says too little to rule a call out.
fn could_be(item: &Map<String, Value>, commands: &Value) -> bool {
    let searched = item.get("action").and_then(|action| action.get("type")).and_then(Value::as_str) == Some("search");
    !searched || ["search_query", "image_query"].iter().any(|command| commands.get(command).is_some())
}

impl<'a> EventReader<'a> {
    pub fn new(on_message: OnMessage<'a>, model: &str) -> Self {
        EventReader {
            on_message,
            messages: Vec::new(),
            session: None,
            stop_reason: None,
            error: None,
            usage: IndexMap::new(),
            model: model.to_owned(),
            pending: Vec::new(),
            searches: VecDeque::new(),
            notice: None,
            ids: HashSet::new(),
        }
    }

    /// The web is lent to the turn's own connection, which only its Codex is on.
    pub fn answered(&mut self, searches: Vec<CodexSearch>) {
        self.searches.extend(searches);
    }

    pub fn feed(&mut self, event: &Map<String, Value>) {
        match str_of(event, "type") {
            Some("thread.started") => {
                if let Some(id) = str_of(event, "thread_id").filter(|id| !id.is_empty()) {
                    self.session = Some(id.to_owned());
                }
            }
            Some("item.completed") => {
                if let Some(item) = event.get("item").and_then(Value::as_object) {
                    self.item(item);
                }
            }
            Some("turn.completed") => {
                self.flush(Vec::new());
                self.stop_reason = Some("stop".into());
                // Codex counts cached input tokens among the input tokens.
                let n = |key: &str| count(&event.get("usage").map_or(Value::Null, |usage| usage[key].clone()));
                let (input, cached, output) = (n("input_tokens"), n("cached_input_tokens"), n("output_tokens"));
                let usage = ModelUsage {
                    input_tokens: input.saturating_sub(cached),
                    output_tokens: output,
                    total_tokens: input + output,
                    input_tokens_cache_write: Some(n("cache_write_input_tokens")),
                    input_tokens_cache_read: Some(cached),
                    reasoning_tokens: Some(n("reasoning_output_tokens")),
                    ..Default::default()
                };
                self.usage = IndexMap::from([(format!("openai/{}", self.model), usage)]);
            }
            Some("turn.failed") => {
                self.flush(Vec::new());
                let message = event.get("error").and_then(|e| e.get("message")).and_then(Value::as_str).filter(|m| !m.is_empty());
                self.error = Some(format!("codex: {}", message.or(self.notice.as_deref()).unwrap_or("the turn failed")));
            }
            Some("error") => self.notice = str_of(event, "message").map(str::to_owned),
            _ => {}
        }
    }

    fn item(&mut self, item: &Map<String, Value>) {
        match str_of(item, "type") {
            Some("agent_message") => {
                let Some(text) = str_of(item, "text").filter(|text| !text.is_empty()) else { return };
                // A message already gathered was a response of its own: no call followed it.
                if self.pending.iter().any(|part| matches!(part, Content::Text(_))) {
                    self.flush(Vec::new());
                }
                self.pending.push(Content::Text(ContentText { text: text.to_owned(), ..Default::default() }));
                if str_of(item, "phase") == Some("final_answer") {
                    self.flush(Vec::new());
                }
            }
            Some("reasoning") => {
                if let Some(text) = str_of(item, "text").filter(|text| !text.is_empty()) {
                    // Codex shows the model's reasoning summary, never the reasoning itself.
                    self.pending.push(Content::Reasoning(ContentReasoning { summary: Some(text.to_owned()), ..Default::default() }));
                }
            }
            Some("web_search") => self.search(item),
            // A notice of Codex's own (a warning), not something the model did.
            Some("error") | None => {}
            Some(other) => self.other(other, item),
        }
    }

    fn search(&mut self, item: &Map<String, Value>) {
        let id = str_of(item, "call_id").filter(|id| !id.is_empty()).map_or_else(short_uuid, str::to_owned);
        let id = self.own(id);
        let Some(answered) = self.claim(item) else {
            // Codex made the call and the gateway kept no answer: it failed before one was given.
            let mut arguments = Map::new();
            if let Some(query) = str_of(item, "query").filter(|q| !q.is_empty()) {
                arguments.insert("search_query".into(), json!([{"q": query}]));
            }
            self.flush(vec![ToolCall::new(id.clone(), WEB_RUN, arguments)]);
            return self.result(id, WEB_RUN, String::new(), Some("the search failed before the web answered it".into()));
        };
        let arguments = match answered.commands {
            Value::Object(commands) => commands,
            Value::Null => Map::new(),
            other => Map::from_iter([("commands".to_owned(), other)]),
        };
        self.flush(vec![ToolCall::new(id.clone(), WEB_RUN, arguments)]);
        self.result(id, WEB_RUN, answered.output, None);
    }

    /// Codex names a search after the `exec` script that made it, and one script can make several; calls and
    /// results are paired by id, so a repeat gets the first suffix (`-2`, `-3`) no call of the turn has yet.
    fn own(&mut self, id: String) -> String {
        let mut own = id.clone();
        let mut uses = 1;
        while !self.ids.insert(own.clone()) {
            uses += 1;
            own = format!("{id}-{uses}");
        }
        own
    }

    /// A reference id counts the conversation's calls, so an event that lists ids takes the record whose first id
    /// is its first. One that lists nothing takes the oldest record that showed nothing and [`could_be`] its call,
    /// so a call the gateway never answered takes no other call's text. Only an event that doesn't say (no
    /// `ref_id`s) goes by the order the gateway answered in.
    fn claim(&mut self, item: &Map<String, Value>) -> Option<CodexSearch> {
        let listed = item.get("results").and_then(Value::as_array);
        let found = match listed.map(|listed| listed.first().map(|first| first.get("ref_id").and_then(Value::as_str))) {
            Some(Some(Some(id))) => self.searches.iter().position(|search| search.results.first().is_some_and(|shown| shown.ref_id == id))?,
            Some(None) => self.searches.iter().position(|search| search.results.is_empty() && could_be(item, &search.commands))?,
            Some(Some(None)) | None => 0,
        };
        self.searches.remove(found)
    }

    /// A tool the fixed setup couldn't remove, kept so the chat shows everything the model did.
    fn other(&mut self, kind: &str, item: &Map<String, Value>) {
        let id = str_of(item, "id").filter(|id| !id.is_empty()).map_or_else(short_uuid, str::to_owned);
        let mut arguments = item.clone();
        arguments.remove("id");
        arguments.remove("type");
        let status = arguments.remove("status");
        // What came of it is the result, so none of it stays among the arguments.
        let came: Vec<Value> = ["aggregated_output", "result", "error"].into_iter().filter_map(|key| arguments.remove(key)).collect();
        let came = came.into_iter().find(|value| !value.is_null() && value.as_str() != Some(""));
        let text = match came.or(status.clone()) {
            Some(Value::String(text)) => text,
            Some(other) => other.to_string(),
            None => String::new(),
        };
        let failed = matches!(status.as_ref().and_then(Value::as_str), Some("failed" | "declined")).then(|| text.clone());
        let id = self.own(id);
        self.flush(vec![ToolCall::new(id.clone(), kind, arguments)]);
        self.result(id, kind, text, failed);
    }

    fn result(&mut self, call_id: String, function: &str, text: String, failed: Option<String>) {
        self.emit(ChatMessage::Tool(ToolMessage {
            id: Some(short_uuid()),
            content: MessageContent::Text(text),
            function: Some(function.to_owned()),
            tool_call_id: Some(call_id),
            error: failed.map(|message| ToolCallError { kind: "unknown".into(), message, extra: Map::new() }),
            ..Default::default()
        }));
    }

    fn flush(&mut self, calls: Vec<ToolCall>) {
        let content = std::mem::take(&mut self.pending);
        if content.is_empty() && calls.is_empty() {
            return;
        }
        let tool_calls = (!calls.is_empty()).then_some(calls);
        self.emit(ChatMessage::Assistant(AssistantMessage { id: Some(short_uuid()), content: MessageContent::Parts(content), tool_calls, model: Some(self.model.clone()), ..Default::default() }));
    }

    pub fn finish(&mut self) {
        self.flush(Vec::new());
        if self.stop_reason.is_none()
            && self.error.is_none()
            && let Some(notice) = self.notice.take()
        {
            self.error = Some(format!("codex: {notice}"));
        }
    }

    fn emit(&mut self, message: ChatMessage) {
        (self.on_message)(message.clone());
        self.messages.push(message);
    }
}
