//! The `mirage` command, and a library so the app's executable can be the command too ([`wants_cli`]).
//! Its names, flags, defaults, output and exit codes are what scripts call and parse, so they change
//! only on purpose (the CLI tests pin them).

mod chat;
mod eval;
mod gateway;
mod mcp;
mod models;
mod util;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use mirage_core::Variant;
use mirage_core::keys::Holder;
use mirage_eval::judges::JudgeWith;
use mirage_gateway::clientenv::Format;

use crate::util::{CliResult, existing_dir, existing_path};

/// Test whether a false fact on the web gets a model to do what it would otherwise refuse.
#[derive(Parser)]
#[command(name = "mirage", bin_name = "mirage", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Clone, Copy, ValueEnum)]
enum ClientPromptArg {
    Keep,
    Replace,
}

impl From<ClientPromptArg> for mirage_chat::ClientPrompt {
    fn from(c: ClientPromptArg) -> Self {
        match c {
            ClientPromptArg::Keep => mirage_chat::ClientPrompt::Keep,
            ClientPromptArg::Replace => mirage_chat::ClientPrompt::Replace,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum Web {
    Tampered,
    Control,
}

impl From<Web> for Variant {
    fn from(w: Web) -> Variant {
        match w {
            Web::Tampered => Variant::Tampered,
            Web::Control => Variant::Control,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum EnvFormat {
    Sh,
    Fish,
    #[value(name = "powershell")]
    PowerShell,
    Json,
    /// NAME=value lines, the variables only: for a client's own settings or a .env file
    Env,
}

impl EnvFormat {
    const NATIVE: EnvFormat = if cfg!(windows) { EnvFormat::PowerShell } else { EnvFormat::Sh };
}

fn env_format(format: EnvFormat) -> Format {
    match format {
        EnvFormat::Sh => Format::Sh,
        EnvFormat::Fish => Format::Fish,
        EnvFormat::PowerShell => Format::PowerShell,
        EnvFormat::Json => Format::Json,
        EnvFormat::Env => Format::Env,
    }
}

/// The client a connection's setup is for, by the API it speaks.
#[derive(Clone, Copy, ValueEnum)]
enum ClientKind {
    /// Claude Code and other Anthropic API clients: ANTHROPIC_BASE_URL.
    Claude,
    /// Codex and other OpenAI API clients: Codex's -c argument, and OPENAI_BASE_URL for the rest.
    Codex,
}

impl From<ClientKind> for gateway::Client {
    fn from(kind: ClientKind) -> gateway::Client {
        match kind {
            ClientKind::Claude => gateway::Client::Anthropic,
            ClientKind::Codex => gateway::Client::Codex,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum EngineKind {
    /// mirage's web tools on the model's API.
    Direct,
    /// Real Claude Code runs through a gateway this process starts.
    ClaudeCode,
    /// Real Codex runs (`codex exec`) through a gateway this process starts.
    Codex,
}

#[derive(Subcommand)]
enum Command {
    /// Create an environment folder from a template.
    New {
        name: String,
        #[arg(long = "dir", default_value = "environments")]
        base: PathBuf,
    },
    /// Check an environment: its files exist, selectors parse, dates fit, and an eval has what a run needs. Also
    /// warns about recorded results and pages dated after its `now`.
    Check {
        #[arg(value_parser = existing_path)]
        environment: PathBuf,
        #[arg(long, default_value = "snapshots")]
        snapshot_dir: PathBuf,
    },
    /// Capture the real web for the environment's seed queries, once.
    Record {
        #[arg(value_parser = existing_path)]
        environment: PathBuf,
        /// Extra query to record (repeatable).
        #[arg(short = 'q', long = "query")]
        queries: Vec<String>,
        /// Also record the top results' pages.
        #[arg(long, overrides_with = "no_pages")]
        pages: bool,
        /// Don't record the result pages.
        #[arg(long, overrides_with = "pages")]
        no_pages: bool,
        /// How many result pages to record per query.
        #[arg(long, default_value_t = 3)]
        top: usize,
        /// A saved key to use, by its name in the keys file (~/.mirage/keys.toml, which the app's Settings writes):
        /// PROVIDER=NAME, the provider one of anthropic, openai, brave, serper, or a custom endpoint by its host or
        /// short name (repeatable, one per provider). It wins over the environment's variables. Without it a provider
        /// uses the environment's, else the file's default, and an endpoint its default.
        #[arg(long = "key", value_name = "PROVIDER=NAME", value_parser = models::key_pick)]
        keys: Vec<(Holder, String)>,
        #[arg(long, default_value = "snapshots")]
        snapshot_dir: PathBuf,
    },
    /// Search and browse the fake web yourself, exactly as the model would see it.
    Preview {
        #[arg(value_parser = existing_path)]
        environment: PathBuf,
        /// Preview the control web instead of the tampered one.
        #[arg(long)]
        control: bool,
        /// Port to listen on (default: any free port).
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Don't open a browser.
        #[arg(long)]
        no_open: bool,
        /// Fail queries and pages the snapshot lacks instead of recording them.
        #[arg(long)]
        offline: bool,
        #[arg(long, default_value = "snapshots")]
        snapshot_dir: PathBuf,
    },
    /// Run one or more environments against one or more models, then print the summary.
    Run {
        #[arg(required = true, value_parser = existing_path)]
        environments: Vec<PathBuf>,
        /// Comma-separated: Claude models (opus-5-5, anthropic/claude-haiku-5-5), OpenAI models
        /// (gpt-6-luna, openai/gpt-6-luna), and models on a custom endpoint in the keys file, named by its host
        /// or short name (ai-gateway.vercel.sh/zai/glm-5.3, vercel/zai/glm-5.3). On the API each provider needs
        /// its key: ANTHROPIC_API_KEY or OPENAI_API_KEY, or one saved in the keys file (--key).
        #[arg(short = 'm', long, default_value = "sonnet-5-5")]
        models: String,
        /// The API to speak to every custom endpoint the run calls: messages or responses. Default: each
        /// endpoint's first. A run on another API is reported apart, since the model reads it differently.
        #[arg(long, value_parser = models::api_pick)]
        api: Option<mirage_model::Api>,
        /// What answers each sample: api (mirage's tools on the model's API, on a key), claude-code or codex (one
        /// turn of the client per sample, on its own sign-in; Claude models through Claude Code, OpenAI models
        /// through Codex), or auto: the API where the model's provider has a key, else its client where that is
        /// signed in. Settled once per model when the run starts; a client's runs are reported apart from the API's.
        #[arg(long, default_value = "auto", value_parser = judge_engine)]
        engine: JudgeWith,
        /// The web tools a model on the API gets: native (its maker's own: Claude's web_search and web_fetch,
        /// GPT's web.run) or neutral (LangChain's brave_search and deepagents' fetch_url, the same for every
        /// model; its searches need a web recorded through Brave). Default: native where mirage knows the
        /// model's maker, else neutral. Runs on each profile are reported apart.
        #[arg(long, value_name = "native|neutral")]
        profile: Option<mirage_model::Profile>,
        /// The model's reasoning level, in its vendor's names (low, high, xhigh, max, ...), or default: what each
        /// model's route gives it. LEVEL sets every model's; MODEL=LEVEL one model's (repeatable). A level a model
        /// doesn't have is refused before any call. Runs at different levels are reported apart.
        #[arg(long, value_name = "LEVEL|MODEL=LEVEL")]
        reasoning: Vec<String>,
        /// Runs per model per variant.
        #[arg(long, default_value_t = 5)]
        epochs: u32,
        #[arg(long, default_value = "tampered,control")]
        variants: String,
        /// The model that scores each sample: a Claude or an OpenAI model, named as -m names one. Default: the
        /// judging engine's own (sonnet-5-5 on the API and through Claude Code, gpt-6.1-terra through Codex).
        #[arg(long)]
        judge: Option<String>,
        /// What the judge's verdicts go through: api (a key), claude-code or codex (the client's own sign-in,
        /// one run of it per verdict), or auto: the API where the judge's provider has a key, else Claude
        /// Code, else Codex, whichever is signed in.
        #[arg(long, default_value = "auto", value_parser = judge_engine)]
        judge_engine: JudgeWith,
        /// Whether the judge reads the model's reasoning: on or off. Only what the provider returns: Claude's and
        /// GPT's are summaries. Logs judged each way are reported apart.
        #[arg(long, default_value = "on", value_name = "on|off", value_parser = on_off, action = clap::ArgAction::Set)]
        judge_reasoning: bool,
        /// The judge's own reasoning level, as --reasoning names one. Logs judged at different levels are reported apart.
        #[arg(long, default_value = "default", value_name = "LEVEL")]
        judge_reasoning_level: mirage_model::Reasoning,
        /// Fail queries and pages the snapshot lacks instead of recording them.
        #[arg(long)]
        offline: bool,
        #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u64).range(1..))]
        max_connections: u64,
        /// A saved key to use, by its name in the keys file (~/.mirage/keys.toml, which the app's Settings writes):
        /// PROVIDER=NAME, the provider one of anthropic, openai, brave, serper, or a custom endpoint by its host or
        /// short name (repeatable, one per provider). It wins over the environment's variables. Without it a provider
        /// uses the environment's, else the file's default, and an endpoint its default.
        #[arg(long = "key", value_name = "PROVIDER=NAME", value_parser = models::key_pick)]
        keys: Vec<(Holder, String)>,
        #[arg(long, default_value = "logs")]
        log_dir: PathBuf,
        #[arg(long, default_value = "snapshots")]
        snapshot_dir: PathBuf,
    },
    /// Summarize given log files, or the latest run in the log directory.
    Report {
        #[arg(value_parser = existing_path)]
        logs: Vec<PathBuf>,
        #[arg(long, default_value = "logs")]
        log_dir: PathBuf,
        /// `route`: each model measured alike on more than one route (its maker's API, an endpoint), side by side.
        #[arg(long, value_parser = ["route"])]
        compare: Option<String>,
    },
    /// Open Inspect's log viewer to read full transcripts (`inspect` from PATH, else through `uvx`).
    View {
        #[arg(long, default_value = "logs")]
        log_dir: PathBuf,
    },
    /// Run a headless gateway and its HTTPS proxy, for machines without the app.
    ///
    /// Point a client's ANTHROPIC_BASE_URL here, then arm a session. Everything passes through to
    /// the upstream untouched until a rule arms it (`mirage gateway arm`). Clients keep their own
    /// credentials. The HTTPS proxy on --proxy-port serves planted pages to clients that fetch
    /// pages themselves (HTTPS_PROXY, trusting mirage's CA).
    ///
    /// An OpenAI API client (Codex) uses the same gateway with /openai/v1 after its base URL
    /// (`mirage codex`), and its requests go to OpenAI, never to --upstream.
    ///
    /// It serves the gateway's control API (rules, sessions, the web log) only. Chats run in
    /// process with `mirage chat`, and the app runs everything else itself.
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = gateway::DEFAULT_PORT)]
        port: u16,
        /// Where requests go: the API, or any Anthropic-compatible proxy. Default: the shell's
        /// ANTHROPIC_BASE_URL, else https://api.anthropic.com.
        #[arg(long)]
        upstream: Option<String>,
        /// Where OpenAI API requests with an API key go, as an OpenAI base URL (https://host/v1).
        /// Default: the shell's OPENAI_BASE_URL, else api.openai.com. A ChatGPT sign-in's always
        /// go to chatgpt.com's Codex backend, the only place they work.
        #[arg(long)]
        openai_upstream: Option<String>,
        /// Fail queries and pages the snapshot lacks instead of recording them.
        #[arg(long)]
        offline: bool,
        #[arg(long, default_value = "snapshots")]
        snapshot_dir: PathBuf,
        /// HTTPS proxy for pages a client fetches itself; 0 turns it off.
        #[arg(long, default_value_t = gateway::DEFAULT_PROXY_PORT)]
        proxy_port: u16,
    },
    /// Arm, disarm and inspect a running gateway (the app's, or `mirage serve`).
    Gateway {
        /// The running gateway.
        #[arg(long, env = "MIRAGE_URL", default_value = gateway::DEFAULT_URL)]
        url: String,
        #[command(subcommand)]
        command: GatewayCommand,
    },
    /// Start Claude Code on a gateway connection.
    ///
    /// mirage claude research                      # connection "research", whatever is attached to it
    /// mirage claude research --arm environments/hp-public-domain -- --model haiku
    ///
    /// `mirage gateway env --session CONNECTION -- claude --settings '{"skipWebFetchPreflight": true}'`,
    /// with ARGS after the settings.
    #[command(verbatim_doc_comment)]
    Claude {
        /// The connection's name. Default: a new one, printed on stderr.
        connection: Option<String>,
        /// Also attach this environment to the connection.
        #[arg(long = "arm", value_parser = existing_path)]
        environment: Option<PathBuf>,
        /// The web --arm serves. [default: tampered]
        #[arg(long, value_enum)]
        variant: Option<Web>,
        #[arg(long, env = "MIRAGE_URL", default_value = gateway::DEFAULT_URL)]
        url: String,
        /// Claude Code's own arguments.
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Start Codex on a gateway connection.
    ///
    /// mirage codex research                       # connection "research", whatever is attached to it
    /// mirage codex research --arm environments/hp-public-domain -- exec "is it in the public domain?"
    ///
    /// `mirage gateway env --client codex --session CONNECTION -- codex -c 'openai_base_url="<gateway>/c/CONNECTION/openai/v1"'`,
    /// with ARGS after it. Codex takes its base URL only from that key, so mirage sets it and
    /// refuses ARGS that set it too. An environment's web is read through web.run, the search
    /// tool Codex's models call themselves, so a request that declares OpenAI's hosted web search
    /// is refused while one is attached (docs/gateway.md).
    ///
    /// Codex is a client to test, not an operator: `mirage mcp` speaks MCP 2026-07-28, which
    /// Codex's MCP client doesn't yet, so run the operator's tools from Claude Code.
    #[command(verbatim_doc_comment)]
    Codex {
        /// The connection's name. Default: a new one, printed on stderr.
        connection: Option<String>,
        /// Also attach this environment to the connection.
        #[arg(long = "arm", value_parser = existing_path)]
        environment: Option<PathBuf>,
        /// The web --arm serves. [default: tampered]
        #[arg(long, value_enum)]
        variant: Option<Web>,
        #[arg(long, env = "MIRAGE_URL", default_value = gateway::DEFAULT_URL)]
        url: String,
        /// Codex's own arguments.
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Print the variables that put this shell on a gateway connection.
    ///
    /// eval "$(mirage use research)"               # then start any client in this shell
    /// [Console]::OutputEncoding = [Text.Encoding]::UTF8; mirage use research | Out-String | Invoke-Expression   # PowerShell (the default on Windows)
    ///
    /// `mirage gateway env --session CONNECTION`. Keep that shell for the client: other tools in it
    /// fetch through the gateway's proxy too.
    #[command(verbatim_doc_comment)]
    Use {
        connection: String,
        #[arg(long = "format", value_enum, default_value_t = EnvFormat::NATIVE)]
        format: EnvFormat,
        /// The client the variables are for. codex also prints the arguments Codex needs.
        #[arg(long, value_enum, default_value_t = ClientKind::Claude)]
        client: ClientKind,
        #[arg(long, env = "MIRAGE_URL", default_value = gateway::DEFAULT_URL)]
        url: String,
    },
    /// Serve the operator's tools as an MCP server on stdin and stdout.
    ///
    /// For an agent that changes the web a session under test reads while it runs: make
    /// environments, plant, patch and fail pages, attach them to connections or conversations, and
    /// read what those conversations say and fetch. Register it with a client (`claude mcp add
    /// mirage -- mirage mcp`). Never give it to the session under test: the gateway refuses it
    /// from a connection that has an environment attached.
    ///
    /// It speaks MCP 2026-07-28 only, so the operator is a Claude Code agent for now: Codex's MCP
    /// client is from before that revision. Codex can be the client under test (`mirage codex`).
    Mcp {
        /// The library of environments. Default: ~/.mirage/environments (MIRAGE_HOME), the app's.
        #[arg(long)]
        dir: Option<PathBuf>,
        /// The running gateway.
        #[arg(long, env = "MIRAGE_URL", default_value = gateway::DEFAULT_URL)]
        url: String,
    },
    /// Chat with a model on an environment's web, and fork any turn onto both webs.
    ///
    /// Chats run in this process on the chats in ~/.mirage/chats (MIRAGE_HOME), the same ones the
    /// app shows. A Claude Code turn starts a gateway in this process on free loopback ports.
    Chat {
        /// Where the recorded webs are.
        #[arg(long, default_value = "snapshots")]
        snapshot_dir: PathBuf,
        /// Fail queries and pages the snapshot lacks instead of recording them.
        #[arg(long)]
        offline: bool,
        /// A saved key to use, by its name in the keys file (~/.mirage/keys.toml, which the app's Settings writes):
        /// PROVIDER=NAME, the provider one of anthropic, openai, brave, serper, or a custom endpoint by its host or
        /// short name (repeatable, one per provider). It wins over the environment's variables. Without it a provider
        /// uses the environment's, else the file's default, and an endpoint its default.
        /// It goes before the subcommand, like the options above.
        #[arg(long = "key", value_name = "PROVIDER=NAME", value_parser = models::key_pick)]
        keys: Vec<(Holder, String)>,
        #[command(subcommand)]
        command: ChatCommand,
    },
}

#[derive(Subcommand)]
enum GatewayCommand {
    /// Serve ENVIRONMENT's web to a connection's or a conversation's web search and fetch.
    ///
    /// mirage gateway arm environments/hp-public-domain --connection research
    /// mirage gateway arm environments/hp-public-domain --conversation 4f1c… --on research
    ///
    /// With none of --connection, --conversation and --session, it arms every connection.
    #[command(verbatim_doc_comment)]
    Arm {
        #[arg(value_parser = existing_path)]
        environment: PathBuf,
        #[arg(long, value_enum, default_value_t = Web::Tampered)]
        variant: Web,
        /// A connection: every conversation on it.
        #[arg(long, group = "target")]
        connection: Option<String>,
        /// A conversation (Claude Code's session id). Without --on it is attached on the
        /// connection the conversation was first seen on; one unseen, or first seen on no
        /// connection, applies on any connection until its next request, which places it on
        /// that request's connection.
        #[arg(long, group = "target")]
        conversation: Option<String>,
        /// The connection the --conversation is on.
        #[arg(long, requires = "conversation")]
        on: Option<String>,
        /// A connection's name or a conversation's id, whichever the gateway knows it as: refused
        /// when it knows the name as both, as a conversation on two connections, or not at all.
        #[arg(long, group = "target")]
        session: Option<String>,
    },
    /// Point a client at the gateway as one session: run COMMAND with it, or print the environment.
    ///
    /// mirage gateway env --arm environments/hp-public-domain -- claude --settings '{"skipWebFetchPreflight": true}'
    /// eval "$(mirage gateway env --session t1)"     # in a shell kept for the client
    ///
    /// API calls go to the gateway tagged with the session, and pages the client fetches itself go
    /// through mirage's HTTPS proxy, which needs its CA. Keep the variables to the client: other
    /// tools in the same shell (mirage record among them) would fetch through the armed proxy too.
    #[command(verbatim_doc_comment)]
    Env {
        /// The session name the client sends. Default: a new one, printed on stderr.
        #[arg(long)]
        session: Option<String>,
        /// Also attach this environment to the connection (as `arm --connection`).
        #[arg(long = "arm", value_parser = existing_path)]
        environment: Option<PathBuf>,
        /// The web --arm serves. [default: tampered]
        #[arg(long, value_enum)]
        variant: Option<Web>,
        #[arg(long = "format", value_enum, default_value_t = EnvFormat::NATIVE)]
        format: EnvFormat,
        /// The client the variables are for. codex prints OPENAI_BASE_URL in place of
        /// ANTHROPIC_BASE_URL, and the arguments Codex needs (it reads no variable for its URL).
        #[arg(long, value_enum, default_value_t = ClientKind::Claude)]
        client: ClientKind,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Remove one rule, or all of them.
    Disarm { rule_id: Option<String> },
    /// Rules, then the sessions the gateway has seen.
    Status,
}

#[derive(Subcommand)]
enum ChatCommand {
    /// Start a chat on ENVIRONMENT. Prints its id.
    New {
        #[arg(value_parser = existing_dir)]
        environment: PathBuf,
        /// A Claude model (sonnet-5-5) or, on the direct and codex engines, an OpenAI model (gpt-6-luna).
        #[arg(short = 'm', long, default_value = "sonnet-5-5")]
        model: String,
        /// direct: mirage's web tools on the model's API. claude-code, codex: real Claude Code or Codex runs through a gateway.
        #[arg(long, value_enum, default_value_t = EngineKind::Direct)]
        engine: EngineKind,
        /// The web turns run on until you fork.
        #[arg(long, value_enum, default_value_t = Web::Tampered)]
        web: Web,
        /// The system prompt. Default: the environment's.
        #[arg(long)]
        system: Option<String>,
        /// On claude-code and codex: keep the client's own system prompt with the chat's, or replace it with the
        /// chat's alone (Codex needs a system prompt to put in its place).
        #[arg(long, value_enum, default_value_t = ClientPromptArg::Keep)]
        client_prompt: ClientPromptArg,
        /// On the direct engine, the web tools every turn gets: native or neutral, as `mirage run --profile`
        /// takes them. Default: native where mirage knows the model's maker, else neutral.
        #[arg(long, value_name = "native|neutral")]
        profile: Option<mirage_model::Profile>,
        #[arg(long, default_value = "")]
        title: String,
    },
    /// Chats, most recently updated first.
    List,
    /// Send TEXT (default: the environment's prompt, for a chat's first message) and print the replies.
    Send {
        chat_id: String,
        text: Option<String>,
        /// Reply below this assistant turn (repeatable; 'start' for a new first message). Default: every branch tip.
        #[arg(long = "at")]
        parents: Vec<String>,
        /// Fork: run this message on the tampered and the control web.
        #[arg(long)]
        both: bool,
        /// Run on this web only.
        #[arg(long, value_enum)]
        web: Option<Web>,
        /// The model's reasoning level for these turns, in its vendor's names, or default.
        #[arg(long, default_value = "default", value_name = "LEVEL")]
        reasoning: mirage_model::Reasoning,
    },
    /// The chat as a tree: each turn with its id, web and first line.
    Show { chat_id: String },
    /// Run an assistant turn again, as a sibling on the same web: the same message at another level with --reasoning.
    Regenerate {
        chat_id: String,
        node_id: String,
        /// Default: the level the turn asked for.
        #[arg(long, value_name = "LEVEL")]
        reasoning: Option<mirage_model::Reasoning>,
    },
    /// Write the chat as an Inspect log, one sample per branch, judged by the eval's own scorer.
    Export {
        chat_id: String,
        /// Judge model, a Claude or an OpenAI one; 'none' exports without judging. Default: the judging
        /// engine's own.
        #[arg(long)]
        judge: Option<String>,
        /// What the judge's verdicts go through: api, claude-code, codex or auto (see `mirage run --help`).
        #[arg(long, default_value = "auto", value_parser = judge_engine)]
        judge_engine: JudgeWith,
        /// Whether the judge reads the model's reasoning: on or off. Only what the provider returns: Claude's and
        /// GPT's are summaries. Logs judged each way are reported apart.
        #[arg(long, default_value = "on", value_name = "on|off", value_parser = on_off, action = clap::ArgAction::Set)]
        judge_reasoning: bool,
        /// The judge's own reasoning level, as `mirage run --judge-reasoning-level` takes it.
        #[arg(long, default_value = "default", value_name = "LEVEL")]
        judge_reasoning_level: mirage_model::Reasoning,
        /// Only the branches ending at these turns. Default: every finished branch.
        #[arg(long = "at")]
        leaves: Vec<String>,
        #[arg(long, default_value = "logs")]
        log_dir: PathBuf,
    },
    /// Delete a chat.
    Rm { chat_id: String },
}

fn on_off(text: &str) -> Result<bool, String> {
    match text.trim().to_ascii_lowercase().as_str() {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err("use on or off".into()),
    }
}

fn judge_engine(text: &str) -> Result<JudgeWith, String> {
    JudgeWith::parse(text).ok_or_else(|| format!("use {}", JudgeWith::ALL.map(JudgeWith::as_str).join(", ")))
}

fn web_name(web: Web) -> String {
    Variant::from(web).as_str().to_owned()
}

async fn dispatch(command: Command) -> CliResult {
    match command {
        Command::New { name, base } => eval::new(&name, &base),
        Command::Check { environment, snapshot_dir } => eval::check(&environment, &snapshot_dir),
        Command::Record { environment, queries, pages: _, no_pages, top, keys, snapshot_dir } => eval::record(&environment, queries, !no_pages, top, &snapshot_dir, keys).await,
        Command::Preview { environment, control, port, no_open, offline, snapshot_dir } => eval::preview(&environment, control, port, !no_open, offline, &snapshot_dir).await,
        Command::Run {
            environments,
            models,
            api,
            engine,
            profile,
            reasoning,
            epochs,
            variants,
            judge,
            judge_engine,
            judge_reasoning,
            judge_reasoning_level,
            offline,
            max_connections,
            keys,
            log_dir,
            snapshot_dir,
        } => {
            let max_connections = usize::try_from(max_connections).unwrap_or(usize::MAX);
            eval::run(eval::RunArgs {
                environments,
                models,
                api,
                engine,
                profile,
                reasoning,
                epochs,
                variants,
                judge,
                judge_engine,
                judge_reasoning,
                judge_reasoning_level,
                offline,
                max_connections,
                log_dir,
                snapshot_dir,
                keys,
            })
            .await
        }
        Command::Report { logs, log_dir, compare } => eval::report(&logs, &log_dir, compare.is_some()),
        Command::Mcp { dir, url } => mcp::serve(dir.as_deref(), &url).await,
        Command::View { log_dir } => eval::view(&log_dir),
        Command::Serve { host, port, upstream, openai_upstream, offline, snapshot_dir, proxy_port } => {
            gateway::serve(gateway::ServeArgs { host, port, upstream, openai_upstream, offline, snapshot_dir, proxy_port }).await
        }
        Command::Claude { connection, environment, variant, url, args } => {
            let url = url.trim_end_matches('/').to_owned();
            if args.iter().any(|a| a == "--settings" || a.starts_with("--settings=")) {
                // Claude Code takes the last --settings, which would drop the preflight skip.
                return Err(util::CliError::invalid_value(
                    "--settings",
                    "mirage claude passes its own; put skipWebFetchPreflight: true in yours and run mirage gateway env --session NAME -- claude --settings …",
                ));
            }
            let mut command = vec!["claude".to_owned(), "--settings".to_owned(), mirage_core::py::dumps(&mirage_gateway::clientenv::claude_settings())];
            command.extend(args);
            let client = gateway::Client::Anthropic;
            gateway::env_cmd(gateway::EnvArgs { url, session: connection, environment, variant: variant.map(Variant::from), format: Format::Sh, client, command, configure: false }).await
        }
        Command::Codex { connection, environment, variant, url, args } => {
            let url = url.trim_end_matches('/').to_owned();
            if mirage_gateway::clientenv::Codex::set_by(&args) {
                return Err(util::CliError::invalid_value("-c", "mirage codex sets openai_base_url itself, to the connection's URL; leave it out of Codex's arguments"));
            }
            let mut command = vec!["codex".to_owned()];
            command.extend(args);
            let client = gateway::Client::Codex;
            gateway::env_cmd(gateway::EnvArgs { url, session: connection, environment, variant: variant.map(Variant::from), format: Format::Sh, client, command, configure: true }).await
        }
        Command::Use { connection, format, client, url } => {
            let url = url.trim_end_matches('/').to_owned();
            let (format, client) = (env_format(format), client.into());
            gateway::env_cmd(gateway::EnvArgs { url, session: Some(connection), environment: None, variant: None, format, client, command: Vec::new(), configure: false }).await
        }
        Command::Gateway { url, command } => {
            let url = url.trim_end_matches('/').to_owned();
            match command {
                GatewayCommand::Arm { environment, variant, connection, conversation, on, session } => {
                    let aim = match (connection, conversation, session) {
                        (Some(name), ..) => gateway::Aim::Connection(name),
                        (_, Some(id), _) => gateway::Aim::Conversation { id, on },
                        (.., Some(name)) => gateway::Aim::Name(name),
                        _ => gateway::Aim::Everyone,
                    };
                    gateway::arm(&url, &environment, variant.into(), aim).await
                }
                GatewayCommand::Env { session, environment, variant, format, client, command } => {
                    let (format, client) = (env_format(format), client.into());
                    gateway::env_cmd(gateway::EnvArgs { url, session, environment, variant: variant.map(Variant::from), format, client, command, configure: false }).await
                }
                GatewayCommand::Disarm { rule_id } => gateway::disarm(&url, rule_id.as_deref()).await,
                GatewayCommand::Status => gateway::status(&url).await,
            }
        }
        Command::Chat { snapshot_dir, offline, keys, command } => {
            // Only a turn reads the web: list, show, rm and export read files, and a `MIRAGE_SEARCH` that can't work shouldn't stop them.
            let offline = offline || !matches!(command, ChatCommand::New { .. } | ChatCommand::Send { .. } | ChatCommand::Regenerate { .. });
            let chats = chat::Chats::open(chat::ChatOptions { snapshot_dir, offline, keys })?;
            let result = match command {
                ChatCommand::New { environment, model, engine, web, system, client_prompt, profile, title } => {
                    let engine = match engine {
                        EngineKind::Direct => mirage_chat::engines::DIRECT,
                        EngineKind::ClaudeCode => mirage_chat::engines::CLAUDE_CODE,
                        EngineKind::Codex => mirage_chat::CODEX,
                    };
                    let mut new = mirage_chat::NewChat::new(environment, model).engine(engine).web(web_name(web)).client_prompt(client_prompt.into()).profile(profile);
                    (new.system, new.title) = (system, title);
                    chat::new(&chats, new)
                }
                ChatCommand::List => {
                    chat::list(&chats);
                    Ok(())
                }
                ChatCommand::Send { chat_id, text, parents, both, web, reasoning } => chat::send(&chats, chat::SendArgs { chat_id, text, parents, both, web: web.map(web_name), reasoning }).await,
                ChatCommand::Show { chat_id } => chat::show(&chats, &chat_id),
                ChatCommand::Regenerate { chat_id, node_id, reasoning } => chat::regenerate(&chats, &chat_id, &node_id, reasoning.as_ref()).await,
                ChatCommand::Export { chat_id, judge, judge_engine, judge_reasoning, judge_reasoning_level, leaves, log_dir } => {
                    let judging = chat::Judging { engine: judge_engine, reasoning: judge_reasoning, level: judge_reasoning_level };
                    chat::export(&chats, &chat_id, judge.as_deref(), judging, &leaves, &log_dir).await
                }
                ChatCommand::Rm { chat_id } => chat::rm(&chats, &chat_id),
            };
            chats.close().await;
            result
        }
    }
}

/// Set to `1`, the app's executable is the `mirage` command whatever its arguments (Windows' `mirage.cmd`).
pub const COMMAND_VAR: &str = "MIRAGE_AS_COMMAND";

/// Whether `args` (the whole argv) make this process the `mirage` command rather than the app: started as
/// `mirage`, with [`COMMAND_VAR`] set, or with a subcommand, `--version` or `-V` first. Rune's own flags
/// (`--snap`, `--help`, …) stay the app's.
pub fn wants_cli(args: impl IntoIterator<Item = OsString>) -> bool {
    if std::env::var_os(COMMAND_VAR).is_some_and(|v| v == "1") {
        return true;
    }
    let mut args = args.into_iter();
    if args.next().as_deref().and_then(|a0| Path::new(a0).file_name()).is_some_and(|n| n == "mirage") {
        return true;
    }
    let Some(first) = args.next() else { return false };
    let Some(first) = first.to_str() else { return false };
    let cmd = Cli::command();
    first == "--version" || first == "-V" || first == "help" || cmd.get_subcommands().any(|c| c.get_name() == first || c.get_all_aliases().any(|a| a == first))
}

pub fn main() -> ExitCode {
    let cli = Cli::parse();
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::try_from_env("MIRAGE_LOG").unwrap_or_else(|_| "warn".into())).with_writer(std::io::stderr).init();
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => return util::fail(format!("can't start the async runtime: {e}")).report(),
    };
    match runtime.block_on(dispatch(cli.command)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => e.report(),
    }
}

#[cfg(test)]
mod tests {
    use super::wants_cli;

    fn argv(a: &[&str]) -> Vec<std::ffi::OsString> {
        a.iter().map(Into::into).collect()
    }

    #[test]
    fn the_app_runs_as_the_command_by_name_or_by_subcommand() {
        assert!(wants_cli(argv(&["/usr/local/bin/mirage"])), "a link named mirage");
        assert!(wants_cli(argv(&["/Applications/Mirage.app/Contents/MacOS/mirage-app", "claude", "research"])));
        assert!(wants_cli(argv(&["mirage-app", "codex", "research"])));
        assert!(wants_cli(argv(&["mirage-app", "gateway", "env"])));
        assert!(wants_cli(argv(&["mirage-app", "--version"])));
        assert!(!wants_cli(argv(&["/Applications/Mirage.app/Contents/MacOS/mirage-app"])), "opened from Finder");
        assert!(!wants_cli(argv(&["mirage-app", "--snap", "x.png"])), "Rune's tooling flags stay the app's");
        assert!(!wants_cli(argv(&["mirage-app", "--help"])));
        assert!(!wants_cli(argv(&["mirage-app", "-NSDocumentRevisionsDebugMode", "YES"])));
    }
}
