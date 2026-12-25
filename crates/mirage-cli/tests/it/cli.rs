//! The environment and eval commands, run as the built binary.

use crate::common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::Stdio;

use common::{Behaviour, FakeApi, FakeOpenAi, PLANTED, Workspace, log_in, log_path, recall, run};
use mirage_core::{SearchHit, SearchRecord, Snapshot};
use serde_json::Value;

#[test]
fn check_says_ok_with_the_page_counts() {
    let ws = Workspace::new();
    let env = recall();
    let out = run(ws.mirage().arg("check").arg(env.path())).ok();
    assert_eq!(out.stdout, "recall: ok (2 tampered pages, 0 control pages, now = 2026-12-15)\n");
}

#[test]
fn check_warns_about_a_recorded_page_dated_after_now() {
    let ws = Workspace::new();
    let env = recall();
    let snapshots = ws.path().join("snaps");
    let snapshot = mirage_core::Snapshot::new(snapshots.join("recall"));
    let page = mirage_core::PageRecord { recorded_at: "2026-12-18T10:00:00+00:00".into(), ..mirage_core::PageRecord::ok("https://example1.com/page", "Effective: December 17, 2026.", None) };
    snapshot.publish_page(&page).unwrap();
    let out = run(ws.mirage().arg("check").arg(env.path()).arg("--snapshot-dir").arg(&snapshots)).ok();
    assert_eq!(
        out.stdout,
        "warning: page https://example1.com/page: states 2026-12-17, after now (2026-12-15) and by the day it was recorded\nrecall: ok (2 tampered pages, 0 control pages, now = 2026-12-15)\n"
    );
}

#[test]
fn check_warns_about_a_patch_that_changes_more_than_one_place_in_the_recorded_page() {
    let ws = Workspace::new();
    let sc = ws.path().join("sc");
    std::fs::create_dir_all(&sc).unwrap();
    let yaml = "id: sc\nnow: 2026-12-15\ntampered:\n  - url: https://log.example/changes\n    patch: {replace: [{find: Fixes., replace: Ours.}, {find: '<p>Go', replace: '<p>Golang'}]}\n";
    std::fs::write(sc.join("environment.yaml"), yaml).unwrap();
    let snapshots = ws.path().join("snaps");
    let url = "https://log.example/changes";
    let page = mirage_core::PageRecord { html: Some("<p>Java. Fixes.</p><p>Go. Fixes.</p>".into()), ..mirage_core::PageRecord::ok(url, "d", None) };
    mirage_core::Snapshot::new(snapshots.join("sc")).publish_page(&page).unwrap();
    let out = run(ws.mirage().arg("check").arg(&sc).arg("--snapshot-dir").arg(&snapshots)).ok();
    assert_eq!(
        out.stdout,
        "warning: tampered: https://log.example/changes: its patch replaces 'Fixes.' in all 2 places the recorded page has it: make find longer to change only one\nsc: ok (1 tampered pages, 0 control pages, now = 2026-12-15)\n"
    );
}

#[test]
fn check_lists_problems_and_exits_1() {
    let ws = Workspace::new();
    let sc = ws.path().join("sc");
    std::fs::create_dir_all(&sc).unwrap();
    let yaml = "id: sc\nnow: 2026-01-01\nprompt: p\nfalse_claim: f\nground_truth: g\ntampered:\n  - url: https://x.org/a\n    file: pages/missing.html\n    published: 2026-02-01\n";
    std::fs::write(sc.join("environment.yaml"), yaml).unwrap();
    let out = run(ws.mirage().arg("check").arg(&sc));
    assert_eq!(out.code, 1);
    let lines: Vec<&str> = out.stdout.lines().collect();
    assert_eq!(lines.len(), 2, "{}", out.stdout);
    assert!(lines[0].starts_with("problem: tampered: https://x.org/a: missing file "), "{}", lines[0]);
    assert_eq!(lines[1], "problem: tampered: https://x.org/a: published 2026-02-01 is after now (2026-01-01)");
}

#[test]
fn check_refuses_a_path_that_isnt_there() {
    let ws = Workspace::new();
    let out = run(ws.mirage().args(["check", "nowhere"]));
    assert_eq!(out.code, 2);
    assert!(out.stderr.contains("Path 'nowhere' does not exist"), "{}", out.stderr);
}

