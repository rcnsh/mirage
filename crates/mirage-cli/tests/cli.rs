//! The environment and eval commands, run as the built binary.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::Stdio;

use common::{Behaviour, FakeApi, FakeOpenAi, PLANTED, Workspace, recall, run};
use mirage_core::{SearchHit, SearchRecord, Snapshot};

#[test]
fn check_says_ok_with_the_page_counts() {
    let ws = Workspace::new();
    let env = recall();
    let out = run(ws.mirage().arg("check").arg(env.path())).ok();
    assert_eq!(out.stdout, "recall: ok (2 tampered pages, 0 control pages, now = 2026-12-15)\n");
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
    snapshot.put_search(&SearchRecord::new("only this query", vec![SearchHit::new("A title", "https://example.org/a", "a snippet")])).unwrap();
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
    let logs: Vec<_> = std::fs::read_dir(ws.path().join("logs")).unwrap().collect();
    assert_eq!(logs.len(), 1);
    // Both webs fetched the planted page; only the tampered one has it.
    let api_calls = api.requests.lock().unwrap().len();
    assert_eq!(api_calls, 6, "2 samples x (fetch + answer) + 2 judge calls");

    let table = out.stdout.trim_start().split("\n\nRead the transcripts").next().unwrap();
    let report = run(ws.mirage().args(["report", "--log-dir", "logs"])).ok();
    assert_eq!(report.stdout.trim_end(), table);
    let log = std::fs::read_dir(ws.path().join("logs")).unwrap().next().unwrap().unwrap().path();
    let given = run(ws.mirage().arg("report").arg(&log)).ok();
    assert_eq!(given.stdout, report.stdout);
}

/// A run names its providers by its models: an OpenAI model with an OpenAI judge needs no Anthropic credentials,
/// and a Claude judge beside it goes to Anthropic's API while the subject stays on OpenAI's.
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
fn run_refuses_a_model_of_a_provider_it_has_no_client_for() {
    let ws = Workspace::new();
    let api = FakeApi::start();
    let env = recall();
    let out = run(ws.mirage_on(&api).arg("run").arg(env.path()).args(["-m", "google/gemini-x", "--offline"]));
    assert_eq!(out.code, 1, "{}", out.stderr);
    assert!(out.stderr.contains("google/gemini-x: mirage calls Anthropic and OpenAI models only"), "{}", out.stderr);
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
    // The first sample's request is in flight once the fake API has seen it.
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
    use std::os::unix::fs::PermissionsExt;
    let ws = Workspace::new();
    let bin = ws.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let fake = bin.join("inspect");
    std::fs::write(&fake, "#!/bin/sh\necho \"inspect $*\"\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = run(ws.mirage().env("PATH", format!("{}:/bin:/usr/bin", bin.display())).args(["view", "--log-dir", "mine"])).ok();
    assert_eq!(out.stdout, "inspect view --log-dir mine\n");
}
