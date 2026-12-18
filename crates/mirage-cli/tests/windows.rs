//! `mirage claude` on Windows, which has no `exec`: Claude Code runs as a child found on `PATH`
//! (here npm's kind of `claude.cmd`), with the connection's variables, and its exit code is
//! `mirage`'s. Unix replaces the process instead, so this runs on Windows only.
#![cfg(windows)]

mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Response, Uri};
use common::{Workspace, run, serve};
use serde_json::json;

/// A control API whose gateway runs no HTTPS proxy, so no CA files are needed.
fn control() -> String {
    let app = Router::new().fallback(|uri: Uri| async move {
        let reply = if uri.path().ends_with("/status") { json!({"upstream": "u", "live": true, "proxy": null, "ca_cert": null, "rules": [], "sessions": 0}) } else { json!({}) };
        Response::builder().header("content-type", "application/json").body(Body::from(reply.to_string())).unwrap()
    });
    format!("http://127.0.0.1:{}", serve(app).port())
}

#[test]
fn mirage_claude_passes_on_claude_codes_exit_code() {
    let ws = Workspace::new();
    let url = control();
    let bin = ws.path().join("npm");
    std::fs::create_dir_all(&bin).unwrap();
    // `^|` is a literal `|` to echo; FAKE_EXIT reaches the child through mirage's environment.
    std::fs::write(bin.join("claude.cmd"), "@echo %ANTHROPIC_BASE_URL%^|%*\r\n@exit /b %FAKE_EXIT%\r\n").unwrap();
    let path = std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()))).unwrap();

    for code in [7, 0] {
        let out = run(ws.mirage().env("PATH", &path).env("MIRAGE_TOKEN", "t").env("FAKE_EXIT", code.to_string()).args(["claude", "c1", "--url", &url, "--", "-p", "hi"]));
        assert_eq!(out.code, code, "{}\n{}", out.stdout, out.stderr);
        let (base, args) = out.stdout.trim().split_once('|').unwrap_or_else(|| panic!("{}\n{}", out.stdout, out.stderr));
        assert_eq!(base, format!("{url}/c/c1"));
        // Rust quotes the arguments for cmd.exe its own way; what matters is that they arrive.
        assert!(args.contains("skipWebFetchPreflight") && args.contains("-p") && args.contains("hi"), "{args}");
    }
}

/// `mirage codex` is the same on Windows: Codex (here npm's kind of `codex.cmd`) runs as a child
/// with the connection's variables and its base URL as arguments, and its exit code is `mirage`'s.
#[test]
fn mirage_codex_passes_on_codexs_exit_code() {
    let ws = Workspace::new();
    let url = control();
    let bin = ws.path().join("npm");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("codex.cmd"), "@echo %MIRAGE_CONNECTION%^|%OPENAI_BASE_URL%^|%*\r\n@exit /b %FAKE_EXIT%\r\n").unwrap();
    let path = std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()))).unwrap();

    for code in [7, 0] {
        let out = run(ws.mirage().env("PATH", &path).env("MIRAGE_TOKEN", "t").env("FAKE_EXIT", code.to_string()).args(["codex", "c1", "--url", &url, "--", "exec", "hi"]));
        assert_eq!(out.code, code, "{}\n{}", out.stdout, out.stderr);
        let parts: Vec<&str> = out.stdout.trim().splitn(3, '|').collect();
        let [connection, base, args] = parts.as_slice() else { panic!("{}\n{}", out.stdout, out.stderr) };
        assert_eq!((*connection, *base), (format!("{url}/c/c1").as_str(), format!("{url}/c/c1/openai/v1").as_str()));
        // Rust quotes the arguments for cmd.exe its own way; what matters is that they arrive, the key first.
        let (key, rest) = (args.find("openai_base_url=").unwrap_or_else(|| panic!("{args}")), args.find("exec").unwrap_or_else(|| panic!("{args}")));
        assert!(args.starts_with("-c ") && key < rest && args.contains(&format!("{url}/c/c1/openai/v1")) && args.contains("hi"), "{args}");
    }
}
