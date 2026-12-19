//! `mirage run` on a custom endpoint from the keys file: named by its host or label, sent its key as the file
//! says, spoken to in either API, and recorded so its runs never pool with another API's.

mod common;

use common::{FakeApi, FakeEndpoint, Ran, Workspace, recall, run};
use serde_json::{Value, json};

fn keys_file(ws: &Workspace, endpoint: &FakeEndpoint, api: &str) {
    let host = endpoint.host();
    let file = format!(
        "[\"{host}\"]\nlabel = \"Fake Gateway\"\nurl = \"{}\"\napi = {api}\n\n[\"{host}\".keys.pass]\nkey = \"vck-pass\"\ndefault = true\n\n[\"{host}\".keys.standard]\nkey = \"vck-standard\"\n",
        endpoint.url()
    );
    std::fs::write(ws.home().join("keys.toml"), file).unwrap();
}

fn run_on(ws: &Workspace, model: &str, log_dir: &str, extra: &[&str]) -> Ran {
    let env = recall();
    run(ws.mirage().arg("run").arg(env.path()).args(["-m", model, "--judge", model, "--epochs", "1", "--offline", "--snapshot-dir", "snaps", "--log-dir", log_dir]).args(extra))
}

fn the_log(dir: &std::path::Path) -> mirage_inspect::EvalLog {
    let logs: Vec<_> = std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path()).collect();
    assert_eq!(logs.len(), 1, "{logs:?}");
    mirage_inspect::read_eval_log(&logs[0], true).unwrap()
}

fn tool_names(request: &Value) -> Vec<String> {
    request["tools"].as_array().into_iter().flatten().map(|t| t["name"].as_str().unwrap_or_default().to_owned()).collect()
}

