//! The `mirage` command on Windows: the `mirage.cmd` shim Settings installs runs the app's own
//! executable, and the shim's `MIRAGE_AS_COMMAND` makes it the command rather than the app.
//! Windows only, since the shim exists only there (macOS and Linux link to the executable).
#![cfg(windows)]

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

#[test]
fn the_installed_shim_runs_the_app_as_the_command() {
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("WindowsApps");
    let link = bin.join("mirage.cmd");
    let exe = Path::new(env!("CARGO_BIN_EXE_mirage-app"));
    let env = HashMap::from([("PATH".to_owned(), bin.display().to_string())]);
    mirage_app::cli_link::install(&link, exe, &env).unwrap();

    // With no arguments the executable is the app, unless the shim's variable says otherwise; the
    // command with no subcommand prints its usage and exits 2. Should the app open instead, the
    // test kills it rather than wait for CI's limit.
    let mut child = mirage_core::os::command(&link)
        .env("MIRAGE_HOME", root.path().join("home"))
        .env_remove(mirage_cli::COMMAND_VAR)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(60) {
            child.kill().unwrap();
            panic!("mirage.cmd opened the app instead of running the command");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("Usage: mirage"), "{stderr}");
}
