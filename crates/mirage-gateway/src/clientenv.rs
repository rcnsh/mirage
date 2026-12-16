//! The environment a client needs to use a running gateway: `mirage gateway env`.
//!
//! One set of variables serves Claude Code and most other clients: the Anthropic SDKs and
//! Claude Code read `ANTHROPIC_BASE_URL`, whose path names the connection ([`connection_url`]),
//! and HTTP clients in most languages honour `HTTPS_PROXY` and one of the CA variables.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use indexmap::{IndexMap, IndexSet};
use mirage_core::urls::urlsplit;
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const SESSION_HEADER: &str = "X-Mirage-Session";
/// The path prefix that names a connection: a client whose base URL is `<gateway>/c/<name>` is on
/// connection `name`, as if it sent [`SESSION_HEADER`]. A client that can only be given a base URL
/// needs nothing else for its API calls.
pub const CONNECTION_PREFIX: &str = "/c/";
/// What a client that launches Claude Code (an app's provider settings, the Agent SDK) sets: the
/// base URL, the proxy and the CA Node reads. The rest of [`client_env`] is spellings other tools
/// read and the CA variables for Python and curl. `NO_PROXY` isn't needed: Claude Code 2.x
/// reaches a loopback gateway with or without it (checked with a real `claude -p`).
pub const CLAUDE_CODE_VARIABLES: [&str; 3] = ["ANTHROPIC_BASE_URL", "HTTPS_PROXY", "NODE_EXTRA_CA_CERTS"];

/// The base URL that puts a client on connection `session`.
pub fn connection_url(gateway_url: &str, session: &str) -> String {
    format!("{}{CONNECTION_PREFIX}{session}", gateway_url.trim_end_matches('/'))
}

/// The connection a base URL names ([`connection_url`]), if it names one. Only a path that is
/// exactly `/c/<name>` (or with a trailing slash) counts: an HTTP client resolves `.` and `..`
/// segments before it sends, so `/c/x/../y` reaches the gateway as connection `y`.
pub fn connection_in_url(base_url: &str) -> Option<String> {
    let path = urlsplit(base_url.trim(), "").ok()?.path;
    let rest = path.strip_prefix(CONNECTION_PREFIX)?;
    let name = rest.strip_suffix('/').unwrap_or(rest);
    check_session(name).ok().map(str::to_owned)
}
/// Proxy usernames that name no session, for clients that need some username to send.
pub const ANONYMOUS_PROXY_USERS: [&str; 3] = ["", "mirage", "-"];
/// CA files a client may already trust, which the variables [`client_env`] sets would otherwise replace.
pub const CA_VARIABLES: [&str; 4] = ["SSL_CERT_FILE", "REQUESTS_CA_BUNDLE", "CURL_CA_BUNDLE", "NODE_EXTRA_CA_CERTS"];

/// Claude Code settings a gateway client needs (`claude --settings`). Claude Code checks each
/// fetched domain with Anthropic first unless told not to; the model never sees it.
pub fn claude_settings() -> Value {
    json!({"skipWebFetchPreflight": true})
}

/// A Claude Code home (`CLAUDE_CONFIG_DIR`) for clients that can't pass `--settings` themselves,
/// such as an app that launches Claude Code with its own: [`claude_settings`] in its
/// `settings.json`, and nothing else of the user's (hooks, plugins, memory). Its credentials come
/// from the client's variables. Lives in the mirage home.
pub fn claude_home(mirage_home: &Path) -> PathBuf {
    mirage_home.join("claude-home")
}

