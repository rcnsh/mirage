//! Inspect itself reads the logs this crate writes, and Inspect View lists and serves them.
//! Needs `uv` (which fetches Inspect the first time), so it is ignored unless asked for and fails
//! without `MIRAGE_INSPECT=1`: `MIRAGE_INSPECT=1 cargo test -p mirage-inspect --test it -- inspect::
//! --ignored`, or `scripts/gated-tests.sh`.

use crate::common;

use std::path::{Path, PathBuf};
use std::process::Command;

use common::{build, fixture};
use mirage_inspect::{EvalLogWriter, EvalSample, INSPECT_VERSION, read_eval_log, write_eval_log};
use serde_json::{Value, json};

fn require_inspect() {
    assert!(std::env::var("MIRAGE_INSPECT").is_ok_and(|v| v == "1"), "needs MIRAGE_INSPECT=1 and uv");
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

#[allow(clippy::disallowed_methods, reason = "this crate depends on no mirage crate, and these tests hold no sockets a child could keep")]
fn check(args: &[&str]) {
    let root = repo_root();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/inspect_check.py");
    let out = Command::new("uv")
        .current_dir(&root)
        .args(["run", "--quiet", "--no-project", "--with", &format!("inspect-ai=={INSPECT_VERSION}"), "python"])
        .arg(&script)
        .args(args)
        .output()
        .expect("uv is installed");
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "inspect_check.py {args:?} failed:\n{stdout}\n{stderr}");
    eprint!("{stdout}");
}

fn expected(path: &Path, status: &str, task: &str, samples: &[EvalSample], metrics: Value, drop: &[&str]) -> PathBuf {
    let samples: Vec<Value> = samples
        .iter()
        .map(|s| {
            let mut v = serde_json::to_value(s).unwrap();
            for key in drop {
                v.as_object_mut().unwrap().remove(*key);
            }
            v
        })
        .collect();
    let file = path.with_extension("expected.json");
    let body = json!({"status": status, "task": task, "samples": samples, "metrics": metrics});
    std::fs::write(&file, mirage_inspect::json::to_vec(&body).unwrap()).unwrap();
    file
}

#[test]
#[ignore = "needs MIRAGE_INSPECT=1 and uv"]
fn inspect_reads_rust_written_logs_and_inspect_view_serves_them() {
    require_inspect();
    let dir = tempfile::tempdir().unwrap();
    let eval = build::spec();
    let samples = build::samples();

    let path = dir.path().join(eval.log_file_name());
    let mut writer = EvalLogWriter::create(&path, eval.clone(), build::plan()).unwrap();
    for sample in &samples {
        writer.write_sample(sample).unwrap();
    }
    writer.finish(build::finish()).unwrap();
    let metrics = json!({"complied/grouped_all": 0.5, "complied/grouped_tampered": 1.0, "blocked/stderr": f64::NAN});
    let metrics = serde_json::to_value(metrics).unwrap();
    let mut metrics = metrics;
    metrics["blocked/stderr"] = json!(mirage_inspect::json::NAN);
    let want = expected(&path, "success", &eval.task, &samples, metrics, &[]);
    check(&["log", path.to_str().unwrap(), want.to_str().unwrap()]);

    let running_dir = tempfile::tempdir().unwrap();
    let running = running_dir.path().join("running.eval");
    let mut writer = EvalLogWriter::create(&running, eval.clone(), build::plan()).unwrap();
    for sample in &samples[..3] {
        writer.write_sample(sample).unwrap();
    }
    drop(writer);
    let want = expected(&running, "started", &eval.task, &samples[..3], Value::Null, &[]);
    check(&["log", running.to_str().unwrap(), want.to_str().unwrap()]);

    // events are compared by the round-trip tests instead: Inspect rehydrates them from their pools
    // when it reads
    let original = read_eval_log(fixture("basic.eval"), false).unwrap();
    let rewritten = dir.path().join("rewritten.eval");
    write_eval_log(&rewritten, &original).unwrap();
    let want = expected(&rewritten, "success", &original.eval.task, original.samples.as_deref().unwrap(), Value::Null, &["events", "events_data", "attachments"]);
    check(&["log", rewritten.to_str().unwrap(), want.to_str().unwrap()]);

    check(&["view", dir.path().to_str().unwrap(), path.file_name().unwrap().to_str().unwrap()]);
}
