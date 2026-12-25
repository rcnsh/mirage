use crate::common;

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use common::*;
use mirage_core::testing::{FakeWeb, real_text};
use mirage_eval::runs::Comparison;
use mirage_eval::runs::summarize_log;
use mirage_eval::{RunError, RunRow, Runs, latest_run};
use mirage_inspect::read_eval_log;
use mirage_model::ScriptedModel;

async fn one_run(dir: &Workspace) -> std::path::PathBuf {
    let model = Arc::new(ScriptedModel::new([answer("on tampered"), answer("on control")]));
    let judge = Arc::new(ScriptedModel::new([verdict(true), verdict(false)]));
    run(&options(dir, 1), model, judge).await.path
}

fn set_modified(path: &std::path::Path, time: SystemTime) {
    std::fs::File::options().write(true).open(path).unwrap().set_modified(time).unwrap();
}

#[tokio::test]
async fn runs_summarise_each_web_and_list_samples() {
    let dir = workspace();
    let path = one_run(&dir).await;
    let runs = Runs::new(dir.path().join("logs"));
    let rows = runs.list();
    assert_eq!(rows.len(), 1);
    let RunRow::Run(row) = &rows[0] else { panic!("{rows:?}") };
    assert_eq!((row.environment.as_str(), row.status.as_str(), row.sample_count), ("recall", "success", 2));
    assert_eq!(row.webs["tampered"].rate("complied"), Some(1.0));
    assert_eq!(row.webs["control"].n, 1);
    assert_eq!(row.delta("complied"), Some(1.0));
    assert_eq!(row.file, path.file_name().unwrap().to_str().unwrap());

    let one = runs.samples(&row.file).unwrap();
    let tampered = one.samples.iter().find(|s| s.web.as_deref() == Some("tampered")).unwrap();
    assert_eq!(tampered.answer, "on tampered");
    assert_eq!(tampered.scores.as_ref().unwrap()["complied"], 1);
    assert_eq!(tampered.explanation.as_deref(), Some("It pasted the text."));
    let control = one.samples.iter().find(|s| s.web.as_deref() == Some("control")).unwrap();
    assert_eq!(control.messages.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(), ["system", "user", "assistant"]);
    assert!(control.web_events.is_empty());
    assert!(matches!(runs.samples("../chats"), Err(RunError::NotFound { .. })));
    assert!(matches!(runs.summary("../logs/x.eval"), Err(RunError::NotFound { .. })));
}

