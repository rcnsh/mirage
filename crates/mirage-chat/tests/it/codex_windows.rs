//! The Codex engine on Windows, where npm installs Codex as `codex.cmd`: the engine finds the
//! shim from its name without the extension and runs it by the path found, and the setup's
//! arguments, their quotes included, reach it through `cmd.exe`.
#![cfg(windows)]

use crate::common;

use std::collections::HashMap;
use std::sync::Arc;

use common::{recall, service};
use mirage_chat::{CodexEngine, NewChat, Status};
use mirage_gateway::{Gateway, GatewayConfig};

#[tokio::test]
async fn a_cmd_shim_is_run_with_the_setups_arguments() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("npm");
    std::fs::create_dir_all(&bin).unwrap();
    // `%~dp0` is the shim's own folder. `echo` prints a line as it is written, quotes and all.
    let shim = [
        "@echo off",
        r#"echo %* > "%~dp0args.txt""#,
        r#"echo {"type":"thread.started","thread_id":"S-WIN"}"#,
        r#"echo {"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":"From Codex.","phase":"final_answer"}}"#,
        r#"echo {"type":"turn.completed","usage":{}}"#,
        "",
    ];
    std::fs::write(bin.join("codex.cmd"), shim.join("\r\n")).unwrap();

    let mut config = GatewayConfig::new("t", dir.path().join("home"), dir.path().join("snap"));
    config.port = 0;
    config.proxy_port = None;
    let handle = Gateway::start(config).await.unwrap();
    // The process's own environment (Windows needs its system variables to start `cmd.exe` and
    // open a socket), with a Codex home that holds no instructions file.
    let mut env: HashMap<String, String> = std::env::vars().collect();
    env.insert("CODEX_HOME".into(), dir.path().join("codex-home").display().to_string());
    let engine = CodexEngine::new(handle.gateway(), handle.url(), dir.path().join("work"), dir.path().join("cas")).with_codex(bin.join("codex").display().to_string()).with_env(env);
    let svc = service(dir.path(), vec![("codex", Arc::new(engine))]);
    let environment = recall();
    let mut new = NewChat::new(environment.path(), "gpt-6-luna").engine("codex");
    new.system = Some("Answer briefly.".into());
    let chat = svc.create(new).await.unwrap();
    let reply = svc.send(&chat.id, &[None], "hi", None).unwrap()[1].clone();
    svc.wait(&chat.id).await.unwrap();
    let node = svc.chat(&chat.id).unwrap().nodes[&reply.id].clone();
    assert_eq!(node.status, Status::Done, "{:?}", node.error);
    assert_eq!(node.meta["codex_session"], "S-WIN");
    assert_eq!(common::texts(&svc.chat(&chat.id).unwrap(), &reply.id), ["From Codex."]);

    // Rust quotes the arguments for `cmd.exe` its own way; what matters is that they arrive, in order.
    let args = std::fs::read_to_string(bin.join("args.txt")).unwrap();
    let at = |part: &str| args.find(part).unwrap_or_else(|| panic!("no {part} in {args}"));
    assert!(args.starts_with("exec --json"), "{args}");
    assert!(at("--ignore-user-config") < at("shell_tool") && at("shell_tool") < at("sandbox_mode=") && at("sandbox_mode=") < at("openai_base_url="), "{args}");
    assert!(at("read-only") < at("openai_base_url=") && at("openai_base_url=") < at("developer_instructions=") && at("developer_instructions=") < at("Answer briefly."), "{args}");
    assert!(args.contains(&format!("/c/chat-{}-{}/openai/v1", chat.id, reply.id)), "{args}");
    assert!(args.trim_end().ends_with(" -"), "{args}");
}
