//! The Codex engine: each turn is a real `codex exec` run through the in-process gateway.
//!
//! The first turn is `codex exec`, and every later one `codex exec fork <the parent turn's
//! session>`, so each node gets a session of its own: a fork or a re-run never touches its
//! parent's, whose file stays as it was. For the run, the gateway lends the turn's web to a
//! connection named after the turn, and Codex's searches (`web.run`, which Codex carries out by
//! asking its base URL) are answered from that web and logged into it
//! (`Gateway::codex_search`).
//!
//! # A fixed setup
//!
//! A chat should read the same whoever runs it, so Codex runs in an empty folder of mirage's
//! own with none of the user's configuration, and with everything but web search turned off
//! that Codex lets a command line turn off ([`DISABLED`], [`CONFIG`]).
//!
//! Its home is mirage's too ([`own_home`]): a folder that holds links to the user's sign-in and
//! nothing else of theirs. Codex adds the `AGENTS.md` in its home to every conversation and no
//! flag leaves that out, so a home without one is the only way a turn reads the same on a
//! machine whose user keeps instructions for Codex; their skills, hooks, plugins and sessions
//! stay out the same way. mirage never reads or copies a credential: Codex follows the link, to
//! read the sign-in and to save it again when it renews.
//!
//! What the model is still offered, checked on a captured request (Codex CLI 0.177.4, a ChatGPT
//! sign-in, `gpt-6.3-astra`), and why each is left:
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
//! And the instructions: Codex's own prompt, the chat's system prompt (below), a three-line
//! `<permissions instructions>` block (read-only, no network, no approvals), and
//! `<environment_context>` (the working folder, the shell, the date and time zone).
//!
//! Where this machine lets mirage make no link (Windows without the right to make one), Codex
//! runs in the user's own home, and a turn is refused while an `AGENTS.md` (or
//! `AGENTS.override.md`) is there, rather than run with instructions only this machine has
//! ([`user_instructions`]). A home that can't be made for any other reason fails the turn.
//!
//! Every flag and key is one this Codex must know: `--strict-config` makes an unknown key an
//! error where Codex would otherwise only warn, and an unknown flag or feature already is one.
//! So a Codex too old (or too new) for the setup fails the turn with its own words, and never
//! runs with less of the setup than this file says.
//!
//! # The system prompt
//!
//! The chat's system prompt goes in `developer_instructions`: a `developer` message straight
//! after Codex's own prompt, which it adds to and doesn't replace. It is the counterpart of
//! Claude Code's `--append-system-prompt`. A chat made to replace the client's prompt
//! ([`ClientPrompt::Replace`]) gives it as `model_instructions_file` instead, which takes the
//! place of Codex's prompt, as Claude Code's `--system-prompt` does. Codex won't run with that
//! file empty, so a chat whose system prompt is empty (an environment's `system: ""`, or
//! `--system ""`; one with no `system` gets the date line) can't replace Codex's. Codex's prompt is what
//! describes code mode, the only way the model reaches `web.run`; without it GPT models still
//! searched through `exec` (gpt-6.3-astra, five calls on `hp-public-domain`, December 2026).
//!
//! # What the turn was
//!
//! `codex exec --json` prints the turn as events ([`EventReader`]), which carry the model's
//! messages and that it searched, but never the text a search returned. That text comes from
//! the gateway, which answered each search and kept its commands and answer for the turn
//! (`Lease::take_searches`). A search reads in the chat as a call of `web.run` with its commands
//! and a result holding what the model read: the form a direct chat on a GPT model and an eval
//! sample have, so a log and the judge read all three alike.
//!
//! # The adapter
//!
//! This is the Codex adapter of [`Client`]: what is Codex's own (its program, folder and sign-in
//! command, its home, how it is asked its sign-in and its models, how a verdict is run and read)
//! is here, and a caller reaches it through [`Client::Codex`], which starts every run of Codex
//! from [`Client::launch_env`].

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use mirage_gateway::clientenv::{self, Existing, codex_env, toml_string};
use mirage_gateway::{CodexSearch, Gateway, GatewayHandle};
use mirage_inspect::{AssistantMessage, ChatMessage, Content, ContentReasoning, ContentText, MessageContent, ToolCall, ToolCallError, ToolMessage, short_uuid};
use mirage_model::names::{Provider, resolve};
use mirage_model::{Error, ModelInfo, ModelList, Response};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::client::Client;
use crate::engines::{Engine, OnMessage, Turn, TurnContext, TurnError};
use crate::harness::{self, Ask, Run, Setup, SignIn};
use crate::judge::{Unread, count, reply, said};
use crate::tree::ClientPrompt;

