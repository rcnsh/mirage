//! The environment the person's shell has. A Mac app opened from Finder, the Dock or a login
//! item starts with almost no environment, and a Linux app opened from a desktop launcher misses
//! what the shell's startup files add, but the shell's matters here: `ANTHROPIC_BASE_URL` and its
//! credentials decide the default upstream and how models are called, and `PATH` is where
//! `claude`, `inspect` and `uvx` live. So the app asks the login shell once at start. Windows has
//! no login shell to ask: an app there starts with the user's whole environment already.
//!
//! Other tools' settings come from the login shell alone, however the app was opened: the
//! providers' (`ANTHROPIC_*`, `OPENAI_*`) and the clients' (`CLAUDE_*`, `CODEX_*`) ([`merge`]).
//! Opened from a terminal or by a coding agent, the app would otherwise run on that shell's
//! upstream, credentials and Claude Code home, and hand an agent's own session variables to every
//! client it starts. They are dropped from the launch's environment at once ([`launch_env`]), so
//! nothing uses them in the seconds before the shell answers, or if it never does. The login shell
//! is asked from a clean environment, as Finder would start it ([`clean_env`]): launchd's
//! environment on macOS (`launchctl setenv` included), the desktop session's on Linux, so nothing
//! of the launch's comes back as the shell's. Mirage's own variables (`MIRAGE_*`) still come from
//! whoever started the app, so a test or a second home can be chosen at launch.

use std::collections::HashMap;
use std::io::Read;
use std::process::Stdio;
use std::time::{Duration, Instant};

const MARKER: &str = "__MIRAGE_SHELL_ENV__";

/// The login shell's environment (`$SHELL -ilc env`), or None when it can't be read within
/// `timeout`. Its startup files run, so anything they print before the marker is skipped. It
/// starts from what Finder gives an app ([`CLEAN`]), never this process's environment.
pub fn login_shell_env(timeout: Duration) -> Option<HashMap<String, String>> {
    if cfg!(windows) {
        return None;
    }
    let fallback = if cfg!(target_os = "macos") { "/bin/zsh" } else { "/bin/sh" };
    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| fallback.into());
    shell_env(&shell, timeout)
}

/// What the login shell starts with from this process: who the user is and where their files
/// are, and, on Linux, what reaches their desktop session (its bus, for `secret-tool` and the
/// keyring; the display; the SSH agent). Never another tool's setting ([`other_tools`]).
const CLEAN: [&str; 10] = ["HOME", "USER", "LOGNAME", "SHELL", "TMPDIR", "SSH_AUTH_SOCK", "XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS", "DISPLAY", "WAYLAND_DISPLAY"];

/// The `PATH` the login shell starts with, as an app opened from the desktop gets one; its
/// startup files add the rest.
const CLEAN_PATH: &str = if cfg!(target_os = "macos") { "/usr/bin:/bin:/usr/sbin:/sbin" } else { "/usr/local/bin:/usr/bin:/bin" };

/// The environment the login shell starts with: on macOS launchd's for the user's session (what
/// Finder gives every app, `launchctl setenv` included), then [`CLEAN`]'s from this process, and
/// [`CLEAN_PATH`].
fn clean_env() -> HashMap<String, String> {
    let mut env = if cfg!(target_os = "macos") { launchd_env().unwrap_or_default() } else { HashMap::new() };
    for name in CLEAN {
        if let Ok(value) = std::env::var(name) {
            env.insert(name.to_owned(), value);
        }
    }
    env.insert("PATH".into(), CLEAN_PATH.into());
    env
}

/// launchd's environment for this user's GUI session, which every app Finder opens starts with.
fn launchd_env() -> Option<HashMap<String, String>> {
    let uid = mirage_core::os::command("/usr/bin/id").arg("-u").output().ok()?;
    let uid = String::from_utf8_lossy(&uid.stdout).trim().to_owned();
    let out = mirage_core::os::command("/bin/launchctl").args(["print", &format!("gui/{uid}")]).stderr(Stdio::null()).output().ok()?;
    Some(launchd_block(&String::from_utf8_lossy(&out.stdout)))
}

/// The variables in `launchctl print`'s first `environment = { … }` block, one `NAME => value` a line.
fn launchd_block(printed: &str) -> HashMap<String, String> {
    let mut lines = printed.lines().skip_while(|line| line.trim() != "environment = {").skip(1);
    let mut env = HashMap::new();
    for line in lines.by_ref() {
        let line = line.trim();
        if line == "}" {
            break;
        }
        if let Some((name, value)) = line.split_once(" => ") {
            env.insert(name.trim().to_owned(), value.to_owned());
        }
    }
    env
}

