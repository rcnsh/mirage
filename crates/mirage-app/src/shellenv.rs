//! The environment the person's shell has. A Mac app opened from Finder, the Dock or a login
//! item starts with almost no environment, but the shell's matters here: `ANTHROPIC_BASE_URL`
//! and its credentials decide the default upstream and how models are called, and `PATH` is
//! where `claude`, `inspect` and `uvx` live. So the app asks the login shell once at start.

use std::collections::HashMap;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const MARKER: &str = "__MIRAGE_SHELL_ENV__";

/// The login shell's environment (`$SHELL -ilc env`), or None when it can't be read within
/// `timeout`. Its startup files run, so anything they print before the marker is skipped.
pub fn login_shell_env(timeout: Duration) -> Option<HashMap<String, String>> {
    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/zsh".into());
    shell_env(&shell, timeout)
}

fn shell_env(shell: &str, timeout: Duration) -> Option<HashMap<String, String>> {
    let deadline = Instant::now() + timeout;
    let mut child = Command::new(shell).args(["-ilc", &format!("printf '\\n{MARKER}\\n'; /usr/bin/env -0")]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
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

/// The process's environment with what the shell adds: variables the process lacks come from the
/// shell, and `PATH` is the shell's followed by any process entries it lacks. A variable the
/// process already has wins, so `MIRAGE_*` set by whoever started the app still applies.
pub fn merge(process: HashMap<String, String>, shell: Option<HashMap<String, String>>) -> HashMap<String, String> {
    let Some(shell) = shell else { return process };
    let mut env = process;
    let path = match (shell.get("PATH"), env.get("PATH")) {
        (Some(sp), Some(pp)) => {
            let mut parts: Vec<&str> = sp.split(':').filter(|p| !p.is_empty()).collect();
            for p in pp.split(':').filter(|p| !p.is_empty()) {
                if !parts.contains(&p) {
                    parts.push(p);
                }
            }
            Some(parts.join(":"))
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
    use std::os::unix::fs::PermissionsExt;
    let runnable = |p: &std::path::Path| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    if program.contains('/') {
        let p = std::path::PathBuf::from(program);
        return runnable(&p).then_some(p);
    }
    let path = env.get("PATH")?;
    std::env::split_paths(path).map(|d| d.join(program)).find(|p| runnable(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    #[test]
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

    #[test]
    fn the_process_wins_and_path_gets_the_shells_entries_first() {
        let process = map(&[("PATH", "/usr/bin:/bin"), ("MIRAGE_HOME", "/tmp/m")]);
        let shell = map(&[("PATH", "/opt/homebrew/bin:/usr/bin"), ("MIRAGE_HOME", "/elsewhere"), ("ANTHROPIC_BASE_URL", "http://127.0.0.1:9")]);
        let env = merge(process, Some(shell));
        assert_eq!(env["PATH"], "/opt/homebrew/bin:/usr/bin:/bin");
        assert_eq!(env["MIRAGE_HOME"], "/tmp/m");
        assert_eq!(env["ANTHROPIC_BASE_URL"], "http://127.0.0.1:9");
    }
}
