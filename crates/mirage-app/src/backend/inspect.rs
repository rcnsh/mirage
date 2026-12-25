//! Inspect View on the log folder, started as `mirage view` starts it: one instance, reused
//! while the folder stays the same, stopped when the app quits.

use std::collections::HashMap;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use mirage_core::os;
use tokio::process::Child;

/// Its lock is held only to start, check or stop the child, never while it waits for the viewer
/// to listen, so quitting doesn't wait on a slow first start.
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
    /// Ends the viewer, and what `uvx` started for it, when this is dropped.
    _group: os::Group,
    log_dir: PathBuf,
    port: u16,
    ready: bool,
}

impl Running {
    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

pub fn command(log_dir: &Path, port: u16, env: &HashMap<String, String>) -> Result<Vec<String>, String> {
    let Some(view) = mirage_eval::view_command(log_dir, os::path_in(env)) else {
        return Err("neither `inspect` nor `uvx` is on your shell's PATH: install Inspect (`pip install inspect-ai`) or uv to read transcripts".into());
    };
    let mut cmd = view.argv;
    cmd.extend(["--host", "127.0.0.1", "--port", &port.to_string()].map(str::to_owned));
    Ok(cmd)
}

impl InspectView {
    /// Call it in the engine's runtime, which reaps the viewer.
    pub fn open(&self, log_dir: &Path, env: &HashMap<String, String>) -> Result<String, String> {
        let (port, pid) = {
            let mut slot = self.lock();
            if slot.closed {
                return Err("Mirage is quitting".into());
            }
            let reuse = slot.running.as_mut().is_some_and(|r| r.log_dir == log_dir && matches!(r.child.try_wait(), Ok(None)));
            if !reuse {
                slot.running = None;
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
                slot.running = None;
                return Err("Inspect View didn't start listening within two minutes".into());
            }
            drop(slot);
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// Also refuses to start another: the app is quitting.
    pub fn shutdown(&self) {
        let mut slot = self.lock();
        slot.closed = true;
        slot.running = None;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn spawn(log_dir: &Path, env: &HashMap<String, String>) -> Result<Running, String> {
    std::fs::create_dir_all(log_dir).map_err(|e| format!("{}: {e}", log_dir.display()))?;
    let port = free_port()?;
    let cmd = command(log_dir, port, env)?;
    let mut command = os::command(&cmd[0]);
    command.args(&cmd[1..]).env_clear().envs(env).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let (child, group) = os::spawn_group(command).map_err(|e| format!("can't run {}: {e}", cmd[0]))?;
    Ok(Running { child, _group: group, log_dir: log_dir.to_path_buf(), port, ready: false })
}

pub fn free_port() -> Result<u16, String> {
    std::net::TcpListener::bind("127.0.0.1:0").and_then(|l| l.local_addr()).map(|a| a.port()).map_err(|e| format!("no free port: {e}"))
}

// Both fakes are shell scripts.
#[cfg(all(test, unix))]
mod tests {
    use mirage_core::testing::vars;

    use super::*;

    fn fake_inspect(bin: &Path, script: &str) {
        mirage_core::testing::executable(&bin.join("inspect"), &format!("#!/bin/sh\n{script}\n"));
    }

    #[test]
    fn the_viewers_command_ends_with_its_host_and_port() {
        let dir = tempfile::tempdir().unwrap();
        let env = vars(&[("PATH", dir.path().to_str().unwrap())]);
        assert!(command(Path::new("/logs"), 1, &env).is_err());
        fake_inspect(dir.path(), "");
        let cmd = command(Path::new("/logs"), 7, &env).unwrap();
        assert!(cmd[0].ends_with("/inspect"));
        assert_eq!(cmd[1..], ["view", "--log-dir", "/logs", "--host", "127.0.0.1", "--port", "7"]);
    }

    #[test]
    fn quitting_stops_a_viewer_still_starting_and_what_it_started_without_waiting_for_it() {
        let dir = tempfile::tempdir().unwrap();
        // As `uvx` runs Inspect, in a child of its own. Either writes `late` unless it is ended first.
        let (started, late) = (dir.path().join("started"), dir.path().join("late"));
        fake_inspect(dir.path(), &format!("(/bin/sleep 2; : > '{0}') &\n: > '{1}'\nwait; /bin/sleep 1; : > '{0}'", late.display(), started.display()));
        let env = vars(&[("PATH", dir.path().to_str().unwrap())]);
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let view = std::sync::Arc::new(InspectView::default());
        let logs = dir.path().join("logs");
        let opening = std::thread::spawn({
            let (view, rt) = (view.clone(), runtime.handle().clone());
            move || {
                let _enter = rt.enter();
                view.open(&logs, &env)
            }
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        while !started.exists() {
            assert!(Instant::now() < deadline, "the viewer never started");
            std::thread::sleep(Duration::from_millis(5));
        }
        let start = Instant::now();
        view.shutdown();
        assert!(start.elapsed() < Duration::from_secs(2), "shutdown took {:?}", start.elapsed());
        assert!(opening.join().unwrap().unwrap_err().contains("stopped before it listened"));
        assert!(view.open(dir.path(), &HashMap::new()).unwrap_err().contains("quitting"));
        std::thread::sleep(Duration::from_millis(3500));
        assert!(!late.exists(), "the viewer or what it started ran on");
    }
}