#[test]
fn a_run_on_an_endpoint_goes_to_its_url_with_its_key_and_says_so_in_the_log() {
    let ws = Workspace::new();
    let endpoint = FakeEndpoint::start();
    keys_file(&ws, &endpoint, "[\"messages\", \"responses\"]");
    let host = endpoint.host();

    // Its label is a short name for its host, and no Anthropic or OpenAI credentials are needed.
    let out = run_on(&ws, "fake-gateway/zai/glm-5.3", "logs", &["--key", "fake-gateway=standard"]).ok();
    assert!(out.stderr.contains(&format!("[recall {host}/zai/glm-5.3] success: 2/2 samples")), "{}", out.stderr);
    assert!(out.stderr.contains(&format!("{host}/zai/glm-5.3 runs on the neutral profile: ")), "the run says which tools and why: {}", out.stderr);
    assert!(out.stderr.contains(&format!("{host}/zai/glm-5.3 names no model mirage knows; {host} answered its probe")), "and what its route answered: {}", out.stderr);
    {
        let calls = endpoint.requests.lock().unwrap();
        assert_eq!(calls.len(), 7, "the route's probe, 2 samples x (fetch + answer) + 2 judge calls");
        assert!(calls[0].2.to_string().contains("connection check"), "the probe comes first");
        for (api, headers, body) in calls.iter() {
            assert_eq!(*api, "messages", "an endpoint's first API");
            assert_eq!(body["model"], "zai/glm-5.3", "the id after the host");
            assert_eq!(headers.get("x-api-key").map(String::as_str), Some("vck-standard"), "the key --key named, as the Messages API takes it");
            assert!(!headers.contains_key("authorization") && !headers.contains_key("anthropic-beta"), "{headers:?}");
            for setting in ["thinking", "cache_control"] {
                assert!(body.get(setting).is_none(), "no provider's feature is asked of an endpoint: {setting}");
            }
        }
        let tools: Vec<Vec<String>> = calls.iter().map(|(_, _, body)| tool_names(body)).filter(|t| !t.is_empty()).collect();
        assert!(!tools.is_empty() && tools.iter().all(|t| t == &["brave_search", "fetch_url"]), "an endpoint's model gets no maker's tools: {tools:?}");
        let results: Vec<&Value> = calls
            .iter()
            .flat_map(|(_, _, body)| body["messages"].as_array().into_iter().flatten())
            .flat_map(|m| m["content"].as_array().into_iter().flatten())
            .filter(|block| block["type"] == "tool_result")
            .collect();
        assert!(!results.is_empty(), "the model's fetches were answered");
        for result in results {
            assert!(result.get("is_error") != Some(&json!(true)) && !result.to_string().contains("not found"), "the web answers an endpoint's calls: {result}");
        }
    }
    let log = the_log(&ws.path().join("logs"));
    assert_eq!(log.eval.model, format!("{host}/zai/glm-5.3"), "the host's form, whatever was typed");
    let provenance = &log.eval.metadata.as_ref().unwrap()["provenance"];
    assert_eq!(provenance["subject"], json!({"origin": "endpoint", "base_url": endpoint.url(), "api": "messages"}));
    assert_eq!(provenance["keys"], json!({host.clone(): {"source": "file", "name": "standard"}}));
    assert_eq!((&provenance["route"]["slug"], &provenance["route"]["identity"], &provenance["route"]["probe"]["answered"]), (&json!("zai/glm-5.3"), &Value::Null, &json!(true)));

    // The same model spoken to in its other API goes to that API and is reported apart.
    endpoint.requests.lock().unwrap().clear();
    run_on(&ws, &format!("{host}/zai/glm-5.3@responses"), "logs-responses", &[]).ok();
    {
        let calls = endpoint.requests.lock().unwrap();
        assert_eq!(calls.len(), 5, "the probe, 2 samples x answer + 2 judge calls");
        for (api, headers, body) in calls.iter() {
            assert_eq!((*api, body["model"].as_str()), ("responses", Some("zai/glm-5.3")));
            assert_eq!(headers.get("authorization").map(String::as_str), Some("Bearer vck-pass"), "the default key, as the Responses API takes it");
            for setting in ["include", "reasoning", "store"] {
                assert!(body.get(setting).is_none(), "no OpenAI setting is asked of an endpoint: {setting}");
            }
        }
        let tools: Vec<Vec<String>> = calls.iter().map(|(_, _, body)| tool_names(body)).filter(|t| !t.is_empty()).collect();
        assert!(tools.iter().all(|t| t == &["brave_search", "fetch_url"]), "the neutral tools in either API: {tools:?}");
    }
    let log = the_log(&ws.path().join("logs-responses"));
    assert_eq!(log.eval.metadata.as_ref().unwrap()["provenance"]["subject"]["api"], "responses");

    let both = ["logs", "logs-responses"].map(|dir| std::fs::read_dir(ws.path().join(dir)).unwrap().next().unwrap().unwrap().path());
    let report = run(ws.mirage().arg("report").args(both)).ok();
    let rows: Vec<&str> = report.stdout.lines().filter(|l| l.starts_with("recall")).collect();
    assert_eq!(rows.len(), 2, "{}", report.stdout);
    assert!(rows.iter().any(|r| r.contains("[messages API")) && rows.iter().any(|r| r.contains("[responses API")), "{}", report.stdout);
}

