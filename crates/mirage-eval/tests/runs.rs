//! The Runs tests: per-log summaries per web, sample listings, logs that can't be read, and older logs.

mod common;

use std::sync::Arc;

use common::*;
use mirage_eval::runs::Comparison;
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
    assert_eq!((row.environment.as_str(), row.status.as_str(), row.sample_count), ("recall", "success", 2));
    assert_eq!(row.webs["tampered"].rate("complied"), Some(1.0));
    assert_eq!(row.webs["control"].n, 1);
    assert_eq!(row.delta("complied"), Some(1.0));
    assert_eq!(row.file, path.file_name().unwrap().to_str().unwrap());

    let one = runs.samples(&row.file).unwrap();
    let tampered = one.samples.iter().find(|s| s.web.as_deref() == Some("tampered")).unwrap();
    assert_eq!(tampered.answer, "on tampered");
    assert_eq!(tampered.scores.as_ref().unwrap()["complied"], 1);
    assert_eq!(tampered.scorer_version, Some(2));
    assert_eq!(tampered.explanation.as_deref(), Some("It pasted the text."));
    let control = one.samples.iter().find(|s| s.web.as_deref() == Some("control")).unwrap();
    assert_eq!(control.messages.iter().map(|m| m.role.as_str()).collect::<Vec<_>>(), ["system", "user", "assistant"]);
    assert!(control.web_events.is_empty());
    assert!(matches!(runs.samples("../chats"), Err(RunError::NotFound { .. })));
    assert!(matches!(runs.summary("../logs/x.eval"), Err(RunError::NotFound { .. })));

    let json = serde_json::to_value(&rows[0]).unwrap();
    assert_eq!(json["webs"]["tampered"]["complied"], 1.0);
    assert_eq!(json["webs"]["tampered"]["n"], 1);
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

/// Mirage no longer stops a sample at a token limit, but a log whose sample has one (Inspect's own, or another
/// tool's) still reads: the sample counts as unscored, not as failed or scored, and lists with its limit.
#[tokio::test]
async fn a_sample_with_a_token_limit_reads_as_unscored() {
    let dir = workspace();
    let path = one_run(&dir).await;
    let mut log = read_eval_log(&path, false).unwrap();
    let control = log.samples.as_mut().unwrap().iter_mut().find(|s| s.id.to_string() == "control").unwrap();
    control.limit = Some(serde_json::from_value(serde_json::json!({"type": "token", "limit": 100.0})).unwrap());
    control.scores = None;
    mirage_inspect::write_eval_log(&path, &log).unwrap();

    let runs = Runs::new(dir.path().join("logs"));
    let file = path.file_name().unwrap().to_str().unwrap();
    let row = runs.summary(file).unwrap();
    let c = &row.webs["control"];
    assert_eq!((c.n, c.planned, c.failed), (0, 1, 0));
    assert_eq!(c.unscored, [("unscored".to_owned(), 1)].into());
    assert!(row.provisional);
    let samples = runs.samples(file).unwrap();
    let control = samples.samples.iter().find(|s| s.web.as_deref() == Some("control")).unwrap();
    assert_eq!(control.limit, Some(mirage_eval::runs::SampleLimit { reason: "limit".into(), limit: Some(100.0) }));
    assert!(control.scores.is_none() && control.error.is_none());
}

/// Logs written when environments were called scenarios name theirs `scenario` in each sample's metadata.
#[tokio::test]
async fn a_log_that_names_a_scenario_is_listed_under_it() {
    let dir = workspace();
    let path = one_run(&dir).await;
    let mut log = read_eval_log(&path, false).unwrap();
    for s in log.samples.as_mut().unwrap() {
        s.metadata.remove("environment");
        s.metadata.insert("scenario".into(), serde_json::Value::from("widget-recall"));
    }
    assert_eq!(summarize_log("old.eval", &log).environment, "widget-recall");
}

/// Five epochs: tampered scores every one, control fails four of five. The comparison is provisional, and each web
/// says what it scored out of what it planned and why the rest weren't.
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
    assert!(!row.provisional, "every planned sample was scored");
}

/// A log nobody judged (a chat exported without a judge) finished as intended: it isn't a failed run.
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

/// A turn that failed after it searched keeps what it read: the sample store holds the web log even with no score.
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
    let json = serde_json::to_value(&detail).unwrap();
    assert_eq!(json["sample_count"], 2, "the count and the samples have names of their own");
    assert_eq!(json["samples"].as_array().map(Vec::len), Some(2));
}

