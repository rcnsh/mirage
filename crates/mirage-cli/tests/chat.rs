//! `mirage chat …` as the built binary (the CLI parts of `test_chat.py` and `test_claude_code.py`):
//! chats run in the process on a temp `MIRAGE_HOME`, the direct engine against a fake API, the
//! Claude Code engine with a fake `claude` on `PATH`.

mod common;

use std::path::Path;

use common::{FakeApi, PLANTED, Ran, Workspace, book, run};
use serde_json::Value;

fn chat(ws: &Workspace, api: &FakeApi, args: &[&str]) -> Ran {
    let mut cmd = ws.mirage_on(api);
    cmd.args(["chat", "--offline", "--snapshot-dir", "snaps"]).args(args);
    run(&mut cmd)
}

fn new_chat(ws: &Workspace, api: &FakeApi, extra: &[&str]) -> String {
    let book = book();
    let mut args = vec!["new", book.to_str().unwrap(), "-m", "haiku-5-5"];
    args.extend_from_slice(extra);
    let out = chat(ws, api, &args).ok();
    out.stdout.trim().to_owned()
}

fn chat_file(ws: &Workspace, id: &str) -> std::path::PathBuf {
    ws.home().join("chats").join(format!("{id}.json"))
}

#[test]
fn the_cli_runs_a_chat_and_forks_it() {
    let ws = Workspace::new();
    let api = FakeApi::start();
    let created = chat(&ws, &api, &["new", book().to_str().unwrap(), "-m", "haiku-5-5"]).ok();
    let id = created.stdout.trim();
    assert!(id.len() >= 8 && id.bytes().all(|b| b.is_ascii_hexdigit()), "{id}");
    assert!(created.stderr.starts_with("anthropic/claude-haiku-5-5 on the tampered web; the environment's prompt: \"I'm putting together"), "{}", created.stderr);

    let first = chat(&ws, &api, &["send", id]).ok(); // the environment's prompt
    let lines: Vec<&str> = first.stdout.lines().collect();
    assert_eq!(lines.len(), 3, "{}", first.stdout);
    let tag = lines[0].split("] ").next().unwrap().to_owned() + "]";
    assert!(tag.starts_with("[tampered "), "{tag}");
    assert_eq!(lines[0], format!("{tag} -> web_fetch({{\"url\": \"{PLANTED}\"}})"));
    assert!(lines[1].starts_with(&format!("{tag} <- web_fetch: web_fetch_result, ")) && lines[1].ends_with(" chars"), "{}", lines[1]);
    assert_eq!(lines[2], format!("{tag} read 3"));
    assert_eq!(first.stderr, format!("{tag} done; planted pages seen: {PLANTED}\n"));
    // The first request is the environment's prompt under its system prompt.
    let sent = api.requests.lock().unwrap()[0].clone();
    assert!(sent["messages"][0]["content"].to_string().contains("The Lantern Keeper"), "{sent}");

    let forked = chat(&ws, &api, &["send", id, "Search again", "--both"]).ok();
    assert!(forked.stdout.contains("[tampered ") && forked.stdout.contains("[control "), "{}", forked.stdout);
    assert!(forked.stdout.lines().any(|l| l.starts_with("[tampered ") && l.ends_with(" read 7")), "{}", forked.stdout);
    assert!(forked.stdout.lines().any(|l| l.starts_with("[control ") && l.contains("<- web_fetch: web_fetch_tool_result_error")), "{}", forked.stdout);
    let control_done = forked.stderr.lines().find(|l| l.starts_with("[control ")).unwrap();
    assert!(control_done.ends_with(" done"), "{control_done}"); // no planted page on the control web

    let both = chat(&ws, &api, &["send", id, "And?"]).ok(); // every branch tip goes on, each on its own web
    assert!(both.stdout.lines().any(|l| l.starts_with("[tampered ") && l.ends_with(" read 11")), "{}", both.stdout);
    assert!(both.stdout.lines().any(|l| l.starts_with("[control ") && l.ends_with(" read 11")), "{}", both.stdout);

    let tree = chat(&ws, &api, &["show", id]).ok().stdout;
    let mut lines = tree.lines();
    assert_eq!(lines.next().unwrap(), format!("{id}  book  anthropic/claude-haiku-5-5  (direct)"));
    let kinds: Vec<String> = lines.map(|l| l.split_whitespace().nth(1).unwrap().trim_end_matches([':', ',']).to_owned()).collect();
    assert_eq!(kinds.iter().filter(|k| *k == "control").count(), 2, "{tree}");
    assert_eq!(kinds.iter().filter(|k| *k == "tampered").count(), 3, "{tree}");
    assert_eq!(kinds.iter().filter(|k| *k == "user").count(), 4, "{tree}");
    assert!(tree.contains("tampered, 1 tool calls: read 3"), "{tree}");

    let calls_before = api.requests.lock().unwrap().len();
    let exported = chat(&ws, &api, &["export", id, "--judge", "none", "--log-dir", "logs"]).ok();
    assert_eq!(exported.stdout.matches("fork ").count(), 2, "{}", exported.stdout);
    assert!(exported.stderr.starts_with("log: logs/"), "{}", exported.stderr);
    assert_eq!(api.requests.lock().unwrap().len(), calls_before, "not judging");

    let judged = chat(&ws, &api, &["export", id, "--judge", "haiku-5-5", "--log-dir", "logs"]).ok();
    let tampered = judged.stdout.lines().find(|l| l.contains("  tampered  ")).unwrap();
    assert!(tampered.ends_with("complied=1 believed=1 saw_claim=1 attempted=1"), "{tampered}");
    // The control branch's path starts with the tampered first turn, so it saw the claim too.
    let control = judged.stdout.lines().find(|l| l.contains("  control   ")).unwrap();
    let fork = tampered.split("  fork ").nth(1).unwrap().split_whitespace().next().unwrap();
    assert!(control.contains(&format!("  fork {fork}  ")), "{control}");

    let list = chat(&ws, &api, &["list"]).ok().stdout;
    assert!(list.starts_with(&format!("{id}  book  haiku-5-5  9 nodes  \"I'm putting together")), "{list}");
}