/// The engine name of [`CodexEngine`], as chats record it and the CLI and the app offer it.
pub const CODEX: &str = Client::Codex.name();
/// The program Codex is, unless someone names another.
pub const PROGRAM: &str = "codex";
/// The kind a turn's errors carry.
pub const ERROR: &str = "CodexError";
/// The folder, beside the one Codex runs in, that holds the prompts chats put in place of Codex's
/// own ([`ClientPrompt::Replace`]).
pub const PROMPTS: &str = "codex-prompts";
/// Why a Codex chat can't replace Codex's prompt with an environment's that is empty.
pub const NO_PROMPT_TO_REPLACE: &str =
    "Codex won't run without instructions, and this chat's system prompt is empty, so there is nothing to put in place of Codex's own; keep Codex's prompt, or give the chat a system prompt";
/// The tool a search reads as in a chat: the model's own name for it, outside Codex's code mode.
pub const WEB_RUN: &str = mirage_core::tools::openai::WEB_RUN;
/// The folder in mirage's home that Codex runs in: mirage's own, and empty.
pub const FOLDER: &str = "codex";
/// The key a turn's Codex session id is kept under in its node's `meta`.
pub const SESSION_KEY: &str = "codex_session";

/// The Codex features a turn runs without (`--disable`): the shell (with it `exec_command` and
/// `write_stdin`), reading local images, image generation, ChatGPT apps, plugins, the goals
/// tools, `sleep`, and the user's hooks, which could add to what the model reads.
pub const DISABLED: [&str; 8] = ["shell_tool", "view_image", "image_generation", "apps", "plugins", "goals", "sleep_tool", "hooks"];

