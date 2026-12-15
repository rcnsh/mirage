#![allow(dead_code)]

pub mod build;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use mirage_inspect::{EvalLog, EvalLogReader, EvalSample, EvalSampleReductions, EvalSampleSummary, json, read_eval_log, write_eval_log};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

pub fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

pub fn fixture(name: &str) -> PathBuf {
    fixtures().join(name)
}

pub fn fixture_logs() -> Vec<PathBuf> {
    ["basic.eval", "basic.json", "error.eval", "chat-export.eval"].iter().map(|n| fixture(n)).collect()
}

/// Parse `raw` as `T`, write it back, and check nothing changed.
fn same_after_typing<T: DeserializeOwned + Serialize>(raw: &Value, what: &str) {
    let typed: T = serde_json::from_value(raw.clone()).unwrap_or_else(|e| panic!("{what}: {e}"));
    let back = serde_json::to_value(&typed).unwrap();
    if &back != raw {
        panic!("{what} changed on a round trip:\n{}", diff(raw, &back, "$"));
    }
}

/// Every JSON member of a `.eval` log reads into its type and writes back identical.
pub fn assert_members_round_trip(path: &Path) {
    let mut reader = EvalLogReader::open(path).unwrap();
    let names = reader.member_names().to_vec();
    assert!(names.iter().any(|n| n.starts_with("samples/")), "{}: no samples", path.display());
    for name in names {
        let raw: Value = json::from_slice(&reader.member_bytes(&name).unwrap()).unwrap();
        let what = format!("{}: {name}", path.display());
        match name.as_str() {
            "header.json" => same_after_typing::<EvalLog>(&raw, &what),
            "summaries.json" => same_after_typing::<Vec<EvalSampleSummary>>(&raw, &what),
            "reductions.json" => same_after_typing::<Vec<EvalSampleReductions>>(&raw, &what),
            n if n.starts_with("samples/") => same_after_typing::<EvalSample>(&raw, &what),
            n if n.starts_with("_journal/summaries/") => same_after_typing::<Vec<EvalSampleSummary>>(&raw, &what),
            "_journal/start.json" => {
                for key in ["eval", "plan"] {
                    assert!(raw.get(key).is_some(), "{what}: no {key}");
                }
                same_after_typing::<mirage_inspect::EvalSpec>(&raw["eval"], &what);
                same_after_typing::<mirage_inspect::EvalPlan>(&raw["plan"], &what);
            }
            _ => {}
        }
    }
}

/// A `.json` log reads into an `EvalLog` and writes back identical.
pub fn assert_json_log_round_trips(path: &Path) {
    let raw: Value = json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    same_after_typing::<EvalLog>(&raw, &path.display().to_string());
}

/// Read a log, write it as `.eval`, read that, and check the two logs hold the same data. The
/// summaries the writer makes must equal the ones Inspect wrote.
pub fn assert_rewrite_preserves(path: &Path) {
    let original = read_eval_log(path, false).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("copy.eval");
    write_eval_log(&copy, &original).unwrap();
    let reread = read_eval_log(&copy, false).unwrap();
    let (a, b) = (serde_json::to_value(&original).unwrap(), serde_json::to_value(&reread).unwrap());
    if a != b {
        panic!("{} changed when rewritten:\n{}", path.display(), diff(&a, &b, "$"));
    }
    let header = read_eval_log(&copy, true).unwrap();
    assert!(header.samples.is_none());
    assert_eq!(header.results, original.results);

    if path.extension().is_some_and(|e| e == "eval") {
        let theirs = summaries_by_key(&mut EvalLogReader::open(path).unwrap());
        let ours = summaries_by_key(&mut EvalLogReader::open(&copy).unwrap());
        assert!(!theirs.is_empty(), "{}: no summaries", path.display());
        assert_eq!(theirs.keys().collect::<Vec<_>>(), ours.keys().collect::<Vec<_>>(), "{}", path.display());
        for (key, theirs) in &theirs {
            let ours = &ours[key];
            if theirs != ours {
                panic!("{}: summary {key:?} differs from Inspect's:\n{}", path.display(), diff(theirs, ours, "$"));
            }
        }
    }
}

fn summaries_by_key(reader: &mut EvalLogReader) -> BTreeMap<(String, u32), Value> {
    reader.summaries().unwrap().into_iter().map(|s| ((s.id.to_string(), s.epoch), serde_json::to_value(&s).unwrap())).collect()
}

/// The first few paths where two JSON values differ.
pub fn diff(a: &Value, b: &Value, at: &str) -> String {
    let mut out = Vec::new();
    collect_diff(a, b, at, &mut out);
    out.truncate(12);
    out.join("\n")
}

fn collect_diff(a: &Value, b: &Value, at: &str, out: &mut Vec<String>) {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for (k, v) in x {
                match y.get(k) {
                    Some(w) => collect_diff(v, w, &format!("{at}.{k}"), out),
                    None => out.push(format!("{at}.{k}: missing after (was {})", short(v))),
                }
            }
            for (k, w) in y {
                if !x.contains_key(k) {
                    out.push(format!("{at}.{k}: added ({})", short(w)));
                }
            }
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
            for (i, (v, w)) in x.iter().zip(y).enumerate() {
                collect_diff(v, w, &format!("{at}[{i}]"), out);
            }
        }
        _ if a != b => out.push(format!("{at}: {} -> {}", short(a), short(b))),
        _ => {}
    }
}

fn short(v: &Value) -> String {
    let s = v.to_string();
    if s.len() > 160 { format!("{}…", &s[..s.floor_char_boundary(160)]) } else { s }
}