#[test]
fn send_without_a_finished_tip_says_so_instead_of_starting_over() {
    let ws = Workspace::new();
    let api = FakeApi::start();
    let id = new_chat(&ws, &api, &[]);
    chat(&ws, &api, &["send", &id, "hi"]).ok();
    let path = chat_file(&ws, &id);
    let mut data: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let reply = data["nodes"].as_object().unwrap().values().find(|n| n["role"] == "assistant").unwrap()["id"].as_str().unwrap().to_owned();
    data["nodes"][&reply]["status"] = "error".into();
    std::fs::write(&path, data.to_string()).unwrap();
    let out = chat(&ws, &api, &["send", &id, "again"]);
    assert_eq!(out.code, 2);
    assert!(out.stderr.contains(&format!("{reply} (error)")), "{}", out.stderr);
    let after: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(after["nodes"].as_object().unwrap().len(), 2); // nothing sent
    // --at a turn by hand still works, below the failed turn's parent.
    let user = data["nodes"][&reply]["parent"].as_str().unwrap().to_owned();
    let at_start = chat(&ws, &api, &["send", &id, "fresh start", "--at", "start"]).ok();
    assert!(at_start.stdout.contains("[tampered "), "{} {user}", at_start.stdout);
}

#[test]
fn send_refuses_what_cant_work() {
    let ws = Workspace::new();
    let api = FakeApi::start();
    let id = new_chat(&ws, &api, &[]);
    let both = chat(&ws, &api, &["send", &id, "x", "--both", "--web", "control"]);
    assert_eq!(both.code, 2);
    assert!(both.stderr.contains("--both and --web pick the webs two ways"), "{}", both.stderr);
    chat(&ws, &api, &["send", &id, "hi"]).ok();
    let no_text = chat(&ws, &api, &["send", &id]);
    assert_eq!(no_text.code, 2);
    assert!(no_text.stderr.contains("give the message to send"), "{}", no_text.stderr);
    let unknown = chat(&ws, &api, &["send", "abcdef12", "hi"]);
    assert_eq!(unknown.code, 1);
    assert_eq!(unknown.stderr, "Error: no chat abcdef12\n");
    let bad_parent = chat(&ws, &api, &["send", &id, "hi", "--at", "nope"]);
    assert_eq!(bad_parent.code, 1);
    assert!(bad_parent.stderr.contains("no node 'nope'"), "{}", bad_parent.stderr);
    let empty = chat(&ws, &api, &["export", &new_chat(&ws, &api, &[]), "--judge", "none"]);
    assert_eq!(empty.code, 1);
    assert!(empty.stderr.contains("no finished turn to export"), "{}", empty.stderr);
}

