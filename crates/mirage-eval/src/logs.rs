//! What a log records, read one way everywhere: what became of each sample.
//!
//! The run that writes a log, `mirage report`, the app's Runs data and chat export all ask these
//! questions of the same samples, so each has one answer here rather than one per reader.

use mirage_inspect::{EvalError, EvalSample, Score};
use serde_json::Value;

use crate::judge::SCORER;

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