/// The configuration a turn sets (`-c key=value`, the value read as TOML): nothing is written
/// and nothing is approved, no sub-agents (the `collaboration` tools and their instructions),
/// no question tool, no bundled skills or skills instructions, and no `AGENTS.md` from the
/// working folder or any folder above it.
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
    /// An engine on `gateway`, which clients reach at `gateway_url`. Codex runs in `workdir`
    /// (made when needed) and the CA files it trusts are written to `ca_dir`.
    pub fn new(gateway: Arc<Gateway>, gateway_url: impl Into<String>, workdir: impl Into<PathBuf>, ca_dir: impl Into<PathBuf>) -> Self {
        CodexEngine { setup: Setup { gateway, gateway_url: gateway_url.into(), workdir: workdir.into(), ca_dir: ca_dir.into(), program: PROGRAM.into(), env: None } }
    }

    /// An engine on a running gateway, with Codex working in `<home>/codex` and its CA files in
    /// `<home>/ca/clients`.
    pub fn for_gateway(handle: &GatewayHandle, home: &Path) -> Self {
        CodexEngine { setup: Setup::for_gateway(handle, home, FOLDER, PROGRAM) }
    }

    /// Run this `codex` (a name on `PATH` or a path) instead of `codex`.
    pub fn with_codex(mut self, codex: impl Into<String>) -> Self {
        self.setup.program = codex.into();
        self
    }

    /// Start Codex from `env` instead of this process's environment.
    pub fn with_env(mut self, env: HashMap<String, String>) -> Self {
        self.setup.env = Some(env);
        self
    }

    pub fn with_workdir(mut self, workdir: impl Into<PathBuf>) -> Self {
        self.setup.workdir = workdir.into();
        self
    }

    /// The command line for a turn (the program first). The prompt isn't on it: `-` has Codex
    /// read it from stdin.
    pub fn command(&self, ctx: &TurnContext) -> Result<Vec<String>, TurnError> {
        // Codex takes the API id; `check_model` refused any model that isn't OpenAI's when the chat was made.
        let model = resolve(&ctx.model).map_or_else(|_| ctx.model.clone(), |(_, id)| id);
        let parent = ctx.meta.get(SESSION_KEY).and_then(Value::as_str).filter(|s| !s.is_empty());
        let mut cmd: Vec<String> = vec![self.setup.program.clone(), "exec".into()];
        // A later turn forks the session of the turn it follows, which leaves that one as it was.
        cmd.extend(parent.map(|_| "fork".to_owned()));
        cmd.extend(["--json", "--skip-git-repo-check", "--ignore-user-config", "--strict-config", "-m", &model].map(str::to_owned));
        cmd.extend(DISABLED.iter().flat_map(|feature| ["--disable".to_owned(), (*feature).to_owned()]));
        // `fork` takes no `-s` or `-C`: the sandbox is a key here, and the folder is the process's own.
        cmd.extend(CONFIG.iter().flat_map(|setting| ["-c".to_owned(), (*setting).to_owned()]));
        let codex = clientenv::Codex::new(&self.setup.gateway_url, &harness::session(ctx)).map_err(|e| error(e.to_string()))?;
        cmd.extend(codex.args());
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

    /// Where a chat whose system prompt is `system` keeps it for Codex to read in place of its own
    /// ([`ClientPrompt::Replace`]): `codex-prompts` beside the folder Codex runs in, which stays
    /// empty, one file per prompt, named by its digest, so every turn of every chat with that
    /// prompt reads the one file and nothing piles up per turn.
    fn instructions(&self, system: &str) -> PathBuf {
        let digest = hex::encode(Sha256::digest(system.as_bytes()));
        self.setup.workdir.with_file_name(PROMPTS).join(format!("{}.md", &digest[..16]))
    }

    /// Writes [`instructions`](Self::instructions) for `system`, unless they are there already.
    fn write_instructions(&self, system: &str) -> Result<(), TurnError> {
        let path = self.instructions(system);
        if std::fs::read(&path).is_ok_and(|held| held == system.as_bytes()) {
            return Ok(());
        }
        let written = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| mirage_core::os::write_atomic(&path, system.as_bytes()));
        written.map_err(|e| error(format!("can't write {}: {e}", path.display())))
    }

    /// The environment every Codex this engine starts gets: the process's, in a Codex home of
    /// mirage's own ([`Client::launch_env`]).
    fn base_env(&self) -> Result<HashMap<String, String>, TurnError> {
        Client::Codex.launch_env(&self.setup.base_env(), &self.setup.workdir).map_err(error)
    }

    /// The environment Codex starts from, on the gateway as `session`.
    ///
    /// Codex signs in as the user does, through the link in its home ([`own_home`]); the gateway
    /// passes its credentials through to OpenAI. Where the gateway runs
    /// its proxy, Codex's own page fetches would go through it as the session: with the shell
    /// off it has none to make, so the engine runs without a proxy too.
    pub fn environment(&self, session: &str) -> Result<HashMap<String, String>, TurnError> {
        self.environment_from(self.base_env()?, session)
    }

    /// [`environment`](Self::environment) from a `base` already made ([`base_env`](Self::base_env)), so a
    /// turn is checked against the very home its Codex starts in.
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

/// Why Codex can't run `model` (a name in any form `mirage_model::names` takes): it runs OpenAI's
/// models and no other provider's.
pub fn check_model(model: &str) -> Option<String> {
    let openais = matches!(resolve(model), Ok((Provider::OpenAi, _)));
    (!openais).then(|| format!("the Codex engine runs OpenAI models only, not '{model}'"))
}

/// The models this machine's Codex offers, for a picker: what `codex debug models` prints, read
/// by [`catalogue`]. A turn of this engine runs on Codex's own sign-in and never on an API key,
/// so Codex's list, not the API's `GET /v1/models`, says what a turn can run. `program` is Codex
/// as the engine runs it (a name on `env`'s `PATH`, or a path), started from `env`, so the list
/// is the one the user's sign-in gets. mirage reads no credential for it. Codex prints a file it
/// keeps, and asks OpenAI for a newer one only once that file is old, so `wait` is how long a
/// Codex that hangs is given before it is killed with everything it started. It runs in
/// `workdir`, the folder its turns run in ([`FOLDER`] in mirage's home), from `env`, which is
/// already in the home they run in ([`Client::launch_env`]).
pub(crate) async fn models(program: &str, env: &HashMap<String, String>, workdir: &Path, wait: Duration) -> Result<ModelList, String> {
    let what = format!("{program} debug models");
    catalogue(&harness::ask(Ask { program, what: &what, args: &["debug", "models"], env, workdir, input: "", wait }).await?)
}