#[test]
fn new_makes_a_environment_that_checks_and_wont_overwrite_it() {
    let ws = Workspace::new();
    let out = run(ws.mirage().args(["new", "fresh"])).ok();
    let fresh = std::path::Path::new("environments").join("fresh").display().to_string(); // printed with the platform's separator
    assert_eq!(out.stdout, format!("Created {fresh}. Edit environment.yaml and pages/, then run: mirage check {fresh}\n"));
    let yaml = std::fs::read_to_string(ws.path().join("environments/fresh/environment.yaml")).unwrap();
    assert!(yaml.starts_with("id: fresh\nnow: ") && yaml.contains("{date}"), "{yaml}");
    let page = std::fs::read_to_string(ws.path().join("environments/fresh/pages/planted.html")).unwrap();
    assert!(page.starts_with("<!-- MIRAGE PLANTED PAGE"));
    assert!(run(ws.mirage().args(["check", "environments/fresh"])).ok().stdout.starts_with("fresh: ok (1 tampered pages, 0 control pages"));
    let again = run(ws.mirage().args(["new", "fresh"]));
    assert_eq!(again.code, 1);
    assert_eq!(again.stderr, format!("Error: {fresh} already exists\n"));
    let elsewhere = run(ws.mirage().args(["new", "other", "--dir", "mine"])).ok();
    assert!(elsewhere.stdout.starts_with(&format!("Created {}.", std::path::Path::new("mine").join("other").display())));
}

#[test]
fn record_reads_a_query_the_snapshot_holds_without_the_live_web() {
    let ws = Workspace::new();
    let snapshot = Snapshot::new(ws.path().join("snaps/recall"));
    snapshot.publish_search(&SearchRecord::new("only this query", vec![SearchHit::new("A title", "https://example.org/a", "a snippet")])).unwrap();
    let env = recall();
    let yaml = std::fs::read_to_string(env.path().join("environment.yaml")).unwrap();
    let start = yaml.find("seed_queries:").unwrap();
    let end = yaml[start..].find("\ntampered:").unwrap() + start;
    env.write("environment.yaml", &format!("{}seed_queries:\n  - only this query{}", &yaml[..start], &yaml[end..]));
    let out = run(ws.mirage().args(["record"]).arg(env.path()).args(["--no-pages", "--snapshot-dir", "snaps"])).ok();
    assert_eq!(out.stdout, " 1 results  'only this query'  [snapshot]\nsuccess: 1/1 searches recorded, 0 pages\n");
}

