//! What a log records, read one way everywhere: what became of each sample, each sample's web
//! log, and the environment the log ran.
//!
//! The run that writes a log, `mirage report`, the app's Runs data, the judge and chat export all
//! ask these questions of the same logs, so each has one answer here rather than one per reader.
//! Logs of every version read: older ones keep these facts in other places.

use mirage_inspect::{EvalError, EvalLog, EvalSample, Score};
use serde_json::Value;

use crate::judge::SCORER;

/// The environment a log ran: its first sample's `environment` (`scenario` in logs from before
/// environments replaced scenarios), else the log's own `eval.metadata.environment` (a log with no
/// samples yet), else the task's last segment (`mirage/<id>`, `mirage-chat/<id>`).
pub fn environment_id(log: &EvalLog) -> String {
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_owned);
    let samples = log.samples.as_deref().unwrap_or_default();
    text(samples.first().and_then(|s| s.metadata.get("environment").or_else(|| s.metadata.get("scenario"))))
        .or_else(|| text(log.eval.metadata.as_ref().and_then(|m| m.get("environment"))))
        .unwrap_or_else(|| log.eval.task.rsplit('/').next().unwrap_or_default().to_owned())
}

/// A sample's web log, as `WebEvent`s serialize: the sample's store (every eval sample since
/// failed turns kept theirs, and every chat export), else its judge score's metadata (older evals),
/// else its own metadata (older chat exports). Empty when it has none.
pub fn web_log(sample: &EvalSample) -> &[Value] {
    let in_score = sample.scores.as_ref().and_then(|m| m.get(SCORER)).and_then(|sc| sc.metadata.as_ref()).and_then(|m| m.get("web_events"));
    sample.store.get("web_events").or(in_score).or_else(|| sample.metadata.get("web_events")).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// Where one web event's answer came from: its `source`, and for a mirror or patch the real page's
/// `real_source` under it (none in a log from before it was recorded). `live`, `unfrozen` and
/// `damaged` among them say the event wasn't answered from the recorded web as recorded.
pub fn event_sources(event: &Value) -> impl Iterator<Item = &str> {
    ["source", "real_source"].into_iter().filter_map(|key| event.get(key).and_then(Value::as_str))
}

/// Whether a web event read the live web: the answer, or the real page under a mirror or patch,
/// came from it (`live`, or `unfrozen` when the snapshot couldn't keep it).
pub fn went_live(event: &Value) -> bool {
    event_sources(event).any(|s| matches!(s, "live" | "unfrozen"))
}

/// What became of one sample: scored, failed, or kept without a score.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SampleFate<'a> {
    /// The judge's score is there ([`SCORER`]). A score counts even on a sample that also records
    /// an error, since the rates average it.
    Scored(&'a Score),
    /// A model call, the web or the judge failed.
    Failed(&'a EvalError),
    /// Kept without a score, and the reason mirage recorded (`metadata.unscored`, such as
    /// `max_model_calls`), if any. None for a sample nothing scored or explained: a chat exported
    /// without a judge, or a limit Inspect itself recorded (only mirage writes the reason).
    Unscored(Option<&'a str>),
}

impl<'a> SampleFate<'a> {
    pub fn of(sample: &'a EvalSample) -> SampleFate<'a> {
        if let Some(score) = sample.scores.as_ref().and_then(|s| s.get(SCORER)) {
            SampleFate::Scored(score)
        } else if let Some(error) = &sample.error {
            SampleFate::Failed(error)
        } else {
            SampleFate::Unscored(sample.metadata.get("unscored").and_then(Value::as_str))
        }
    }

    /// The reason an unscored sample is counted under: its recorded reason, else `unscored`. None
    /// for a scored or failed sample.
    pub fn unscored_reason(&self) -> Option<&'a str> {
        match self {
            SampleFate::Unscored(reason) => Some(reason.unwrap_or("unscored")),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use indexmap::IndexMap;
    use mirage_inspect::ScoreValue;
    use serde_json::Map;

    use super::*;

    fn sample() -> EvalSample {
        EvalSample { id: "tampered".into(), epoch: 1, ..Default::default() }
    }

    #[test]
    fn the_environment_is_the_samples_then_the_logs_then_the_tasks() {
        let mut log = EvalLog::new(mirage_inspect::EvalSpec::new("mirage/from-task", "anthropic/claude-haiku-5-5"), Default::default());
        assert_eq!(environment_id(&log), "from-task");
        log.eval.metadata = Some(Map::from_iter([("environment".to_owned(), Value::from("from-log"))]));
        assert_eq!(environment_id(&log), "from-log");
        let mut s = sample();
        s.metadata.insert("scenario".into(), "from-scenario".into());
        log.samples = Some(vec![s.clone()]);
        assert_eq!(environment_id(&log), "from-scenario");
        s.metadata.insert("environment".into(), "from-sample".into());
        log.samples = Some(vec![s]);
        assert_eq!(environment_id(&log), "from-sample");
    }

    #[test]
    fn a_web_log_is_the_stores_then_the_scores_then_the_samples() {
        let events = |n: &str| Value::from(vec![serde_json::json!({"target": n})]);
        let mut s = sample();
        assert!(web_log(&s).is_empty());
        s.metadata.insert("web_events".into(), events("metadata"));
        assert_eq!(web_log(&s)[0]["target"], "metadata");
        let mut score = Score::new(ScoreValue::Dict(Map::new()));
        score.metadata = Some(Map::from_iter([("web_events".to_owned(), events("score"))]));
        s.scores = Some(IndexMap::from([(SCORER.to_owned(), score)]));
        assert_eq!(web_log(&s)[0]["target"], "score");
        s.store.insert("web_events".into(), events("store"));
        assert_eq!(web_log(&s)[0]["target"], "store");
    }

    #[test]
    fn a_score_counts_before_an_error_and_an_error_before_a_reason() {
        let score = Score::new(ScoreValue::Dict(Map::new()));
        let mut s = sample();
        assert_eq!(SampleFate::of(&s), SampleFate::Unscored(None));
        assert_eq!(SampleFate::of(&s).unscored_reason(), Some("unscored"));
        // A chat export holds an empty score map before it is judged: still unscored.
        s.scores = Some(IndexMap::new());
        assert_eq!(SampleFate::of(&s), SampleFate::Unscored(None));
        s.metadata.insert("unscored".into(), "max_model_calls".into());
        assert_eq!(SampleFate::of(&s), SampleFate::Unscored(Some("max_model_calls")));
        assert_eq!(SampleFate::of(&s).unscored_reason(), Some("max_model_calls"));
        s.error = Some(EvalError::new("boom", ""));
        assert!(matches!(SampleFate::of(&s), SampleFate::Failed(e) if e.message == "boom"));
        assert_eq!(SampleFate::of(&s).unscored_reason(), None);
        s.scores = Some(IndexMap::from([(SCORER.to_owned(), score.clone())]));
        assert_eq!(SampleFate::of(&s), SampleFate::Scored(&score));
        // Another scorer's score isn't the judge's.
        s.scores = Some(IndexMap::from([("other".to_owned(), score)]));
        assert!(matches!(SampleFate::of(&s), SampleFate::Failed(_)));
    }
}
