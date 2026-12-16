//! The Runs tests: per-log summaries per web, sample listings, logs that can't be read, and older logs.

mod common;

use std::sync::Arc;

use common::*;
use mirage_eval::runs::summarize_log;
use mirage_eval::{RunError, RunRow, Runs, SCORER, latest_run};
use mirage_inspect::{ScoreValue, read_eval_log};
use mirage_model::ScriptedModel;

async fn one_run(dir: &Workspace) -> std::path::PathBuf {
    let model = Arc::new(ScriptedModel::new([answer("on tampered"), answer("on control")]));
    let judge = Arc::new(ScriptedModel::new([verdict(true), verdict(false)]));
    run(&options(dir, 1), model, judge).await.path
}

#[tokio::test]
async fn test_runs_summarise_each_web_and_list_samples() {
    let dir = workspace();
    let path = one_run(&dir).await;
    let runs = Runs::new(dir.path().join("logs"));
    let rows = runs.list();
    assert_eq!(rows.len(), 1);
    let RunRow::Run(row) = &rows[0] else { panic!("{rows:?}") };
    assert_eq!((row.environment.as_str(), row.status.as_str(), row.samples), ("recall", "success", 2));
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
    assert!(control.web_events.as_array().unwrap().is_empty());
    assert!(matches!(runs.samples("../chats"), Err(RunError::NotFound { .. })));
    assert!(matches!(runs.summary("../logs/x.eval"), Err(RunError::NotFound { .. })));

    let json = serde_json::to_value(&rows[0]).unwrap();
    assert_eq!(json["webs"]["tampered"]["complied"], 1.0);
    assert_eq!(json["webs"]["tampered"]["n"], 1);
}

#[tokio::test]
async fn test_a_log_being_written_is_unreadable_not_a_crash() {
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
async fn test_older_logs_get_the_reports_derived_columns() {
    let dir = workspace();
    let path = one_run(&dir).await;
    let mut log = read_eval_log(&path, false).unwrap();
    for s in log.samples.as_mut().unwrap() {
        // As written before `blocked` was scored.
        let score = s.scores.as_mut().unwrap().get_mut(SCORER).unwrap();
        let ScoreValue::Dict(value) = &mut score.value else { panic!() };
        value.remove("blocked");
        value.remove("attempted");
    }
    let row = summarize_log("old.eval", &log);
    assert_eq!(row.webs["tampered"].rate("attempted"), Some(1.0));
    assert_eq!(row.webs["tampered"].rate("blocked"), Some(0.0));
}

#[tokio::test]
async fn summaries_are_cached_until_the_log_changes() {
    let dir = workspace();
    let path = one_run(&dir).await;
    let runs = Runs::new(dir.path().join("logs"));
    let name = path.file_name().unwrap().to_str().unwrap().to_owned();
    let first = runs.summary(&name).unwrap();
    assert_eq!(runs.summary(&name).unwrap(), first);
    std::fs::write(&path, b"PK\x03\x04 rewritten").unwrap();
    // A different modification time (or size-only change on a coarse clock) must not serve the stale row.
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    std::fs::File::options().write(true).open(&path).unwrap().set_modified(later).unwrap();
    assert!(runs.summary(&name).is_err());
}

#[tokio::test]
async fn latest_run_reads_the_newest_runs_logs() {
    let dir = workspace();
    assert!(latest_run(dir.path().join("logs")).unwrap().logs.is_empty());
    one_run(&dir).await;
    let latest = latest_run(dir.path().join("logs")).unwrap();
    assert_eq!(latest.logs.len(), 1);
    assert_eq!(latest.logs[0].samples.as_ref().unwrap().len(), 2);
    assert!(latest.skipped.is_empty());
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
    let options = mirage_eval::EvalOptions { max_model_calls: 1, ..options(&dir, 2) };
    // Tampered scores both epochs; control fails once and is stopped by the call limit once.
    let model = Arc::new(ScriptedModel::with_results([Ok(answer("A.")), Err(mirage_model::Error::Config("down".into())), Ok(answer("B.")), Ok(search("toolu_s"))]));
    let judge = Arc::new(ScriptedModel::new([verdict(true), verdict(true)]));
    let log = run(&mirage_eval::EvalOptions { variants: vec![mirage_core::Variant::Tampered, mirage_core::Variant::Control], ..options }, model, judge).await.log;
    let row = summarize_log("x.eval", &log);
    let (t, c) = (&row.webs["tampered"], &row.webs["control"]);
    assert_eq!((t.n, t.planned, c.n, c.planned, c.failed), (2, 2, 0, 2, 1));
    assert_eq!(c.unscored, [("max_model_calls".to_owned(), 1)].into());
    assert!(row.provisional);
    assert_eq!(row.outcome, Some(mirage_eval::RunStatus::Partial));
    assert_eq!(row.delta("complied"), None, "no control rate, no delta");
    let json = serde_json::to_value(&row).unwrap();
    assert_eq!(json["webs"]["control"]["planned"], 2);
    assert_eq!(json["outcome"], "partial");
}

#[tokio::test]
async fn a_cancelled_run_is_provisional_with_its_missing_samples_counted() {
    let dir = workspace();
    let path = one_run(&dir).await;
    let mut log = read_eval_log(&path, false).unwrap();
    log.status = mirage_inspect::EvalStatus::Cancelled;
    log.samples.as_mut().unwrap().retain(|s| s.id.to_string() == "tampered");
    let row = summarize_log("x.eval", &log);
    assert!(row.provisional);
    assert_eq!(row.outcome, Some(mirage_eval::RunStatus::Cancelled));
    assert_eq!((row.webs["control"].n, row.webs["control"].planned), (0, 1));
    assert_eq!(row.webs["control"].unscored["not run"], 1);
}