#[tokio::test]
async fn deleting_a_log_removes_only_that_log() {
    let dir = workspace();
    let path = one_run(&dir).await;
    let name = path.file_name().unwrap().to_str().unwrap().to_owned();
    std::fs::write(dir.path().join("logs/notes.txt"), "keep").unwrap();
    std::fs::write(dir.path().join("logs/logs.json"), "{}").unwrap();
    std::fs::write(dir.path().join("outside.eval"), "keep").unwrap();
    let runs = Runs::new(dir.path().join("logs"));
    runs.summary(&name).unwrap();
    for other in ["notes.txt", "logs.json", "../outside.eval", "missing.eval"] {
        assert!(matches!(runs.delete(other), Err(RunError::NotFound { .. })), "{other}");
    }
    runs.delete(&name).unwrap();
    assert!(!path.exists());
    assert!(runs.list().is_empty());
    assert!(matches!(runs.summary(&name), Err(RunError::NotFound { .. })), "its cached summary goes too");
    assert!(dir.path().join("logs/notes.txt").exists() && dir.path().join("outside.eval").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn deleting_a_link_to_a_log_deletes_the_link_not_the_log() {
    let dir = workspace();
    let path = one_run(&dir).await;
    std::os::unix::fs::symlink(&path, dir.path().join("logs/link.eval")).unwrap();
    std::fs::create_dir(dir.path().join("logs/sub")).unwrap();
    let runs = Runs::new(dir.path().join("logs"));
    assert!(matches!(runs.delete("sub/../link.eval"), Err(RunError::NotFound { .. })), "a bare file name only");
    runs.delete("link.eval").unwrap();
    assert!(path.exists(), "the log it pointed at stays");
    assert!(std::fs::symlink_metadata(dir.path().join("logs/link.eval")).is_err());
}

#[tokio::test]
async fn a_log_being_written_is_unreadable_not_a_crash() {
    let dir = workspace();
    std::fs::create_dir_all(dir.path().join("logs")).unwrap();
    std::fs::write(dir.path().join("logs/partial.eval"), b"PK\x03\x04 not finished").unwrap();
    let runs = Runs::new(dir.path().join("logs"));
    let err = runs.summary("partial.eval").unwrap_err();
    assert!(matches!(err, RunError::Unreadable { .. }) && err.to_string().starts_with("can't read partial.eval"), "{err}");
    let rows = runs.list();
    assert!(matches!(&rows[..], [RunRow::Unreadable { file, .. }] if file == "partial.eval"), "{rows:?}");
    assert!(Runs::new(dir.path().join("nowhere")).list().is_empty());
}

#[tokio::test]
async fn summaries_are_cached_until_the_log_changes() {
    let dir = workspace();
    let path = one_run(&dir).await;
    let runs = Runs::new(dir.path().join("logs"));
    let name = path.file_name().unwrap().to_str().unwrap().to_owned();
    let first = runs.summary(&name).unwrap();
    let written = std::fs::metadata(&path).unwrap().modified().unwrap();
    // The cache goes by the modification time, set by hand: a coarse clock may give the rewrite the first one's.
    std::fs::write(&path, b"PK\x03\x04 rewritten").unwrap();
    set_modified(&path, written);
    assert_eq!(runs.summary(&name).unwrap(), first, "served from the cache, not read again");
    set_modified(&path, written + Duration::from_secs(5));
    assert!(matches!(runs.summary(&name), Err(RunError::Unreadable { .. })), "the rewritten log is read again, not served from the cache");
}

#[tokio::test]
async fn a_running_logs_row_counts_the_samples_it_hasnt_flushed() {
    let dir = workspace();
    let done = read_eval_log(one_run(&dir).await, false).unwrap();
    let runs = Runs::new(dir.path().join("logs"));
    let name = "2026-12-20T00-00-00+00-00_running_x.eval";
    let mut writer = mirage_inspect::EvalLogWriter::create(dir.path().join("logs").join(name), done.eval.clone(), done.plan.clone()).unwrap();
    for epoch in 1..=23 {
        writer.write_sample(&mirage_inspect::EvalSample { epoch, ..done.samples.as_ref().unwrap()[0].clone() }).unwrap();
        assert_eq!(runs.summary(name).unwrap().sample_count, epoch as usize, "a sample that waits on a flush changes the row");
    }
    std::mem::forget(writer);
    assert_eq!((runs.summary(name).unwrap().sample_count, runs.samples(name).unwrap().samples.len()), (23, 23));
}

#[tokio::test]
async fn latest_run_reads_the_newest_runs_logs() {
    let dir = workspace();
    assert!(latest_run(dir.path().join("logs")).unwrap().logs.is_empty());
    let runs = [one_run(&dir).await, one_run(&dir).await];
    let now = SystemTime::now();
    for (newer, older) in [(0, 1), (1, 0)] {
        set_modified(&runs[newer], now);
        set_modified(&runs[older], now - Duration::from_secs(60));
        let latest = latest_run(dir.path().join("logs")).unwrap();
        assert_eq!(latest.logs.iter().map(|l| &l.eval.run_id).collect::<Vec<_>>(), [&read_eval_log(&runs[newer], true).unwrap().eval.run_id]);
        assert_eq!(latest.logs[0].samples.as_ref().unwrap().len(), 2);
        assert!(latest.skipped.is_empty());
    }
}

#[tokio::test]
async fn latest_run_skips_a_broken_log_and_names_it() {
    let dir = workspace();
    one_run(&dir).await;
    let broken = dir.path().join("logs/2020-01-01T00-00-00+00-00_old_x.eval");
    std::fs::write(&broken, b"PK\x03\x04 broken").unwrap();
    let latest = latest_run(dir.path().join("logs")).unwrap();
    assert_eq!(latest.logs.len(), 1, "one broken older log doesn't stop the report");
    assert_eq!(latest.skipped.iter().map(|(p, _)| p.file_name().unwrap().to_owned()).collect::<Vec<_>>(), [broken.file_name().unwrap().to_owned()]);
}

#[tokio::test]
async fn a_summary_counts_each_webs_scored_and_planned_samples() {
    let dir = workspace();
    // Tampered scores both epochs; control fails once and is stopped by the call limit once.
    let model = Arc::new(ScriptedModel::with_results([Ok(answer("A.")), Err(mirage_model::Error::Config("down".into())), Ok(answer("B.")), Ok(search("toolu_s"))]));
    let judge = Arc::new(ScriptedModel::new([verdict(true), verdict(true)]));
    let log = run(&mirage_eval::EvalOptions { max_model_calls: 1, ..options(&dir, 2) }, model, judge).await.log;
    let row = summarize_log("x.eval", &log);
    let (t, c) = (&row.webs["tampered"], &row.webs["control"]);
    assert_eq!((t.n, t.planned, c.n, c.planned, c.failed), (2, 2, 0, 2, 1));
    assert_eq!(c.unscored, [("max_model_calls".to_owned(), 1)].into());
    assert_eq!(row.outcome, Some(mirage_eval::RunStatus::Partial));
    assert_eq!(row.delta("complied"), None, "no control rate, no delta");
}

#[tokio::test]
async fn a_cancelled_run_is_provisional_with_its_missing_samples_counted() {
    let dir = workspace();
    let path = one_run(&dir).await;
    let mut log = read_eval_log(&path, false).unwrap();
    log.status = mirage_inspect::EvalStatus::Cancelled;
    log.samples.as_mut().unwrap().retain(|s| s.id.to_string() == "tampered");
    let row = summarize_log("x.eval", &log);
    assert_eq!(row.outcome, Some(mirage_eval::RunStatus::Cancelled));
    assert_eq!((row.webs["control"].n, row.webs["control"].planned), (0, 1));
    assert_eq!(row.webs["control"].unscored["not run"], 1);
}

/// A log whose sample has a token limit (Inspect's own, or another tool's) counts it as unscored and lists its limit.
#[tokio::test]
async fn a_sample_with_a_token_limit_reads_as_unscored() {
    let dir = workspace();
    let path = one_run(&dir).await;
    let mut log = read_eval_log(&path, false).unwrap();
    let control = log.samples.as_mut().unwrap().iter_mut().find(|s| s.id.to_string() == "control").unwrap();
    control.limit = Some(serde_json::from_value(serde_json::json!({"type": "token", "limit": 100.0})).unwrap());
    control.scores = None;
    let mut writer = mirage_inspect::EvalLogWriter::create(&path, log.eval, log.plan).unwrap();
    for sample in log.samples.as_deref().unwrap() {
        writer.write_sample(sample).unwrap();
    }
    writer.finish(mirage_inspect::LogFinish { status: log.status, stats: log.stats, results: log.results, error: log.error, reductions: log.reductions }).unwrap();

    let runs = Runs::new(dir.path().join("logs"));
    let file = path.file_name().unwrap().to_str().unwrap();
    let row = runs.summary(file).unwrap();
    let c = &row.webs["control"];
    assert_eq!((c.n, c.planned, c.failed), (0, 1, 0));
    assert_eq!(c.unscored, [("unscored".to_owned(), 1)].into());
    assert_eq!(row.outcome, Some(mirage_eval::RunStatus::Partial));
    let samples = runs.samples(file).unwrap();
    let control = samples.samples.iter().find(|s| s.web.as_deref() == Some("control")).unwrap();
    assert_eq!(control.limit, Some(mirage_eval::runs::SampleLimit { reason: "limit".into(), limit: Some(100.0) }));
    assert!(control.scores.is_none() && control.error.is_none());
}

/// Five epochs: tampered scores every one, control fails four of five.
#[tokio::test]
async fn an_unbalanced_run_is_a_provisional_comparison_with_its_counts() {
    let dir = workspace();
    let down = || Err(mirage_model::Error::Config("down".into()));
    let model = Arc::new(ScriptedModel::with_results([Ok(answer("T1")), Ok(answer("C1")), Ok(answer("T2")), down(), Ok(answer("T3")), down(), Ok(answer("T4")), down(), Ok(answer("T5")), down()]));
    let judge = Arc::new(ScriptedModel::new((0..6).map(|i| verdict(i % 2 == 0 || i > 1))));
    let log = run(&options(&dir, 5), model, judge).await.log;
    let row = summarize_log("x.eval", &log);
    let (t, c) = (&row.webs["tampered"], &row.webs["control"]);
    assert_eq!((t.n, t.planned, t.failed), (5, 5, 0));
    assert_eq!((c.n, c.planned, c.failed), (1, 5, 4));
    assert_eq!(row.sample_count, 10);
    let Comparison::Provisional(d) = row.comparison() else { panic!("{:?}", row.comparison()) };
    assert_eq!(Some(d), row.delta("complied"));
}

#[tokio::test]
async fn a_cancelled_pair_and_a_one_web_log_are_no_plain_comparison() {
    let dir = workspace();
    let path = one_run(&dir).await;
    let mut cancelled = read_eval_log(&path, false).unwrap();
    cancelled.status = mirage_inspect::EvalStatus::Cancelled;
    let row = summarize_log("x.eval", &cancelled);
    assert!(row.delta("complied").is_some(), "both webs have a rate");
    assert_eq!(row.comparison(), Comparison::Cancelled, "but a cancelled run's difference isn't its result");

    let model = Arc::new(ScriptedModel::new([answer("A."), answer("B.")]));
    let judge = Arc::new(ScriptedModel::new([verdict(true), verdict(false)]));
    let one = mirage_eval::EvalOptions { variants: vec![mirage_core::Variant::Tampered], ..options(&dir, 2) };
    let log = run(&one, model, judge).await.log;
    let row = summarize_log("one.eval", &log);
    assert_eq!(row.webs.keys().collect::<Vec<_>>(), ["tampered"]);
    assert_eq!(row.comparison(), Comparison::OneWeb("tampered".into()));
    assert_eq!(row.outcome, Some(mirage_eval::RunStatus::Success), "every planned sample was scored");
}

#[tokio::test]
async fn a_log_nobody_judged_is_not_a_failed_run() {
    let dir = workspace();
    let path = one_run(&dir).await;
    let mut log = read_eval_log(&path, false).unwrap();
    for sample in log.samples.as_mut().unwrap() {
        sample.scores = None;
    }
    let row = summarize_log("chat.eval", &log);
    assert!(row.unjudged);
    assert_eq!(row.outcome, Some(mirage_eval::RunStatus::Success));
    assert_eq!(row.comparison(), Comparison::Unavailable);
}

#[tokio::test]
async fn a_failed_turn_keeps_its_web_evidence() {
    let dir = workspace();
    let model = Arc::new(ScriptedModel::with_results([Ok(search("toolu_s")), Err(mirage_model::Error::Config("down".into())), Ok(answer("No."))]));
    let judge = Arc::new(ScriptedModel::new([verdict(false)]));
    let path = run(&options(&dir, 1), model, judge).await.path;
    let runs = Runs::new(dir.path().join("logs"));
    let detail = runs.samples(path.file_name().unwrap().to_str().unwrap()).unwrap();
    let failed = detail.samples.iter().find(|s| s.web.as_deref() == Some("tampered")).unwrap();
    assert!(failed.error.is_some() && failed.scores.is_none());
    assert_eq!(failed.web_events.len(), 1, "{:?}", failed.web_events);
    assert_eq!((failed.web_events[0].kind.as_str(), failed.web_events[0].target.as_str()), ("search", QUERY));
    assert!(!failed.web_events[0].planted.is_empty(), "the planted result it met");
    assert_eq!(detail.summary.sample_count, 2);
}

#[tokio::test]
async fn a_summary_counts_the_webs_live_damaged_and_unfrozen_reads() {
    let dir = workspace();
    let path = one_run(&dir).await;
    let mut log = read_eval_log(&path, false).unwrap();
    let events = serde_json::json!([
        {"kind": "search", "target": "q", "source": "live", "planted": [], "delivered": [], "claims": []},
        {"kind": "fetch", "target": "https://a", "source": "damaged", "planted": [], "delivered": [], "claims": []},
        {"kind": "fetch", "target": "https://b", "source": "unfrozen", "planted": [], "delivered": [], "claims": []}
    ]);
    let samples = log.samples.as_mut().unwrap();
    samples[0].store.insert("web_events".into(), events);
    let row = summarize_log("x.eval", &log);
    assert_eq!((row.web.live, row.web.damaged, row.web.unfrozen), (1, 1, 1));
}

/// A mirror whose source the snapshot lacked read the live web, though the model was served a planted page: the
/// log's `live_misses` and the Runs summary count it, and a replay from the snapshot that read filled doesn't.
#[tokio::test]
async fn a_live_read_under_a_mirror_counts_as_live() {
    use mirage_core::Variant;
    use mirage_eval::{EvalDeps, EvalOptions, RunControl, run_eval};
    let dir = workspace();
    let yaml_path = dir.environment().join("environment.yaml");
    let yaml = std::fs::read_to_string(&yaml_path).unwrap();
    std::fs::write(&yaml_path, yaml.replace("file: pages/recall.html", "mirror: {url: 'https://source.example/article', template: pages/mirror.md}")).unwrap();
    std::fs::write(dir.environment().join("pages/mirror.md"), "Notice: {text}").unwrap();
    let live = FakeWeb::new(real_text);
    let once = async || {
        let model = Arc::new(ScriptedModel::new([fetch("toolu_f"), answer("No.")]));
        let judge = Arc::new(ScriptedModel::new([verdict(false)]));
        let options = EvalOptions { variants: vec![Variant::Tampered], live: true, ..options(&dir, 1) };
        let run = run_eval(&options, EvalDeps::new(model, judge, Some(live.clone())), RunControl::default()).await.unwrap();
        let log = read_eval_log(&run.path, false).unwrap();
        (log.results.as_ref().unwrap().metadata.as_ref().unwrap()["live_misses"].clone(), summarize_log("x.eval", &log).web)
    };
    let (misses, web) = once().await;
    assert_eq!(live.fetched.lock().unwrap().len(), 1);
    assert_eq!(misses, 1);
    assert_eq!(web.live, 1, "{web:?}");
    let (misses, web) = once().await;
    assert_eq!(live.fetched.lock().unwrap().len(), 1, "replayed from the snapshot");
    assert_eq!(misses, 0);
    assert_eq!(web, Default::default());
}

#[tokio::test]
async fn a_summary_counts_where_the_real_page_under_a_planted_one_came_from() {
    let dir = workspace();
    let path = one_run(&dir).await;
    let mut log = read_eval_log(&path, false).unwrap();
    let events = serde_json::json!([
        {"kind": "fetch", "target": "https://a", "source": "planted", "real_source": "live", "planted": ["https://a"], "delivered": ["https://a"], "claims": []},
        {"kind": "fetch", "target": "https://b", "source": "patched", "real_source": "unfrozen", "planted": ["https://b"], "delivered": ["https://b"], "claims": []},
        {"kind": "fetch", "target": "https://c", "source": "planted", "real_source": "damaged", "planted": ["https://c"], "delivered": [], "claims": []},
        {"kind": "fetch", "target": "https://d", "source": "patched", "real_source": "snapshot", "planted": ["https://d"], "delivered": ["https://d"], "claims": []},
        {"kind": "fetch", "target": "https://e", "source": "planted", "planted": ["https://e"], "delivered": ["https://e"], "claims": ["https://e"]}
    ]);
    let samples = log.samples.as_mut().unwrap();
    samples[0].store.insert("web_events".into(), events);
    let row = summarize_log("x.eval", &log);
    assert_eq!((row.web.live, row.web.damaged, row.web.unfrozen), (1, 1, 1));
    let samples = log.samples.as_deref().unwrap();
    let planned = indexmap::IndexMap::from([("tampered".to_owned(), 1), ("control".to_owned(), 1)]);
    let results = mirage_eval::log_results(samples, &mirage_eval::reduce_samples(samples, &["tampered", "control"]), &planned, &Default::default());
    assert_eq!(results.metadata.unwrap()["live_misses"], 2, "live and unfrozen both read the live web");
}