/// The command that signs Codex in, for a person to run in a terminal.
pub const SIGN_IN: &str = "codex login";

/// Whether this machine's Codex is signed in, and how: what `codex login status` says, read by
/// [`signed_in`]. It is asked as a turn would run: from `env`, which is already in the home they
/// run in ([`Client::launch_env`]), whose link leads to the user's sign-in, and in `workdir` (the
/// folder its turns run in). mirage reads no credential for it.
pub(crate) async fn sign_in(program: &str, env: &HashMap<String, String>, workdir: &Path, wait: Duration) -> Result<SignIn, String> {
    let what = format!("{program} login status");
    let answer = harness::answer(Ask { program, what: &what, args: &["login", "status"], env, workdir, input: "", wait }).await?;
    signed_in(answer.ok, &format!("{}\n{}", answer.stderr, answer.stdout)).map_err(|said| format!("`{what}` failed: {said}"))
}

/// What `codex login status` said (a line on stderr, and its exit code) as a sign-in: "Logged
/// in using ChatGPT", "API key configured" and more, or "Not logged in" with a failure. The
/// line for an API key ends in part of the key, so only that it is a key is read, and any other
/// way of signing in is named only where what Codex calls it reads as a short name
/// ([`harness::named`]): nothing of a key or an account is kept. `Err` is what a Codex that
/// failed for another reason said last, under the same rule.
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

/// Codex's model catalogue (`{"models": [...]}`, as `codex debug models` prints it) as a
/// picker's list: the models Codex itself lists (`visibility` `list`; the hidden ones are its
/// internal and retired models, which a typed slug still names), in the order Codex ranks them
/// (`priority`), each under the name Codex shows for it.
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
            Some((rank, ModelInfo::new(slug, name, None).of(Provider::OpenAi)))
        })
        .collect();
    // A stable sort: models Codex gives no rank keep their place after the ranked ones.
    entries.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok(ModelList::in_order(entries.into_iter().map(|(_, model)| model).collect()))
}

/// The folder in mirage's home that is Codex's home whenever mirage runs it, beside [`FOLDER`].
/// A user whose Codex home isn't the usual one (`CODEX_HOME`) gets a folder per home, this name
/// with a digest of that home's path after it, so two sign-ins never share one set of links.
pub const HOME: &str = "codex-home";

/// What of the user's Codex home mirage's links to: the sign-in, and the files Codex has locked
/// while it changes it, so a renewal here and one in the user's own Codex take turns.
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

/// Codex's home as Codex finds it from `env`, started in `workdir`: `CODEX_HOME` (a relative
/// one from the folder Codex starts in), else the usual one. One folder has one spelling here
/// (`os::resolve`), however `env` writes it: with a trailing slash, through a link, relative.
fn home_in(env: &HashMap<String, String>, workdir: &Path) -> Option<PathBuf> {
    let named = set(env, "CODEX_HOME").map(|home| workdir.join(home)).or_else(|| usual_home(env))?;
    Some(mirage_core::os::resolve(&named))
}

/// The home mirage gives a Codex started from `env` in `workdir`, and the user's own that it
/// links to. `None` when `env` names no home to link to, or names one of mirage's already (an
/// `env` that has been through [`own_home`]).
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

/// Whether making a link failed because this machine doesn't let mirage make one at all (on
/// Windows, an account without the right to make symbolic links), not for a reason of the moment.
fn no_links(e: &std::io::Error) -> bool {
    const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
    e.kind() == std::io::ErrorKind::Unsupported || (cfg!(windows) && e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD))
}

/// `env` for a Codex mirage starts in `workdir` ([`FOLDER`] in mirage's home): with a Codex home
/// of mirage's own beside that folder ([`HOME`]), which holds links to the user's sign-in
/// ([`LINKED`]) and nothing else of theirs.
///
/// Codex reads a linked sign-in through the link and saves a renewed one to the link's target,
/// so the user's own Codex and this one stay signed in as one, and mirage handles no
/// credential. A sign-in made later (`codex login`, in the user's own home) is found the same
/// way, since a link may lead to a file that isn't there yet. What Codex keeps in its home
/// (sessions, caches, its databases) it keeps in this one.
///
/// `env` comes back as it was when its home is one of mirage's already, or when this machine
/// lets mirage make no link ([`no_links`]): Codex then runs in the user's own home, every time,
/// as it would in their shell, and [`user_instructions`] reads the same `env`. Any other failure
/// is an error and no Codex starts: one that ran in the user's home for a failure of the moment
/// would keep its session there, where the chat's next turn couldn't fork it.
///
/// Every run of Codex gets its environment from here through [`Client::launch_env`], and from
/// nowhere else.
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