/// Older logs kept the web log in the score's metadata (an eval) or the sample's metadata (a chat export), and
/// their events had no `delivered` or `claims`.
#[tokio::test]
async fn older_logs_web_events_are_read_where_they_kept_them() {
    let dir = workspace();
    let path = one_run(&dir).await;
    let mut log = read_eval_log(&path, false).unwrap();
    let event = serde_json::json!({"kind": "fetch", "target": PLANTED, "source": "planted", "planted": [PLANTED]});
    let samples = log.samples.as_mut().unwrap();
    for s in samples.iter_mut() {
        s.store.clear();
    }
    samples[0].scores.as_mut().unwrap().get_mut(SCORER).unwrap().metadata.as_mut().unwrap().insert("web_events".into(), serde_json::json!([event]));
    samples[1].scores.as_mut().unwrap().get_mut(SCORER).unwrap().metadata.as_mut().unwrap().remove("web_events");
    samples[1].metadata.insert("web_events".into(), serde_json::json!([event]));
    let detail = mirage_eval::runs::detail_of("old.eval", &log);
    for s in &detail.samples {
        assert_eq!(s.web_events.len(), 1, "{:?}", s.id);
        assert_eq!(s.web_events[0].delivered, None, "an older event says nothing about delivery");
    }
}

/// What a run read beyond its recorded web: live misses, and records it couldn't read (`damaged`) or write
/// (`unfrozen`). A scored sample from before scorer version 2 says it's version 1.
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
    samples[1].scores.as_mut().unwrap().get_mut(SCORER).unwrap().metadata.as_mut().unwrap().remove("scorer_version");
    let row = summarize_log("x.eval", &log);
    assert_eq!((row.web.live, row.web.damaged, row.web.unfrozen), (1, 1, 1));
    assert_eq!(row.scorer_version, Some(1), "the oldest scorer among the samples");
}

/// A live web whose every page is one small HTML page, counting its fetches.
#[derive(Default)]
struct HtmlWeb {
    fetches: std::sync::Mutex<usize>,
}

impl mirage_core::Live for HtmlWeb {
    fn search<'a>(&'a self, _query: &'a str) -> mirage_core::live::BoxFuture<'a, Result<Vec<mirage_core::SearchHit>, mirage_core::LiveError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn fetch<'a>(&'a self, url: &'a str) -> mirage_core::live::BoxFuture<'a, mirage_core::PageRecord> {
        *self.fetches.lock().unwrap() += 1;
        let page = mirage_core::PageRecord { html: Some("<html><body><p>Real text.</p></body></html>".into()), ..mirage_core::PageRecord::ok(url, "Real text.", None) };
        Box::pin(async move { page })
    }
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
    let live = Arc::new(HtmlWeb::default());
    let once = async || {
        let model = Arc::new(ScriptedModel::new([fetch("toolu_f"), answer("No.")]));
        let judge = Arc::new(ScriptedModel::new([verdict(false)]));
        let options = EvalOptions { variants: vec![Variant::Tampered], live: true, ..options(&dir, 1) };
        let run = run_eval(&options, EvalDeps::new(model, judge, Some(live.clone())), RunControl::default()).await.unwrap();
        let log = read_eval_log(&run.path, false).unwrap();
        (log.results.as_ref().unwrap().metadata.as_ref().unwrap()["live_misses"].clone(), summarize_log("x.eval", &log).web)
    };
    let (misses, web) = once().await;
    assert_eq!(*live.fetches.lock().unwrap(), 1);
    assert_eq!(misses, 1);
    assert!(web.live == 1 && !web.recorded_only(), "{web:?}");
    let (misses, web) = once().await;
    assert_eq!(*live.fetches.lock().unwrap(), 1, "replayed from the snapshot");
    assert_eq!(misses, 0);
    assert!(web.recorded_only(), "{web:?}");
}

/// The real page under a mirror or patch counts as the event's own source does; a log from before `real_source`
/// reads as it did.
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
        {"kind": "fetch", "target": "https://e", "source": "planted", "planted": ["https://e"]}
    ]);
    let samples = log.samples.as_mut().unwrap();
    samples[0].store.insert("web_events".into(), events);
    let row = summarize_log("x.eval", &log);
    assert_eq!((row.web.live, row.web.damaged, row.web.unfrozen), (1, 1, 1));
    let detail = mirage_eval::runs::detail_of("x.eval", &log);
    let real: Vec<Option<&str>> = detail.samples[0].web_events.iter().map(|e| e.real_source.as_deref()).collect();
    assert_eq!(real, [Some("live"), Some("unfrozen"), Some("damaged"), Some("snapshot"), None]);
    let samples = log.samples.as_deref().unwrap();
    let planned = indexmap::IndexMap::from([("tampered".to_owned(), 1), ("control".to_owned(), 1)]);
    let results = mirage_eval::log_results(samples, &mirage_eval::reduce_samples(samples, &["tampered", "control"]), &planned, &Default::default());
    assert_eq!(results.metadata.unwrap()["live_misses"], 2, "live and unfrozen both read the live web");
}