/// Make [`claude_home`] if it isn't there, and add [`claude_settings`] to a `settings.json` that
/// lacks them, keeping anything else in it.
pub fn ensure_claude_home(mirage_home: &Path) -> std::io::Result<PathBuf> {
    let home = claude_home(mirage_home);
    std::fs::create_dir_all(&home)?;
    let file = home.join("settings.json");
    let mut settings = match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str::<Value>(&text).map_err(std::io::Error::other)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e),
    };
    let Some(map) = settings.as_object_mut() else { return Err(std::io::Error::other(format!("{} isn't a JSON object", file.display()))) };
    let mut changed = !file.exists();
    for (k, v) in claude_settings().as_object().into_iter().flatten() {
        if map.get(k) != Some(v) {
            map.insert(k.clone(), v.clone());
            changed = true;
        }
    }
    if changed {
        let tmp = home.join(format!(".settings.json.{}", std::process::id()));
        std::fs::write(&tmp, serde_json::to_string_pretty(&settings).map_err(std::io::Error::other)? + "\n")?;
        std::fs::rename(&tmp, &file)?;
    }
    Ok(home)
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionError {
    #[error("a session name takes letters, digits and . _ ~ - only: {0:?}")]
    Characters(String),
    #[error("{0:?} means no session to the proxy; pick another name")]
    Anonymous(String),
    #[error("{0:?} is a path segment HTTP clients resolve away; pick another name")]
    Dots(String),
}

pub fn new_session() -> String {
    format!("mirage-{}", hex::encode(rand::random::<[u8; 3]>()))
}

/// A session name, if it reads the same in a header, a proxy URL's username and every shell's quotes.
pub fn check_session(session: &str) -> Result<&str, SessionError> {
    let ok = !session.is_empty() && session.bytes().all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b));
    if !ok {
        return Err(SessionError::Characters(session.into()));
    }
    if ANONYMOUS_PROXY_USERS.contains(&session) {
        return Err(SessionError::Anonymous(session.into()));
    }
    if session == "." || session == ".." {
        return Err(SessionError::Dots(session.into()));
    }
    Ok(session)
}

pub fn is_loopback(host: Option<&str>) -> bool {
    let Some(host) = host.filter(|h| !h.is_empty()) else { return false };
    let host = host.trim_end_matches('.').to_lowercase();
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn pem(path: Option<&Path>) -> String {
    // A variable pointing at nothing trusts nothing.
    path.and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default()
}

static CERT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)-----BEGIN CERTIFICATE-----.+?-----END CERTIFICATE-----").expect("valid regex"));

fn certs(pem: &str) -> Vec<String> {
    CERT.find_iter(pem).map(|m| m.as_str().to_string()).collect()
}

/// Each certificate once, first place kept: running `env` again in a shell it already set up
/// reads its own files back, and must come out with the same files, not longer ones.
fn join(certs: impl IntoIterator<Item = String>) -> String {
    let unique: IndexSet<String> = certs.into_iter().collect();
    unique.into_iter().collect::<Vec<_>>().join("\n") + "\n"
}

fn write_once(out_dir: &Path, kind: &str, text: &str) -> std::io::Result<PathBuf> {
    let digest = hex::encode(Sha256::digest(text.as_bytes()));
    let out = out_dir.join(format!("{kind}-{}.pem", &digest[..16]));
    if !out.exists() {
        std::fs::create_dir_all(out_dir)?;
        let tmp = out_dir.join(format!(".{kind}-{}.pem.{}.{}", &digest[..16], std::process::id(), hex::encode(rand::random::<[u8; 4]>())));
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &out)?;
    }
    Ok(out)
}

/// Two CA files for the client: a full bundle for Python and curl, and extra CAs for Node.
///
/// The bundle is `public_roots` (PEM text, such as [`public_roots`]), whatever CA files the client
/// already used (a private CA for an internal service stays trusted), and mirage's CA; Node's file
/// is its existing extras plus mirage's CA. Each file is named by its content, so clients of
/// different gateways (different CAs) never overwrite each other's, and a client starting up never
/// reads a half-written one. Returns `(bundle, node)`.
pub fn ca_files(ca_cert: &Path, public_roots: &str, out_dir: &Path, existing: &HashMap<String, String>) -> std::io::Result<(PathBuf, PathBuf)> {
    let mirage = certs(&pem(Some(ca_cert)));
    let var = |name: &str| pem(existing.get(name).filter(|v| !v.is_empty()).map(Path::new));
    let theirs: Vec<String> = CA_VARIABLES.iter().flat_map(|v| certs(&var(v))).collect();
    let bundle = join(certs(public_roots).into_iter().chain(theirs).chain(mirage.iter().cloned()));
    let node = join(certs(&var("NODE_EXTRA_CA_CERTS")).into_iter().chain(mirage));
    Ok((write_once(out_dir, "bundle", &bundle)?, write_once(out_dir, "node", &node)?))
}