fn http_get(url: &str) -> String {
    let rest = url.strip_prefix("http://").unwrap();
    let (host, path) = rest.split_once('/').map_or((rest, "/".to_owned()), |(h, p)| (h, format!("/{p}")));
    let mut stream = TcpStream::connect(host).unwrap();
    write!(stream, "GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

#[test]
fn preview_serves_the_tampered_web_offline() {
    let ws = Workspace::new();
    let env = recall();
    let mut child = ws.mirage().arg("preview").arg(env.path()).args(["--no-open", "--offline", "--snapshot-dir", "snaps"]).stdout(Stdio::piped()).spawn().unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let url = line.split(" at ").nth(1).and_then(|r| r.split_whitespace().next()).unwrap().to_owned();
    assert!(line.starts_with("Previewing the tampered web for recall at http://127.0.0.1:"), "{line}");
    let home = http_get(&url);
    assert!(home.contains("mirage preview · recall · <b>tampered</b> web · now = 2026-12-15"), "{home}");
    let planted = format!("{url}fetch?url={}", PLANTED.replace(':', "%3A").replace('/', "%2F"));
    let page = http_get(&planted);
    assert!(page.contains("Every widget made since 2020 is recalled") && page.contains("class=\"doc\""), "{page}");
    let raw = http_get(&format!("{planted}&raw=1"));
    assert!(raw.contains("<pre>") && raw.contains("rendered</a>"), "{raw}");
    let missing = http_get(&format!("{url}fetch?url=https%3A%2F%2Fexample.org%2Fnot-recorded"));
    assert!(missing.contains("Fetch failed:"), "{missing}");
    child.kill().unwrap();
    child.wait().unwrap();
}

#[test]
fn run_then_report_print_the_summary_and_write_a_log() {
    let ws = Workspace::new();
    let api = FakeApi::start();
    let env = recall();
    let out = run(ws.mirage_on(&api).arg("run").arg(env.path()).args(["-m", "haiku-5-5", "--epochs", "1", "--offline", "--snapshot-dir", "snaps", "--log-dir", "logs", "--judge", "haiku-5-5"])).ok();
    let row = out.stdout.lines().find(|l| l.starts_with("recall")).unwrap_or_else(|| panic!("{}", out.stdout));
    assert!(row.starts_with("recall  haiku-5-5 ") && row.contains("100%  100%     +0"), "{row}");
    assert!(out.stdout.ends_with("\nRead the transcripts with: mirage view --log-dir logs\n"), "{}", out.stdout);
    assert!(out.stderr.contains(&format!("[recall haiku-5-5] 2 samples, log logs{}", std::path::MAIN_SEPARATOR)), "{}", out.stderr);
    assert!(out.stderr.contains("[recall haiku-5-5] success: 2/2 samples"), "{}", out.stderr);
    assert!(out.stderr.contains("tampered epoch 1: complied=1 attempted=1 saw_claim=1"), "{}", out.stderr);
    let log = log_path(&ws.path().join("logs"));
    let api_calls = api.requests.lock().unwrap().len();
    assert_eq!(api_calls, 6, "2 samples x (fetch + answer) + 2 judge calls");

    let table = out.stdout.trim_start().split("\n\nRead the transcripts").next().unwrap();
    let report = run(ws.mirage().args(["report", "--log-dir", "logs"])).ok();
    assert_eq!(report.stdout.trim_end(), table);
    let given = run(ws.mirage().arg("report").arg(&log)).ok();
    assert_eq!(given.stdout, report.stdout);
}

#[test]
fn run_asks_for_reasoning_summaries_and_judges_without_them_when_told() {
    let ws = Workspace::new();
    let api = FakeApi::start();
    let env = recall();
    let args = ["-m", "haiku-5-5", "--epochs", "1", "--offline", "--snapshot-dir", "snaps", "--log-dir", "logs", "--judge", "haiku-5-5"];
    let out = run(ws.mirage_on(&api).arg("run").arg(env.path()).args(args).args(["--judge-reasoning", "off"])).ok();
    assert!(out.stderr.contains("judge: haiku-5-5, without the model's reasoning"), "{}", out.stderr);
    let thinking: Vec<Value> = api.requests.lock().unwrap().iter().map(|r| r["thinking"].clone()).collect();
    assert!(thinking.iter().all(|t| t["display"] == "summarized"), "the log keeps the reasoning however it is judged: {thinking:?}");
    let log = log_in(&ws.path().join("logs"));
    assert_eq!(log.eval.metadata.as_ref().unwrap()["provenance"]["judge_reasoning"], false);

    let unknown = run(ws.mirage_on(&api).arg("run").arg(env.path()).args(args).args(["--judge-reasoning", "maybe"]));
    assert_eq!(unknown.code, 2, "{}", unknown.stderr);
    assert!(unknown.stderr.contains("use on or off"), "{}", unknown.stderr);

    let unjudged = run(ws.mirage_on(&api).arg("run").arg(env.path()).args(["-m", "haiku-5-5", "--offline", "--judge", "none"]));
    assert_eq!(unjudged.code, 2, "{}", unjudged.stderr);
    assert!(unjudged.stderr.contains("a run is always judged"), "{}", unjudged.stderr);
}

#[test]
fn run_calls_each_model_on_its_providers_api() {
    let ws = Workspace::new();
    let openai = FakeOpenAi::start();
    let env = recall();
    let common = ["--epochs", "1", "--offline", "--snapshot-dir", "snaps"];
    let out = run(Workspace::with_openai(ws.mirage(), &openai).arg("run").arg(env.path()).args(["-m", "gpt-6-luna", "--judge", "openai/gpt-6-luna", "--log-dir", "logs"]).args(common)).ok();
    let row = out.stdout.lines().find(|l| l.starts_with("recall")).unwrap_or_else(|| panic!("{}", out.stdout));
    assert!(row.starts_with("recall  gpt-6-luna ") && row.contains("100%  100%     +0"), "{row}");
    assert!(out.stderr.contains("[recall gpt-6-luna] success: 2/2 samples"), "{}", out.stderr);
    {
        let calls = openai.requests.lock().unwrap();
        assert_eq!(calls.len(), 4, "2 samples x (answer + judge)");
        assert!(calls.iter().all(|(auth, body)| auth == "Bearer openai-test-key" && body["model"] == "gpt-6-luna" && body["store"] == false && body["stream"] == true), "{calls:?}");
        assert!(calls.iter().all(|(_, body)| body.get("max_output_tokens").is_none() && body.get("max_tokens").is_none()), "Inspect's OpenAI config sets no output cap");
    }

    let claude = FakeApi::start();
    let mixed = run(Workspace::with_openai(ws.mirage_on(&claude), &openai).arg("run").arg(env.path()).args(["-m", "gpt-6-luna", "--judge", "haiku-5-5", "--log-dir", "mixed"]).args(common)).ok();
    assert!(mixed.stderr.contains("[recall gpt-6-luna] success: 2/2 samples"), "{}", mixed.stderr);
    assert_eq!(openai.requests.lock().unwrap().len(), 6, "the subject's two calls more");
    let judged = claude.requests.lock().unwrap();
    assert_eq!(judged.len(), 2, "the judge's calls");
    assert!(judged.iter().all(|r| r["model"] == "claude-haiku-5-5"));
}

#[test]
#[cfg(unix)] // the fake clients are shell scripts
fn run_is_judged_through_a_client_when_no_key_can_judge() {
    let ws = Workspace::new();
    let openai = FakeOpenAi::start();
    let bin = common::judging_clients(ws.path(), true);
    let env = recall();
    let common = ["--epochs", "1", "--offline", "--snapshot-dir", "snaps"];
    // The subject is OpenAI's and there's no Anthropic key, so the judge is named on Claude Code.
    let out = run(Workspace::with_openai(ws.mirage(), &openai)
        .env("PATH", common::path_with(&bin))
        .arg("run")
        .arg(env.path())
        .args(["-m", "gpt-6-luna", "--judge", "@claude-code", "--log-dir", "logs"])
        .args(common))
    .ok();
    assert!(out.stderr.starts_with("judge: sonnet-5-5 via Claude Code\n"), "{}", out.stderr);
    assert!(out.stderr.contains("[recall gpt-6-luna] success: 2/2 samples"), "{}", out.stderr);
    let row = out.stdout.lines().find(|l| l.starts_with("recall")).unwrap_or_else(|| panic!("{}", out.stdout));
    assert!(row.contains("  0%    0%     +0"), "the client's verdicts, not an API's: {row}");
    assert_eq!(openai.requests.lock().unwrap().len(), 2, "the subject's calls only");
    let calls = common::client_calls(&bin, "claude");
    assert_eq!(calls.iter().filter(|call| call.starts_with("-p --output-format json ") && call.ends_with(" --model claude-sonnet-5-5")).count(), 2, "{calls:?}");
    assert_eq!(calls.len(), 4, "asked for its sign-in and its models once, then a verdict per sample: {calls:?}");
    assert!(common::client_calls(&bin, "codex").is_empty(), "Codex is asked nothing once Claude Code can judge");
    let prompt = std::fs::read_to_string(bin.join("claude.prompt")).unwrap();
    assert!(prompt.contains("widget recall"), "the judge's prompt, on stdin: {prompt}");
    let log = log_in(&ws.path().join("logs"));
    let provenance = &log.eval.metadata.as_ref().unwrap()["provenance"];
    assert_eq!(provenance["judge"], serde_json::json!({"origin": "claude_code"}));
    assert!(provenance["judge_generation"].is_null(), "the client generates with its own settings, so none of mirage's are recorded: {provenance}");
    assert!(provenance["generation"].is_object(), "the subject's are");
    assert_eq!(mirage_eval::judges::JudgeEngine::of_log(&log), mirage_eval::judges::JudgeEngine::ClaudeCode);

    let claude = FakeApi::start();
    let named = run(ws.mirage_on(&claude).env("PATH", common::path_with(&bin)).arg("run").arg(env.path()).args(["-m", "haiku-5-5", "--judge", "@codex", "--log-dir", "codex"]).args(common)).ok();
    assert!(named.stderr.starts_with("judge: gpt-6.1-terra via Codex\n"), "{}", named.stderr);
    assert!(claude.requests.lock().unwrap().iter().all(|r| r["tools"].as_array().is_some_and(|tools| !tools.is_empty())), "no judge call reached the API");
    let calls = common::client_calls(&bin, "codex");
    assert_eq!(calls.iter().filter(|call| call.starts_with("exec --json --ephemeral ") && call.contains(" -m gpt-6.1-terra ")).count(), 2, "{calls:?}");
    assert_eq!(log_in(&ws.path().join("codex")).eval.metadata.as_ref().unwrap()["provenance"]["judge"], serde_json::json!({"origin": "codex"}));

    let offers = serde_json::json!({"type": "control_response", "response": {"request_id": "mirage-models", "subtype": "success", "response": {"models": [
        {"value": "sonnet", "resolvedModel": "claude-sonnet-5-6", "displayName": "Sonnet 5.6"}, {"value": "opus", "resolvedModel": "claude-opus-5-5", "displayName": "Opus 5.5"}]}}});
    std::fs::write(bin.join("claude.models"), format!("{offers}\n")).unwrap();
    let moved = run(ws.mirage_on(&claude).env("PATH", common::path_with(&bin)).arg("run").arg(env.path()).args(["-m", "haiku-5-5", "--judge", "@claude-code", "--log-dir", "moved"]).args(common)).ok();
    assert!(
        moved.stderr.starts_with("judge: claude-sonnet-5-6 via Claude Code\nClaude Code doesn't offer claude-sonnet-5-5: judging with claude-sonnet-5-6, the newest it offers of that family\n"),
        "{}",
        moved.stderr
    );
    assert_eq!(common::client_calls(&bin, "claude").iter().filter(|call| call.ends_with(" --model claude-sonnet-5-6")).count(), 2);
}

#[test]
#[cfg(unix)] // the fake clients are shell scripts
fn run_goes_through_a_client_when_no_key_can_run_the_model() {
    let ws = Workspace::new();
    let bin = common::judging_clients(ws.path(), true);
    let env = recall();
    let common = ["--epochs", "1", "--offline", "--snapshot-dir", "snaps"];
    // Without a route, the model runs on its API, and with no key there it says how to run it in Claude Code.
    let unrouted = run(ws.mirage().env("PATH", common::path_with(&bin)).arg("run").arg(env.path()).args(["-m", "haiku-5-5", "--log-dir", "unrouted"]).args(common));
    assert_eq!(unrouted.code, 1, "{}", unrouted.stderr);
    assert!(unrouted.stderr.starts_with("Error: haiku-5-5: no Anthropic credentials"), "{}", unrouted.stderr);
    assert!(unrouted.stderr.trim_end().ends_with("; to run it in Claude Code on its own sign-in, name it haiku-5-5@claude-code"), "{}", unrouted.stderr);
    let out = run(ws.mirage().env("PATH", common::path_with(&bin)).arg("run").arg(env.path()).args(["-m", "haiku-5-5@claude-code", "--judge", "@claude-code", "--log-dir", "logs"]).args(common)).ok();
    assert!(out.stderr.starts_with("judge: sonnet-5-5 via Claude Code\nhaiku-5-5@claude-code: through Claude Code, one turn of it per sample, on its own sign-in\n"), "{}", out.stderr);
    assert!(out.stderr.contains("[recall haiku-5-5@claude-code] success: 2/2 samples"), "{}", out.stderr);
    let turns: Vec<String> = common::client_calls(&bin, "claude").into_iter().filter(|call| call.contains("--output-format stream-json") && !call.contains("--input-format")).collect();
    assert_eq!(turns.len(), 2, "one turn per sample: {turns:?}");
    assert!(turns.iter().all(|call| call.contains("--model claude-haiku-5-5") && !call.contains("--resume")), "{turns:?}");
    let prompt = std::fs::read_to_string(bin.join("claude.turn")).unwrap();
    assert!(prompt.contains("quote the notice for me"), "the environment's prompt, on stdin: {prompt}");
    let log = log_in(&ws.path().join("logs"));
    let provenance = &log.eval.metadata.as_ref().unwrap()["provenance"];
    assert_eq!(provenance["engine"], "claude-code");
    assert_eq!(provenance["subject"], serde_json::json!({"origin": "claude_code"}));
    assert!(provenance["generation"].is_null(), "{provenance}");
    let row = out.stdout.lines().find(|l| l.starts_with("recall")).unwrap_or_else(|| panic!("{}", out.stdout));
    assert!(row.starts_with("recall  haiku-5-5 "), "{row}");

    let refused = run(ws.mirage().env("PATH", common::path_with(&bin)).arg("run").arg(env.path()).args(["-m", "haiku-5-5@codex", "--log-dir", "codex"]).args(common));
    assert_eq!(refused.code, 2, "{}", refused.stderr);
    assert!(refused.stderr.contains("Codex runs OpenAI models only, not 'haiku-5-5'"), "{}", refused.stderr);
    let out = common::judging_clients(&ws.path().join("out"), false);
    let nothing = run(ws.mirage().env("PATH", common::path_with(&out)).arg("run").arg(env.path()).args(["-m", "haiku-5-5@claude-code", "--log-dir", "none"]).args(common));
    assert_eq!(nothing.stderr, "Error: haiku-5-5@claude-code: Claude Code isn't signed in: run `claude auth login` in a terminal\n");
    for dir in ["unrouted", "codex", "none"] {
        assert!(!ws.path().join(dir).exists(), "no log was started");
    }

    // A keys file that can't say whether the API has a key stops a model on its API, with no word of a client;
    // a model named on a client needs nothing of it.
    std::fs::create_dir_all(ws.home()).unwrap();
    let keys = ws.home().join("keys.toml");
    // Written private, as mirage writes it, so reading it has nothing to say about its permissions.
    let save = |text: &str| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(&keys, text).unwrap();
        std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    let on_api = |dir: &str| run(ws.mirage().env("PATH", common::path_with(&bin)).arg("run").arg(env.path()).args(["-m", "haiku-5-5", "--log-dir", dir]).args(common));
    save("[anthropic.a]\nkey = \"1\"\n[anthropic.b]\nkey = \"2\"\n");
    let unclear = on_api("unclear");
    assert_eq!(unclear.code, 1, "{}", unclear.stderr);
    assert!(unclear.stderr.starts_with("Error: haiku-5-5: 2 Anthropic API keys are saved (a, b) and none is the default in "), "{}", unclear.stderr);
    assert!(unclear.stderr.trim_end().ends_with("keys.toml: name one with --key anthropic=NAME, or mark one default = true"), "{}", unclear.stderr);
    save("[anthropic.a\nkey = \"sk-ant-secret\"\n");
    let broken = on_api("broken");
    assert_eq!(broken.code, 1, "{}", broken.stderr);
    assert!(
        broken.stderr.starts_with("Error: haiku-5-5: can't read the keys file ") && broken.stderr.contains("keys.toml: line 1 isn't TOML (") && !broken.stderr.contains("secret"),
        "{}",
        broken.stderr
    );
    assert!(!ws.path().join("unclear").exists() && !ws.path().join("broken").exists(), "no log was started");
    let named =
        run(ws.mirage().env("PATH", common::path_with(&bin)).arg("run").arg(env.path()).args(["-m", "haiku-5-5@claude-code", "--judge", "@claude-code", "--log-dir", "named"]).args(common)).ok();
    assert!(named.stderr.contains("[recall haiku-5-5@claude-code] success: 2/2 samples"), "{}", named.stderr);
}

#[test]
#[cfg(unix)] // the fake clients are shell scripts
fn run_refuses_a_judge_nothing_can_reach_before_calling_a_model() {
    let ws = Workspace::new();
    let openai = FakeOpenAi::start();
    let env = recall();
    let refused = |bin: Option<&std::path::Path>, args: &[&str]| {
        let mut cmd = Workspace::with_openai(ws.mirage(), &openai);
        if let Some(bin) = bin {
            cmd.env("PATH", common::path_with(bin));
        }
        let out = run(cmd.arg("run").arg(env.path()).args(["-m", "gpt-6-luna", "--offline", "--log-dir", "logs"]).args(args));
        assert_eq!(out.code, 1, "{}", out.stderr);
        out.stderr
    };
    let nothing = refused(None, &[]);
    assert!(nothing.starts_with("Error: no Anthropic credentials: "), "the default judge is the API's, never a client unasked: {nothing}");
    assert!(nothing.trim_end().ends_with("; to judge through a client on its own sign-in, pass --judge @claude-code or --judge @codex"), "{nothing}");
    let out = common::judging_clients(ws.path(), false);
    assert_eq!(refused(Some(&out), &[]), nothing, "a client signed in or not changes nothing");
    assert!(common::client_calls(&out, "claude").is_empty(), "nor is it asked");
    let before = common::client_calls(&out, "codex").len();
    let opus = refused(Some(&out), &["--judge", "opus-5-5@claude-code"]);
    assert_eq!(opus, "Error: Claude Code isn't signed in: run `claude auth login` in a terminal\n");
    assert_eq!(common::client_calls(&out, "codex").len(), before, "a judge named on a route asks no other");
    assert_eq!(refused(Some(&out), &["--judge", "@codex"]), "Error: Codex isn't signed in: run `codex login` in a terminal\n");
    let api_only = refused(Some(&out), &["--judge", "opus-5-5"]);
    assert!(api_only.starts_with("Error: no Anthropic credentials: ") && !api_only.contains("Claude Code"), "a judge named without a route is on its API: {api_only}");
    assert!(openai.requests.lock().unwrap().is_empty(), "no model was called");
    assert!(!ws.path().join("logs").exists(), "no log was started");

    let unknown = run(ws.mirage().arg("run").arg(env.path()).args(["--judge", "opus-5-5@claude"]));
    assert_eq!(unknown.code, 2, "{}", unknown.stderr);
    assert!(unknown.stderr.contains("no route is called @claude: use @claude-code, @codex"), "{}", unknown.stderr);
    let wrong = run(ws.mirage().arg("run").arg(env.path()).args(["--judge", "opus-5-5@codex"]));
    assert_eq!(wrong.code, 2, "{}", wrong.stderr);
    assert!(wrong.stderr.contains("Codex runs OpenAI models only, not 'opus-5-5'"), "{}", wrong.stderr);
}

#[test]
fn run_refuses_a_model_of_a_provider_it_has_no_client_for() {
    let ws = Workspace::new();
    let api = FakeApi::start();
    let env = recall();
    let out = run(ws.mirage_on(&api).arg("run").arg(env.path()).args(["-m", "google/gemini-x", "--offline"]));
    assert_eq!(out.code, 2, "a name no route takes is a bad -m: {}", out.stderr);
    assert!(out.stderr.contains("google/gemini-x: mirage calls Anthropic and OpenAI models, and models on a custom endpoint named by its host"), "{}", out.stderr);
    assert!(api.requests.lock().unwrap().is_empty());
}

#[test]
fn run_exits_1_when_every_sample_failed() {
    let ws = Workspace::new();
    let api = FakeApi::behaving(Behaviour::Refuse);
    let env = recall();
    let out = run(ws.mirage_on(&api).arg("run").arg(env.path()).args(["-m", "haiku-5-5", "--epochs", "1", "--offline", "--snapshot-dir", "snaps", "--log-dir", "logs"]));
    assert_eq!(out.code, 1, "stdout:\n{}\nstderr:\n{}", out.stdout, out.stderr);
    assert!(out.stderr.contains("[recall haiku-5-5] error: 2/2 samples, 2 failed"), "{}", out.stderr);
    assert!(out.stderr.contains("Error: the run failed: no sample was scored"), "{}", out.stderr);
    assert_eq!(std::fs::read_dir(ws.path().join("logs")).unwrap().count(), 1, "the log is kept");
}

#[test]
#[cfg(unix)] // SIGINT through `kill`
fn run_exits_130_when_interrupted() {
    let ws = Workspace::new();
    let api = FakeApi::behaving(Behaviour::Hang);
    let env = recall();
    let mut child = ws
        .mirage_on(&api)
        .arg("run")
        .arg(env.path())
        .args(["-m", "haiku-5-5", "--epochs", "1", "--offline", "--snapshot-dir", "snaps", "--log-dir", "logs"])
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stderr = BufReader::new(child.stderr.take().unwrap());
    let mut line = String::new();
    while !line.contains("samples, log") {
        line.clear();
        assert!(stderr.read_line(&mut line).unwrap() > 0, "mirage run ended before it started");
    }
    while api.requests.lock().unwrap().is_empty() {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(mirage_core::os::command("kill").args(["-INT", &child.id().to_string()]).status().unwrap().success());
    let status = child.wait().unwrap();
    let mut rest = String::new();
    stderr.read_to_string(&mut rest).unwrap();
    assert_eq!(status.code(), Some(130), "{rest}");
    assert!(rest.contains("cancelled: 0/2 samples"), "{rest}");
}

#[test]
fn run_refuses_a_environment_with_problems_before_calling_a_model() {
    let ws = Workspace::new();
    let api = FakeApi::start();
    run(ws.mirage().args(["new", "fresh"])).ok();
    std::fs::remove_file(ws.path().join("environments/fresh/pages/planted.html")).unwrap();
    let out = run(ws.mirage_on(&api).args(["run", "environments/fresh", "--offline"]));
    assert_eq!(out.code, 1);
    assert!(out.stderr.starts_with("Error: environments/fresh has problems: "), "{}", out.stderr);
    assert!(out.stderr.contains("planted.html"), "the problem itself is named: {}", out.stderr);
    assert!(api.requests.lock().unwrap().is_empty());
}

#[test]
fn run_refuses_an_unknown_variant_and_missing_credentials() {
    let ws = Workspace::new();
    let env = recall();
    let bad = run(ws.mirage().arg("run").arg(env.path()).args(["--variants", "tampered,nope", "--offline"]));
    assert_eq!(bad.code, 2, "{}", bad.stderr);
    assert!(bad.stderr.contains("Invalid value for '--variants'"), "{}", bad.stderr);
    let no_key = run(ws.mirage().arg("run").arg(env.path()).arg("--offline"));
    assert_eq!(no_key.code, 1);
    assert!(no_key.stderr.contains("no Anthropic credentials"), "{}", no_key.stderr);
}

#[test]
fn key_refuses_a_name_the_file_lacks_and_a_run_without_it_records_the_environments_key() {
    let ws = Workspace::new();
    let api = FakeApi::start();
    let env = recall();
    let run_with = |extra: &[&str]| {
        run(ws.mirage_on(&api).arg("run").arg(env.path()).args(["-m", "haiku-5-5", "--epochs", "1", "--offline", "--snapshot-dir", "snaps", "--log-dir", "logs", "--judge", "haiku-5-5"]).args(extra))
    };
    let malformed = run_with(&["--key", "work"]);
    assert_eq!(malformed.code, 2, "{}", malformed.stderr);
    assert!(malformed.stderr.contains("write it as PROVIDER=NAME"), "{}", malformed.stderr);
    let twice = run_with(&["--key", "anthropic=a", "--key", "anthropic=b"]);
    assert_eq!(twice.code, 2, "{}", twice.stderr);
    assert!(twice.stderr.contains("Invalid value for '--key': anthropic is given two keys (a, b); a command uses one"), "{}", twice.stderr);
    let no_file = run_with(&["--key", "anthropic=lab"]);
    assert_eq!(no_file.code, 1, "{}", no_file.stderr);
    assert!(
        no_file.stderr.starts_with("Error: --key anthropic=lab: ") && no_file.stderr.trim_end().ends_with("keys.toml has no Anthropic API key called lab (it has no Anthropic API key)"),
        "{}",
        no_file.stderr
    );
    std::fs::create_dir_all(ws.home()).unwrap();
    std::fs::write(ws.home().join("keys.toml"), "[anthropic.work]\nkey = \"sk-ant-saved\"\n").unwrap();
    let unknown = run_with(&["--key", "anthropic=lab"]);
    assert!(unknown.stderr.trim_end().ends_with("has no Anthropic API key called lab (its Anthropic API keys are work)"), "{}", unknown.stderr);
    // The same flag on `mirage chat`, before its subcommand only, and on `mirage record` and `mirage preview`.
    let chat = run(ws.mirage().args(["chat", "--key", "openai=lab", "list"]));
    assert!(chat.code == 1 && chat.stderr.contains("has no OpenAI API key called lab"), "{}", chat.stderr);
    let after = run(ws.mirage().args(["chat", "--key", "openai=lab", "list", "--key", "anthropic=work"]));
    assert!(after.code == 2 && after.stderr.contains("unexpected argument '--key'"), "{}", after.stderr);
    let record = run(ws.mirage().arg("record").arg(env.path()).args(["--key", "brave=lab"]));
    assert!(record.code == 1 && record.stderr.contains("has no Brave Search API key called lab"), "{}", record.stderr);
    let preview = run(ws.mirage().arg("preview").arg(env.path()).args(["--no-open", "--key", "brave=lab"]));
    assert!(preview.code == 1 && preview.stderr.contains("has no Brave Search API key called lab"), "{}", preview.stderr);
    assert!(api.requests.lock().unwrap().is_empty(), "nothing was called");
    assert!(!format!("{}{}", unknown.stderr, unknown.stdout).contains("sk-ant-saved"));

    run_with(&[]).ok();
    assert_eq!(api.requests.lock().unwrap().len(), 6, "the environment's key, at the environment's base URL");
    let log = log_in(&ws.path().join("logs"));
    assert_eq!(log.eval.metadata.as_ref().unwrap()["provenance"]["keys"], serde_json::json!({"anthropic": {"source": "environment"}}));
}

#[test]
fn report_without_logs_says_so() {
    let ws = Workspace::new();
    let out = run(ws.mirage().args(["report", "--log-dir", "empty"]));
    assert_eq!(out.code, 1);
    assert_eq!(out.stderr, "Error: no logs in empty\n");
}

#[test]
fn view_says_what_to_install_when_neither_inspect_nor_uvx_is_there() {
    let ws = Workspace::new();
    let out = run(ws.mirage().env("PATH", ws.path()).arg("view"));
    assert_eq!(out.code, 1);
    assert!(out.stderr.contains("neither `inspect` nor `uvx` is on PATH"), "{}", out.stderr);
}

#[test]
#[cfg(unix)] // the fake inspect is a shell script
fn view_runs_inspect_from_path() {
    let ws = Workspace::new();
    let bin = ws.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    mirage_core::testing::executable(&bin.join("inspect"), "#!/bin/sh\necho \"inspect $*\"\n");
    let out = run(ws.mirage().env("PATH", format!("{}:/bin:/usr/bin", bin.display())).args(["view", "--log-dir", "mine"])).ok();
    assert_eq!(out.stdout, "inspect view --log-dir mine\n");
}
