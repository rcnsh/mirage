//! Inspect View on the log folder, started the way `mirage view` does (`inspect` on `PATH`, else
//! `uvx --from inspect-ai inspect view`): one instance, reused while the folder stays the same,
//! stopped when the app quits.

use std::collections::HashMap;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::shellenv::which;

/// The viewer, if one runs. Its lock is held only to start, check or stop the child, never while
/// it waits for the viewer to listen, so quitting doesn't wait on a slow first start.
#[derive(Default)]
pub struct InspectView {
    slot: Mutex<Slot>,
}

#[derive(Default)]
struct Slot {
    running: Option<Running>,
    closed: bool,
}

struct Running {
    child: Child,
    log_dir: PathBuf,
    port: u16,
    ready: bool,
}

impl Running {
    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

/// The command line that runs Inspect View on `log_dir` at `port`, from what `env`'s `PATH` has.
pub fn command(log_dir: &Path, port: u16, env: &HashMap<String, String>) -> Result<Vec<String>, String> {
    let tail = ["view", "--log-dir", &log_dir.display().to_string(), "--host", "127.0.0.1", "--port", &port.to_string()].map(str::to_owned);
    let mut cmd = if let Some(inspect) = which("inspect", env) {
        vec![inspect.display().to_string()]
    } else if let Some(uvx) = which("uvx", env) {
        vec![uvx.display().to_string(), "--from".into(), "inspect-ai".into(), "inspect".into()]
    } else {
        return Err("neither `inspect` nor `uvx` is on your shell's PATH: install Inspect (`pip install inspect-ai`) or uv to read transcripts".into());
    };
    cmd.extend(tail);
    Ok(cmd)
}

impl InspectView {
    /// The viewer's address, starting it (and waiting until it answers) when needed.
    pub fn open(&self, log_dir: &Path, env: &HashMap<String, String>) -> Result<String, String> {
        let (port, pid) = {
            let mut slot = self.lock();
            if slot.closed {
                return Err("Mirage is quitting".into());
            }
            let reuse = slot.running.as_mut().is_some_and(|r| r.log_dir == log_dir && matches!(r.child.try_wait(), Ok(None)));
            if !reuse {
                if let Some(mut old) = slot.running.take() {
                    stop_group(&mut old.child);
                }
                slot.running = Some(spawn(log_dir, env)?);
            }
            let r = slot.running.as_ref().expect("just set");
            if r.ready {
                return Ok(r.url());
            }
            (r.port, r.child.id())
        };
        // The first `uvx` run downloads Inspect, which takes a while.
        let start = Instant::now();
        loop {
            let up = TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), Duration::from_millis(200)).is_ok();
            let mut slot = self.lock();
            let Some(r) = slot.running.as_mut().filter(|r| r.child.id() == pid) else {
                return Err("Inspect View was stopped before it listened".into());
            };
            if up {
                r.ready = true;
                return Ok(r.url());
            }
            if let Ok(Some(status)) = r.child.try_wait() {
                slot.running = None;
                return Err(format!("Inspect View stopped ({status}) before it listened; try `mirage view` in a terminal to see why"));
            }
            if start.elapsed() > Duration::from_secs(120) {
                if let Some(mut r) = slot.running.take() {
                    stop_group(&mut r.child);
                }
                return Err("Inspect View didn't start listening within two minutes".into());
            }
            drop(slot);
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// Stops the viewer, and refuses to start another (the app is quitting).
    pub fn shutdown(&self) {
        let mut slot = self.lock();
        slot.closed = true;
        if let Some(mut r) = slot.running.take() {
            stop_group(&mut r.child);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn spawn(log_dir: &Path, env: &HashMap<String, String>) -> Result<Running, String> {
    std::fs::create_dir_all(log_dir).map_err(|e| format!("{}: {e}", log_dir.display()))?;
    let port = free_port()?;
    let cmd = command(log_dir, port, env)?;
    let mut command = Command::new(&cmd[0]);
    command.args(&cmd[1..]).env_clear().envs(env).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // Its own process group, so stopping it also stops what `uvx` started. (On Windows
    // `taskkill /T` follows the tree instead.)
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let child = command.spawn().map_err(|e| format!("can't run {}: {e}", cmd[0]))?;
    Ok(Running { child, log_dir: log_dir.to_path_buf(), port, ready: false })
}

/// Ends the child and what it started: asks first (TERM to its process group; on Windows
/// `taskkill /T`, which asks the tree's windows to close), then forces it if it lingers.
fn stop_group(child: &mut Child) {
    let id = child.id().to_string();
    let signal = |force: bool| {
        #[cfg(unix)]
        let _ = Command::new("kill").args([if force { "-KILL" } else { "-TERM" }, "--", &format!("-{id}")]).status();
        #[cfg(windows)]
        {
            let mut taskkill = Command::new("taskkill");
            taskkill.arg("/T");
            if force {
                taskkill.arg("/F");
            }
            let _ = taskkill.args(["/PID", &id]).stdout(Stdio::null()).stderr(Stdio::null()).status();
        }
    };
    signal(false);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    signal(true);
    let _ = child.kill();
    let _ = child.wait();
}

pub fn free_port() -> Result<u16, String> {
    std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map(|a| a.port()).map_err(|e| format!("no free port: {e}"))
}

// Both fakes are shell scripts.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn inspect_on_path_wins_over_uvx() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path();
        let make = |name: &str| {
            use std::os::unix::fs::PermissionsExt;
            let p = bin.join(name);
            std::fs::write(&p, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let env: HashMap<String, String> = [("PATH".to_owned(), bin.display().to_string())].into();
        assert!(command(Path::new("/logs"), 1, &env).is_err());
        make("uvx");
        let cmd = command(Path::new("/logs"), 7, &env).unwrap();
        assert!(cmd[0].ends_with("/uvx") && cmd[1..4] == ["--from", "inspect-ai", "inspect"], "{cmd:?}");
        make("inspect");
        let cmd = command(Path::new("/logs"), 7, &env).unwrap();
        assert!(cmd[0].ends_with("/inspect"));
        assert_eq!(cmd[1..], ["view", "--log-dir", "/logs", "--host", "127.0.0.1", "--port", "7"]);
    }

    #[test]
    fn quitting_stops_a_viewer_still_starting_without_waiting_for_it() {
        let _turn = crate::backend::one_at_a_time();
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let inspect = dir.path().join("inspect");
        std::fs::write(&inspect, "#!/bin/sh\nexec /bin/sleep 30\n").unwrap();
        std::fs::set_permissions(&inspect, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env: HashMap<String, String> = [("PATH".to_owned(), dir.path().display().to_string())].into();
        let view = std::sync::Arc::new(InspectView::default());
        let logs = dir.path().join("logs");
        let opening = std::thread::spawn({
            let view = view.clone();
            move || view.open(&logs, &env)
        });
        std::thread::sleep(Duration::from_millis(500));
        let start = Instant::now();
        view.shutdown();
        assert!(start.elapsed() < Duration::from_secs(3), "shutdown took {:?}", start.elapsed());
        assert!(opening.join().unwrap().unwrap_err().contains("stopped before it listened"));
        assert!(view.open(dir.path(), &HashMap::new()).unwrap_err().contains("quitting"));
    }
}