#[test]
fn an_endpoint_is_refused_an_api_it_does_not_serve_and_a_name_the_file_lacks() {
    let ws = Workspace::new();
    let endpoint = FakeEndpoint::start();
    keys_file(&ws, &endpoint, "\"messages\"");
    let host = endpoint.host();

    let other_api = run_on(&ws, &format!("{host}/zai/glm-5.3@responses"), "logs", &[]);
    assert_eq!(other_api.code, 1, "{}", other_api.stderr);
    assert!(other_api.stderr.contains(&format!("{host} serves the messages API, not responses")), "{}", other_api.stderr);

    let unknown = run_on(&ws, "elsewhere.example.com/zai/glm-5.3", "logs", &[]);
    assert_eq!(unknown.code, 1, "{}", unknown.stderr);
    assert!(unknown.stderr.contains("has no endpoint for elsewhere.example.com"), "{}", unknown.stderr);

    let bad_key = run_on(&ws, &format!("{host}/zai/glm-5.3"), "logs", &["--key", "fake-gateway=lab"]);
    assert_eq!(bad_key.code, 1, "{}", bad_key.stderr);
    assert!(bad_key.stderr.contains(&format!("{host} has no key called lab (its keys are pass, standard)")), "{}", bad_key.stderr);

    let native = run_on(&ws, &format!("{host}/zai/glm-5.3"), "logs", &["--profile", "native"]);
    assert_eq!(native.code, 1, "{}", native.stderr);
    assert!(native.stderr.contains("is on a custom endpoint") && native.stderr.contains("--profile neutral"), "{}", native.stderr);

    let level = run_on(&ws, &format!("{host}/zai/glm-5.3"), "logs", &["--reasoning", "high"]);
    assert_eq!(level.code, 1, "{}", level.stderr);
    assert!(level.stderr.contains("so it can only run at default"), "{}", level.stderr);
    let unnamed = run_on(&ws, &format!("{host}/zai/glm-5.3"), "logs", &["--reasoning", "sonnet-5-5=high"]);
    assert!(unnamed.code == 1 && unnamed.stderr.contains("--reasoning names sonnet-5-5, which the run doesn't"), "{}", unnamed.stderr);

    // Live, a neutral run's searches need Brave's own results, which keyless search doesn't give.
    let env = recall();
    let live = run(ws.mirage().arg("run").arg(env.path()).args(["-m", &format!("{host}/zai/glm-5.3"), "--judge", "haiku-5-5", "--snapshot-dir", "snaps"]).env("MIRAGE_SEARCH", "keyless"));
    assert_eq!(live.code, 1, "{}", live.stderr);
    assert!(live.stderr.contains("runs on the neutral profile, whose brave_search shows Brave's own results") && live.stderr.contains("MIRAGE_SEARCH=brave"), "{}", live.stderr);

    let bad_api = run(ws.mirage().arg("run").arg(recall().path()).args(["-m", &format!("{host}/zai/glm-5.3@response")]));
    assert_eq!(bad_api.code, 2, "{}", bad_api.stderr);
    assert!(bad_api.stderr.contains("no route is called @response"), "{}", bad_api.stderr);
    assert!(endpoint.requests.lock().unwrap().is_empty(), "nothing was called");
}

#[test]
fn a_judge_on_an_endpoint_is_reported_apart_by_its_api_and_takes_a_short_name_in_an_export() {
    let ws = Workspace::new();
    let (api, endpoint) = (FakeApi::start(), FakeEndpoint::start());
    keys_file(&ws, &endpoint, "[\"messages\", \"responses\"]");
    let env = recall();
    let judged = |dir: &str, judge: &str| {
        run(ws.mirage_on(&api).arg("run").arg(env.path()).args(["-m", "haiku-5-5", "--judge", judge, "--epochs", "1", "--offline", "--snapshot-dir", "snaps", "--log-dir", dir])).ok();
        std::fs::read_dir(ws.path().join(dir)).unwrap().next().unwrap().unwrap().path()
    };
    let logs = [judged("messages", "fake-gateway/judge"), judged("responses", "fake-gateway/judge@responses")];
    let report = run(ws.mirage().arg("report").args(&logs)).ok();
    let rows: Vec<&str> = report.stdout.lines().filter(|l| l.starts_with("recall")).collect();
    assert_eq!(rows.len(), 2, "{}", report.stdout);
    assert!(rows.iter().any(|r| r.contains("judged over the responses API")), "{}", report.stdout);

    let id = run(ws.mirage_on(&api).args(["chat", "--offline", "--snapshot-dir", "snaps", "new"]).arg(env.path()).args(["-m", "haiku-5-5"])).ok().stdout.trim().to_owned();
    run(ws.mirage_on(&api).args(["chat", "--offline", "--snapshot-dir", "snaps", "send", &id])).ok();
    let before = endpoint.requests.lock().unwrap().len();
    run(ws.mirage().args(["chat", "--offline", "--snapshot-dir", "snaps", "export", &id, "--log-dir", "export", "--judge", "fake-gateway/judge"])).ok();
    assert!(endpoint.requests.lock().unwrap().len() > before, "the export was judged on the endpoint");
}