/// The public roots a client's bundle starts from: Mozilla's root store (as `certifi` ships it), in PEM.
pub fn public_roots() -> String {
    let mut out = String::new();
    for cert in webpki_root_certs::TLS_SERVER_ROOT_CERTS {
        out.push_str("-----BEGIN CERTIFICATE-----\n");
        let b64 = B64.encode(cert.as_ref());
        for line in b64.as_bytes().chunks(64) {
            out.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
            out.push('\n');
        }
        out.push_str("-----END CERTIFICATE-----\n");
    }
    out
}

/// The other headers in `ANTHROPIC_CUSTOM_HEADERS`, without a session header a client set earlier.
fn without_session_header(existing: Option<&str>) -> Vec<String> {
    existing.unwrap_or_default().lines().filter(|line| !line.trim().is_empty() && !line.split(':').next().unwrap_or_default().trim().eq_ignore_ascii_case(SESSION_HEADER)).map(str::to_string).collect()
}

/// What a client already has set, which [`client_env`] keeps alongside its own.
#[derive(Debug, Clone, Default)]
pub struct Existing<'a> {
    /// The client's `ANTHROPIC_CUSTOM_HEADERS`.
    pub headers: Option<&'a str>,
    pub no_proxy: Option<&'a str>,
}

/// Variables that send a client's API calls to the gateway as `session` (named in the base URL's
/// path, [`connection_url`]), and its page fetches
/// through the proxy, in the order a shell should set them.
///
/// `proxy` is the proxy's URL (none: page fetches reach the real web). `ca_cert` and `bundle`
/// come from [`ca_files`]: what Node adds to its roots, and what Python and curl trust.
pub fn client_env(gateway_url: &str, session: &str, proxy: Option<&str>, ca_cert: Option<&str>, bundle: Option<&str>, existing: Existing<'_>) -> Result<IndexMap<String, String>, SessionError> {
    check_session(session)?;
    let mut env = IndexMap::new();
    env.insert("ANTHROPIC_BASE_URL".into(), connection_url(gateway_url, session));
    if let Some(headers) = existing.headers {
        // Kept for the client, less a session header from an earlier connection, which the
        // gateway would refuse next to a different one in the path.
        env.insert("ANTHROPIC_CUSTOM_HEADERS".into(), without_session_header(Some(headers)).join("\n"));
    }
    let Some(proxy) = proxy else { return Ok(env) };
    let u = urlsplit(proxy, "").unwrap_or_default();
    // The session rides in the proxy URL's username; some clients send credentials only with a password.
    let named = format!("{}://{session}:x@{}", u.scheme, u.netloc);
    let gateway_host = urlsplit(gateway_url, "").ok().and_then(|g| g.hostname()).unwrap_or_default();
    let mut hosts: Vec<String> = vec![gateway_host, "127.0.0.1".into(), "localhost".into(), "::1".into()];
    hosts.extend(existing.no_proxy.unwrap_or_default().split(',').map(|h| h.trim().to_string()));
    let excluded: IndexSet<String> = hosts.into_iter().filter(|h| !h.is_empty()).collect();
    let excluded = excluded.into_iter().collect::<Vec<_>>().join(",");
    // Both spellings: curl and Python's urllib prefer the lowercase ones when both are set.
    for name in ["https_proxy", "http_proxy"] {
        env.insert(name.to_uppercase(), named.clone());
        env.insert(name.into(), named.clone());
    }
    env.insert("NO_PROXY".into(), excluded.clone());
    env.insert("no_proxy".into(), excluded);
    if let Some(ca) = ca_cert {
        env.insert("NODE_EXTRA_CA_CERTS".into(), ca.into());
    }
    if let Some(bundle) = bundle {
        for name in ["SSL_CERT_FILE", "REQUESTS_CA_BUNDLE", "CURL_CA_BUNDLE"] {
            env.insert(name.into(), bundle.into());
        }
    }
    Ok(env)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// `export NAME='value'` lines for sh, bash and zsh.
    Sh,
    /// `set -gx NAME 'value'` lines for fish.
    Fish,
    /// `$env:NAME = 'value'` lines for PowerShell.
    PowerShell,
    /// `{"session", "env", "claude_settings"}`: only `env` holds variables.
    Json,
    /// `NAME=value` lines, unquoted, and nothing else: the variables alone, for a client's own
    /// settings (an app's provider settings, a `.env` file) that takes one variable per entry.
    Env,
}