fn shell_env(shell: &str, timeout: Duration) -> Option<HashMap<String, String>> {
    let deadline = Instant::now() + timeout;
    let mut command = mirage_core::os::command(shell);
    command.env_clear().envs(clean_env());
    let mut child = command.args(["-ilc", &format!("printf '\\n{MARKER}\\n'; /usr/bin/env -0")]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    // Chunks as they come: a background job the startup files leave running keeps the pipe open
    // after the shell exits, so the end of the output can't wait for EOF.
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        while let Ok(n @ 1..) = stdout.read(&mut buf) {
            if tx.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut out = Vec::new();
    loop {
        while let Ok(chunk) = rx.try_recv() {
            out.extend(chunk);
        }
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    // The shell has exited, so its output is in the pipe: read until EOF, or until the pipe goes
    // quiet when something else still holds it.
    loop {
        let quiet = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(200));
        match rx.recv_timeout(quiet) {
            Ok(chunk) => out.extend(chunk),
            Err(_) => break,
        }
    }
    parse(&String::from_utf8_lossy(&out))
}

/// The variables after the marker, NUL-separated.
fn parse(out: &str) -> Option<HashMap<String, String>> {
    let (_, vars) = out.split_once(&format!("\n{MARKER}\n"))?;
    let map: HashMap<String, String> = vars.split('\0').filter_map(|kv| kv.split_once('=')).filter(|(k, _)| !k.is_empty() && !k.contains('\n')).map(|(k, v)| (k.to_owned(), v.to_owned())).collect();
    (!map.is_empty()).then_some(map)
}

/// Other tools' variables: the providers' and the clients'. Where a login shell is read, these
/// are the shell's alone ([`launch_env`], [`merge`]).
const OTHER_TOOLS: [&str; 4] = ["ANTHROPIC_", "OPENAI_", "CLAUDE_", "CODEX_"];

/// Whether `name` is another tool's setting, which only the login shell gives: one of
/// [`OTHER_TOOLS`]'s, or `CLAUDECODE`, which Claude Code sets in its own shells and which makes a
/// `claude` started under it refuse to run as a nested session.
pub fn other_tools(name: &str) -> bool {
    name == "CLAUDECODE" || OTHER_TOOLS.iter().any(|prefix| name.starts_with(prefix))
}

/// The environment the app was started with, less other tools' variables where a login shell is
/// read, since those come from it alone ([`merge`]). On Windows, which has no login shell, the
/// app's environment is the user's whole one and stays as it is.
pub fn launch_env(mut process: HashMap<String, String>) -> HashMap<String, String> {
    if !cfg!(windows) {
        process.retain(|name, _| !other_tools(name));
    }
    process
}

/// The process's environment with what the shell adds. Other tools' variables ([`other_tools`])
/// are the shell's alone: the process's are dropped, whether the shell has the variable or not.
/// Any other variable the process lacks comes from the shell, and one it has wins, so `MIRAGE_*`
/// set by whoever started the app still applies. `PATH` is the shell's followed by any process
/// entries it lacks. With no shell read (Windows, or a shell that didn't answer), the process's
/// environment is all there is, and stays as it is.
pub fn merge(process: HashMap<String, String>, shell: Option<HashMap<String, String>>) -> HashMap<String, String> {
    let Some(shell) = shell else { return process };
    let mut env = process;
    env.retain(|name, _| !other_tools(name));
    let path = match (shell.get("PATH"), env.get("PATH")) {
        (Some(sp), Some(pp)) => {
            let mut parts: Vec<std::path::PathBuf> = std::env::split_paths(sp).filter(|p| !p.as_os_str().is_empty()).collect();
            for p in std::env::split_paths(pp).filter(|p| !p.as_os_str().is_empty()) {
                if !parts.contains(&p) {
                    parts.push(p);
                }
            }
            std::env::join_paths(parts).ok().map(|p| p.to_string_lossy().into_owned())
        }
        (Some(sp), None) => Some(sp.clone()),
        _ => None,
    };
    for (k, v) in shell {
        env.entry(k).or_insert(v);
    }
    if let Some(path) = path {
        env.insert("PATH".into(), path);
    }
    env
}

/// Whether `program` is on `env`'s `PATH` (or is a runnable path), and where.
pub fn which(program: &str, env: &HashMap<String, String>) -> Option<std::path::PathBuf> {
    mirage_core::os::which(program, mirage_core::os::path_in(env))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    #[test]
    #[cfg(unix)]
    fn a_background_job_holding_the_pipe_doesnt_hold_up_the_read() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let shell = dir.path().join("shell");
        std::fs::write(&shell, "#!/bin/sh\nsleep 5 &\nexec /bin/sh -c \"$2\"\n").unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        let start = Instant::now();
        let env = shell_env(shell.to_str().unwrap(), Duration::from_secs(3)).expect("read the environment");
        assert!(start.elapsed() < Duration::from_secs(2), "took {:?}", start.elapsed());
        assert!(env.contains_key("PATH"));
    }

    #[test]
    fn noise_before_the_marker_is_skipped() {
        let out = format!("Welcome!\n\n{MARKER}\nA=1\0B=two=2\0\0");
        let env = parse(&out).unwrap();
        assert_eq!(env.get("A").map(String::as_str), Some("1"));
        assert_eq!(env.get("B").map(String::as_str), Some("two=2"));
        assert!(parse("no marker").is_none());
    }

    /// Opened by an agent or from a terminal, the app gets that shell's provider and client
    /// variables; the login shell's are what it runs on, and a launch-only one is dropped.
    #[test]
    #[cfg(unix)]
    fn other_tools_settings_are_the_login_shells_alone() {
        let process = map(&[
            ("ANTHROPIC_BASE_URL", "http://127.0.0.1:8317"),
            ("ANTHROPIC_API_KEY", "launch"),
            ("CLAUDE_CONFIG_DIR", "/agent/.claude"),
            ("CLAUDE_CODE_SESSION_ID", "agent-session"),
            ("CODEX_HOME", "/agent/.codex"),
            ("OPENAI_BASE_URL", "http://router/v1"),
            ("MIRAGE_HOME", "/tmp/m"),
            ("LANG", "en_GB.UTF-8"),
        ]);
        let shell = map(&[("ANTHROPIC_API_KEY", "shell"), ("CODEX_HOME", "/me/.codex"), ("MIRAGE_HOME", "/elsewhere")]);
        let mut process = process;
        process.insert("CLAUDECODE".into(), "1".into());
        let env = merge(process.clone(), Some(shell));
        assert_eq!(env.get("ANTHROPIC_API_KEY").map(String::as_str), Some("shell"));
        assert_eq!(env.get("CODEX_HOME").map(String::as_str), Some("/me/.codex"));
        for gone in ["ANTHROPIC_BASE_URL", "CLAUDE_CONFIG_DIR", "CLAUDE_CODE_SESSION_ID", "OPENAI_BASE_URL", "CLAUDECODE"] {
            assert!(!env.contains_key(gone), "{gone} came from the launch alone");
        }
        assert_eq!((env["MIRAGE_HOME"].as_str(), env["LANG"].as_str()), ("/tmp/m", "en_GB.UTF-8"), "mirage's own and the rest still from the launch");
        // No shell read: the launch's environment is all there is.
        assert_eq!(merge(process.clone(), None), process);
        // The launch's other-tool variables are gone before any shell answers, or if none does.
        let launch = launch_env(process);
        assert!(launch.keys().all(|name| !other_tools(name)), "{launch:?}");
        assert_eq!((launch["MIRAGE_HOME"].as_str(), launch["LANG"].as_str()), ("/tmp/m", "en_GB.UTF-8"));
    }

    /// launchd's environment is what Finder gives an app, `launchctl setenv` included.
    #[test]
    fn launchds_environment_block_is_read() {
        let printed = "gui/501 = {\n\ttype = login\n\tenvironment = {\n\t\tSSH_AUTH_SOCK => /var/run/x/Listeners\n\t\tANTHROPIC_API_KEY => sk-ant-set\n\t}\n\n\tservices = {\n\t\tenvironment = {\n\t\t\tNOT => this\n\t\t}\n\t}\n}\n";
        let env = launchd_block(printed);
        assert_eq!(env.len(), 2, "{env:?}");
        assert_eq!(env["ANTHROPIC_API_KEY"], "sk-ant-set", "a key set for GUI apps reaches the login shell, and through it the app");
        assert_eq!(env["SSH_AUTH_SOCK"], "/var/run/x/Listeners");
    }

    /// The login shell is asked from what Finder would give it, so a launch's variables never
    /// come back as the shell's.
    #[test]
    #[cfg(unix)]
    fn the_login_shell_starts_clean() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let shell = dir.path().join("shell");
        std::fs::write(&shell, "#!/bin/sh\nexec /bin/sh -c \"$2\"\n").unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env = shell_env(shell.to_str().unwrap(), Duration::from_secs(5)).expect("read the environment");
        let launchd = if cfg!(target_os = "macos") { launchd_env().unwrap_or_default() } else { HashMap::new() };
        let names: Vec<&str> = env.keys().map(String::as_str).filter(|name| !CLEAN.contains(name) && *name != "PATH" && !launchd.contains_key(*name)).collect();
        // `sh` adds a few of its own (PWD, SHLVL, `_`); nothing else from this process comes through.
        assert!(names.iter().all(|name| ["PWD", "SHLVL", "_", "OLDPWD"].contains(name)), "{names:?}");
        assert_eq!(env["PATH"], CLEAN_PATH);
    }

    #[test]
    #[cfg(unix)]
    fn the_process_wins_and_path_gets_the_shells_entries_first() {
        let process = map(&[("PATH", "/usr/bin:/bin"), ("MIRAGE_HOME", "/tmp/m")]);
        let shell = map(&[("PATH", "/opt/homebrew/bin:/usr/bin"), ("MIRAGE_HOME", "/elsewhere"), ("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")]);
        let env = merge(process, Some(shell));
        assert_eq!(env["PATH"], "/opt/homebrew/bin:/usr/bin:/bin");
        assert_eq!(env["MIRAGE_HOME"], "/tmp/m");
        assert_eq!(env["ANTHROPIC_BASE_URL"], "http://127.0.0.1:9");
    }
}