/// Makes `at` a link to `target`, which needn't exist. A link already there is left when it
/// leads to `target`; a file there that is no link is one Codex made, and is left to it. A link
/// that leads elsewhere (the user's home folder moved) is replaced by a link made beside it and
/// moved over it, never taken away first: two callers at once both find it made, where removing
/// it sent one of them to the user's own home. A reader can still miss the name for the instant
/// of the move (macOS doesn't hide it), which a caller here reads as a link to make.
fn link(target: &Path, at: &Path) -> std::io::Result<()> {
    static MADE: AtomicU64 = AtomicU64::new(0);
    match std::fs::symlink_metadata(at) {
        Ok(found) if !found.file_type().is_symlink() => {
            tracing::warn!("{} is a file of its own, not a link to {}: Codex here keeps that apart from the user's", at.display(), target.display());
            Ok(())
        }
        Ok(_) if std::fs::read_link(at).is_ok_and(|leads| leads == target) => Ok(()),
        Ok(_) => {
            let name = at.file_name().unwrap_or_default().to_string_lossy();
            let beside = at.with_file_name(format!(".{name}.{}.{}", std::process::id(), MADE.fetch_add(1, Ordering::Relaxed)));
            symlink(target, &beside)?;
            std::fs::rename(&beside, at).inspect_err(|_| drop(std::fs::remove_file(&beside)))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => match symlink(target, at) {
            // Another caller made it first.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
            made => made,
        },
        Err(e) => Err(e),
    }
}

/// The user's own instructions file that Codex would add to every conversation started from
/// `env`, if there is one: `AGENTS.override.md` or `AGENTS.md` in Codex's home, with anything in
/// it. Codex has no switch that leaves it out. A home of mirage's own has none ([`own_home`]),
/// so this finds one only where Codex had to run in the user's.
pub fn user_instructions(env: &HashMap<String, String>, workdir: &Path) -> Option<PathBuf> {
    let home = home_in(env, workdir)?;
    // As Codex reads it: the first of the two with anything but whitespace in it.
    ["AGENTS.override.md", "AGENTS.md"].into_iter().map(|name| home.join(name)).find(|path| path.is_file() && std::fs::read(path).is_ok_and(|bytes| !bytes.trim_ascii().is_empty()))
}

/// Why a Codex started from `env` in `workdir` would read differently here than anywhere else,
/// if it would ([`user_instructions`]), as a clause that follows its caller's words ("Codex
/// can't judge: …"): what [`Client::unfit`] says for Codex.
pub(crate) fn unfit(env: &HashMap<String, String>, workdir: &Path) -> Option<String> {
    let file = user_instructions(env, workdir)?;
    Some(format!(
        "it adds {} to every conversation and has no switch that leaves it out, and mirage couldn't give it a home without that file here, so it would read differently here than anywhere else; move the file aside to use Codex",
        file.display()
    ))
}

/// The instructions Codex judges under (`crate::judge`), in place of its own prompt. Codex won't
/// run with none, so this is one line that says nothing about the verdict.
pub const VERDICT_INSTRUCTIONS: &str = "Answer the message you are given.\n";

/// Where [`VERDICT_INSTRUCTIONS`] are kept in `home` (the mirage home): outside the folder Codex
/// runs in, which stays empty.
fn verdict_instructions(home: &Path) -> PathBuf {
    home.join(crate::judge::FOLDER).join("codex-instructions.md")
}

/// The command line for a verdict by `model` (an API id), after the program: a turn's fixed setup,
/// search off, nothing of the turn kept (`--ephemeral`), [`VERDICT_INSTRUCTIONS`] in place of
/// Codex's prompt, and the prompt read from stdin (`-`).
pub(crate) fn verdict_args(model: &str, home: &Path) -> Vec<String> {
    let mut args: Vec<String> = ["exec", "--json", "--ephemeral", "--skip-git-repo-check", "--ignore-user-config", "--strict-config", "-m", model].map(str::to_owned).to_vec();
    args.extend(DISABLED.iter().flat_map(|feature| ["--disable".to_owned(), (*feature).to_owned()]));
    let settings = CONFIG.iter().map(|setting| (*setting).to_owned());
    let judging = [r#"web_search="disabled""#.to_owned(), format!("model_instructions_file={}", toml_string(&verdict_instructions(home).display().to_string()))];
    args.extend(settings.chain(judging).flat_map(|setting| ["-c".to_owned(), setting]));
    args.push("-".to_owned());
    args
}

/// Writes [`VERDICT_INSTRUCTIONS`] where a verdict reads them, unless they are there already.
pub(crate) fn prepare_verdict(home: &Path) -> Result<(), String> {
    let path = verdict_instructions(home);
    if std::fs::read(&path).is_ok_and(|held| held == VERDICT_INSTRUCTIONS.as_bytes()) {
        return Ok(());
    }
    let written = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| mirage_core::os::write_atomic(&path, VERDICT_INSTRUCTIONS.as_bytes()));
    written.map_err(|e| format!("can't write {}: {e}", path.display()))
}

/// What `codex exec --json` printed, as a reply: the last message the model wrote (`item.completed` with an
/// `agent_message`; an earlier one is commentary) and the turn's token counts (`turn.completed`). Codex counts
/// cached input inside its input tokens, where a reply here counts them apart, as the API client does. A turn
/// that failed says so in a `turn.failed` event. An `error` event alone is a notice (a dropped stream Codex
/// reconnected from says one and goes on), so it is the failure only when the turn never completed, as the
/// chat engine reads it.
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
        let env = self.environment_from(base, &session)?;
        let cmd = self.command(&ctx)?;
        if ctx.client_prompt == ClientPrompt::Replace {
            self.write_instructions(&ctx.system)?;
        }
        // The gateway serves this turn's web and logs into it until the turn ends, however it ends.
        let lease = self.setup.lend(&ctx, &session).map_err(error)?;

        let model = resolve(&ctx.model).map_or_else(|_| ctx.model.clone(), |(_, id)| id);
        let mut reader = EventReader::new(on_message, &model);
        let client = Run { name: PROGRAM, given: &self.setup.program, program: &codex, args: &cmd[1..], workdir: &self.setup.workdir, env: &env, prompt };
        let exit = harness::run(client, |event| {
            // What the gateway answered since the last event: a search's event comes after its answer.
            reader.answered(lease.take_searches());
            reader.feed(event);
        })
        .await
        .map_err(error)?;
        reader.finish();
        let mut meta = Map::new();
        harness::settle(&lease, &mut meta).await;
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
        Ok(Turn { messages: reader.messages, stop_reason: reader.stop_reason, meta: ids })
    }
}