/// Python's `shlex.quote`.
pub fn sh_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".into();
    }
    if value.bytes().all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b)) {
        return value.into();
    }
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

/// fish single quotes treat backslash and quote as escapes, unlike POSIX ones.
fn fish_quote(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// PowerShell's single quotes: nothing inside is special except the quote itself, doubled.
/// PowerShell also reads the typographic single quotes as quotes, so those are doubled too.
pub fn ps_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for c in value.chars() {
        if matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}') {
            out.push(c);
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// The shell a copied command is written for: PowerShell on Windows, a POSIX shell elsewhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Posix,
    PowerShell,
}

impl Shell {
    /// The shell a terminal on this platform runs.
    pub const fn native() -> Shell {
        if cfg!(windows) { Shell::PowerShell } else { Shell::Posix }
    }

    pub fn quote(self, value: &str) -> String {
        match self {
            Shell::Posix => sh_quote(value),
            Shell::PowerShell => ps_quote(value),
        }
    }

    /// `program` at the start of a command line: PowerShell runs a quoted path only after `&`.
    pub fn program(self, program: &str) -> String {
        match self {
            Shell::Posix => sh_quote(program),
            Shell::PowerShell if program.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)) => program.into(),
            Shell::PowerShell => format!("& {}", ps_quote(program)),
        }
    }

    /// Sets `name` for the command that follows (`NAME=value cmd`); PowerShell has no such
    /// prefix, so it sets the variable for the session (`$env:NAME = 'value'; cmd`).
    pub fn prefix(self, name: &str, value: &str) -> String {
        match self {
            Shell::Posix => format!("{name}={} ", sh_quote(value)),
            Shell::PowerShell => format!("$env:{name} = {}; ", ps_quote(value)),
        }
    }

    /// The line that loads what `command` prints into this shell.
    pub fn load(self, command: &str) -> String {
        match self {
            Shell::Posix => format!("eval \"$({command})\""),
            // PowerShell decodes a program's output in the console's code page (OEM, not UTF-8,
            // unless the system opts in), which would garble a path such as C:\Users\José.
            Shell::PowerShell => format!("[Console]::OutputEncoding = [Text.Encoding]::UTF8; {command} | Out-String | Invoke-Expression"),
        }
    }

    /// The `--format` of `mirage gateway env` this shell loads.
    pub fn format(self) -> Format {
        match self {
            Shell::Posix => Format::Sh,
            Shell::PowerShell => Format::PowerShell,
        }
    }
}

/// The variables as a shell script (with a hint on loading them and Claude Code's settings) or JSON.
pub fn render(env: &IndexMap<String, String>, format: Format, session: &str) -> String {
    let settings = mirage_core::py::dumps(&claude_settings());
    let mut lines: Vec<String> = match format {
        Format::Env => return env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("\n"),
        Format::Json => {
            let out = json!({"session": session, "env": env, "claude_settings": claude_settings()});
            return serde_json::to_string_pretty(&out).expect("JSON values serialize");
        }
        Format::Fish => {
            let mut lines: Vec<String> = env.iter().map(|(k, v)| format!("set -gx {k} {}", fish_quote(v))).collect();
            lines.push("# load with: mirage gateway env --format fish | source".into());
            lines
        }
        Format::Sh => {
            let mut lines: Vec<String> = env.iter().map(|(k, v)| format!("export {k}={}", sh_quote(v))).collect();
            lines.push("# load with: eval \"$(mirage gateway env)\"".into());
            lines
        }
        Format::PowerShell => {
            let mut lines: Vec<String> = env.iter().map(|(k, v)| format!("$env:{k} = {}", ps_quote(v))).collect();
            lines.push(format!("# load with: {}", Shell::PowerShell.load("mirage gateway env --format powershell")));
            lines.push(format!("# Claude Code: claude --settings {}", ps_quote(&settings)));
            return lines.join("\n");
        }
    };
    lines.push(format!("# Claude Code: claude --settings {}", sh_quote(&settings)));
    lines.join("\n")
}