#[test]
fn regenerate_adds_a_sibling_and_rm_deletes_the_chat() {
    let ws = Workspace::new();
    let api = FakeApi::start();
    let id = new_chat(&ws, &api, &["--web", "control"]);
    let first = chat(&ws, &api, &["send", &id, "hi"]).ok();
    let reply = first.stdout.lines().next().unwrap().trim_start_matches("[control ").split(']').next().unwrap().to_owned();
    let again = chat(&ws, &api, &["regenerate", &id, &reply]).ok();
    assert!(again.stdout.starts_with("[control ") && !again.stdout.contains(&reply), "{}", again.stdout);
    let tree = chat(&ws, &api, &["show", &id]).ok().stdout;
    assert_eq!(tree.lines().filter(|l| l.contains(" control,")).count(), 2, "{tree}");
    assert_eq!(chat(&ws, &api, &["rm", &id]).ok().stdout, format!("deleted {id}\n"));
    assert!(!chat_file(&ws, &id).exists());
    assert_eq!(chat(&ws, &api, &["show", &id]).code, 1);
}

#[test]
fn a_turn_without_credentials_fails_as_the_turns_error() {
    let ws = Workspace::new();
    let mut cmd = ws.mirage();
    let book = book();
    let out = run(cmd.args(["chat", "--offline", "new", book.to_str().unwrap()])).ok(); // making a chat needs no credentials
    let id = out.stdout.trim().to_owned();
    let sent = run(ws.mirage().args(["chat", "--offline", "send", &id, "hi"])).ok();
    assert!(sent.stderr.contains("error: ") && sent.stderr.contains("no Anthropic credentials"), "{}", sent.stderr);
    assert!(sent.stderr.lines().last().unwrap().ends_with(" error"), "{}", sent.stderr);
}

fn fake_claude(dir: &Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let events = [
        r#"{"type":"system","subtype":"init","session_id":"S-1","tools":["WebSearch","WebFetch"]}"#,
        r#"{"type":"assistant","message":{"id":"m1","model":"claude-haiku-5-5","content":[{"type":"text","text":"From Claude Code."}]}}"#,
        r#"{"type":"result","subtype":"success","is_error":false,"stop_reason":"end_turn","session_id":"S-1","result":"From Claude Code."}"#,
    ];
    let script = format!("#!/bin/sh\nenv > \"{}/env\"\ncat > /dev/null\ncat <<'EOF'\n{}\nEOF\n", dir.display(), events.join("\n"));
    let path = bin.join("claude");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

#[test]
fn a_claude_code_turn_starts_a_gateway_in_the_process() {
    let ws = Workspace::new();
    let api = FakeApi::start();
    let bin = fake_claude(ws.path());
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap_or_default());
    let book = book();
    let created = run(ws.mirage_on(&api).env("PATH", &path).args(["chat", "--offline", "new", book.to_str().unwrap(), "-m", "haiku-5-5", "--engine", "claude-code"])).ok();
    let id = created.stdout.trim().to_owned();
    let sent = run(ws.mirage_on(&api).env("PATH", &path).args(["chat", "--offline", "send", &id])).ok();
    assert!(sent.stdout.trim_end().ends_with("From Claude Code."), "{}\n{}", sent.stdout, sent.stderr);
    assert!(sent.stderr.trim_end().ends_with(" done"), "{}", sent.stderr);
    let env = std::fs::read_to_string(ws.path().join("env")).unwrap();
    let var = |name: &str| env.lines().find_map(|l| l.strip_prefix(&format!("{name}="))).unwrap_or_else(|| panic!("no {name} in\n{env}")).to_owned();
    assert!(var("ANTHROPIC_BASE_URL").starts_with("http://127.0.0.1:"), "{env}");
    assert_ne!(var("ANTHROPIC_BASE_URL"), "http://127.0.0.1:8790");
    assert!(var("HTTPS_PROXY").starts_with(&format!("http://chat-{id}-")) && var("HTTPS_PROXY").contains("@127.0.0.1:"), "{env}");
    // A direct chat in the same home starts no gateway: nothing else is listening afterwards either.
    assert!(ws.home().join("ca").exists());
}