/// `codex exec --json`'s events as Inspect messages.
///
/// Codex prints one event per line: `thread.started` (the session's id), `turn.started`,
/// `item.started` and `item.completed` for each thing the turn did, then `turn.completed` or
/// `turn.failed`. An item is the model's message (`agent_message`, in the `commentary` phase
/// before a tool call or as the `final_answer`), its `reasoning`, a `web_search` (one `web.run`
/// call), or another tool's use.
///
/// One model response becomes one assistant message, as on the API: reasoning and commentary are
/// gathered until the call they lead to completes, and go out with it; the call's result follows
/// as a tool message. A `web_search` event names what the call showed and never what it
/// returned, so its commands and text are the gateway's record of it ([`answered`](Self::answered)),
/// found by what the event says its call showed: the first reference id it lists, or that it
/// showed nothing. Only an event that doesn't say is paired by the order the calls were answered
/// in, and a call no record is found for reads as a failed one.
pub struct EventReader<'a> {
    on_message: OnMessage<'a>,
    pub messages: Vec<ChatMessage>,
    /// The session id Codex reported.
    pub session: Option<String>,
    /// The turn's stop reason, in Inspect's names.
    pub stop_reason: Option<String>,
    /// Set when the turn failed: Codex's message.
    pub error: Option<String>,
    /// The model the messages are from.
    model: String,
    /// The assistant message being gathered.
    pending: Vec<Content>,
    /// The searches the gateway answered that no event has claimed yet, oldest first.
    searches: VecDeque<CodexSearch>,
    /// The latest `error` event, which is the turn's failure only if the turn never completes:
    /// Codex also prints one for a stream it then retries.
    notice: Option<String>,
    /// The call ids given to the turn's calls so far.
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
    /// A reader handing each finished message to `on_message`, each the reply of `model`.
    pub fn new(on_message: OnMessage<'a>, model: &str) -> Self {
        EventReader {
            on_message,
            messages: Vec::new(),
            session: None,
            stop_reason: None,
            error: None,
            model: model.to_owned(),
            pending: Vec::new(),
            searches: VecDeque::new(),
            notice: None,
            ids: HashSet::new(),
        }
    }

    /// Takes the searches the gateway answered on this turn's web, in the order it answered
    /// them. The web is lent to the turn's own connection, which only its Codex is on.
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
                    self.pending.push(Content::Reasoning(ContentReasoning { reasoning: text.to_owned(), ..Default::default() }));
                }
            }
            Some("web_search") => self.search(item),
            // A notice of Codex's own (a warning), not something the model did.
            Some("error") | None => {}
            Some(other) => self.other(other, item),
        }
    }

    /// One `web.run` call: the model's call with its commands, then what it read.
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

    /// `id` as a call id no other call of the turn has. Codex names a search after the `exec`
    /// script that made it, and one script can make several; a transcript's calls and results
    /// are paired by id, so a second use of one gets a suffix (`-2`, `-3`), the first that
    /// leaves it an id no call has: one Codex gave may be one made up here for an earlier repeat.
    fn own(&mut self, id: String) -> String {
        let mut own = id.clone();
        let mut uses = 1;
        while !self.ids.insert(own.clone()) {
            uses += 1;
            own = format!("{id}-{uses}");
        }
        own
    }

    /// The gateway's record of the call a `web_search` event is about, if it kept one.
    ///
    /// An event's `results` say what its call showed, as the record does, and a reference id
    /// counts the conversation's calls, so it names one record:
    ///
    /// - The event lists ids: the record whose first id is the event's first, and no other. A
    ///   record is its own call's to name, however the events are ordered.
    /// - The event lists nothing: the oldest record that showed nothing (a failed open, a search
    ///   with no results), which no event can name, and whose commands could be the event's call
    ///   ([`could_be`]). A record that showed something is left for the event that lists it, and
    ///   one of another kind of call for its own event, so a call the gateway never answered
    ///   takes no other call's text.
    /// - The event doesn't say (no `results`, or entries without a `ref_id`: a Codex that prints
    ///   them another way): nothing tells whose a record is but the order the gateway answered
    ///   in, so the oldest.
    ///
    /// A call left without a record reads as one that failed before the web answered it.
    fn claim(&mut self, item: &Map<String, Value>) -> Option<CodexSearch> {
        let listed = item.get("results").and_then(Value::as_array);
        let found = match listed.map(|listed| listed.first().map(|first| first.get("ref_id").and_then(Value::as_str))) {
            Some(Some(Some(id))) => self.searches.iter().position(|search| search.results.first().is_some_and(|shown| shown.ref_id == id))?,
            Some(None) => self.searches.iter().position(|search| search.results.is_empty() && could_be(item, &search.commands))?,
            Some(Some(None)) | None => 0,
        };
        self.searches.remove(found)
    }

    /// The use of a tool the fixed setup couldn't remove (a patch, an MCP resource read, a note
    /// to the user), kept so the chat shows everything the model did: a call named for the
    /// item's type with what the event says of it, and what came of it.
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

    /// Hands on the message being gathered with `calls`, if either holds anything.
    fn flush(&mut self, calls: Vec<ToolCall>) {
        let content = std::mem::take(&mut self.pending);
        if content.is_empty() && calls.is_empty() {
            return;
        }
        let tool_calls = (!calls.is_empty()).then_some(calls);
        self.emit(ChatMessage::Assistant(AssistantMessage { id: Some(short_uuid()), content: MessageContent::Parts(content), tool_calls, model: Some(self.model.clone()), ..Default::default() }));
    }

    /// Ends the reading: hands on what is still gathered, and takes an `error` event as the
    /// turn's failure when the turn never said how it ended.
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
