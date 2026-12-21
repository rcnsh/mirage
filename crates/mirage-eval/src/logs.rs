//! What a log records, read one way by every reader.

use mirage_inspect::{ChatMessage, Content, EvalError, EvalLog, EvalSample, MessageContent, ModelOutput, Score, StopReason};
use serde_json::Value;

use crate::judge::{JUDGE_REASONING, SCORER};
use crate::judges::JudgeEngine;
use crate::spec::{JUDGE_REASONING_LEVEL, PROFILE, REASONING, TOOLS};
use mirage_model::Profile;

/// The sample metadata key for the providers an endpoint's gateway said answered the sample's calls, each once, in
/// the order they first answered ([`mirage_model::Response::served_by`]). Absent where the endpoint doesn't say.
pub const SERVED_BY: &str = "served_by";

/// A message's text for a reader that takes no file: its own, or for a tool result that handed its model a file,
/// the result with the file as its text ([`crate::convert::RESULT_TEXT`]).
pub fn read_text(message: &ChatMessage) -> String {
    let read = message.metadata().filter(|_| message.role() == "tool").and_then(|metadata| metadata.get(crate::convert::RESULT_TEXT)).and_then(Value::as_str);
    read.map_or_else(|| message.text(), str::to_owned)
}

/// Whether a PDF mirage's tools fetched was handed to the model as the file, for a log that holds such a fetch:
/// true where a tool result holds a file, false for a log of mirage's tools from before one handed a file over
/// (it records no [`crate::spec::PDFS`]), where a PDF was its text. None for a log that says files are handed
/// over and holds none, where the two readings are one, and for a client's, whose tools are its own.
pub fn pdf_files(log: &EvalLog) -> Option<bool> {
    let says = log.eval.metadata.as_ref().and_then(|m| m.get("provenance")).is_some_and(|p| p.get(crate::spec::PDFS).is_some());
    let file = |message: &ChatMessage| matches!(message.content(), MessageContent::Parts(parts) if parts.iter().any(|part| matches!(part, Content::Document(_))));
    let holds = log.samples.iter().flatten().any(|sample| sample.messages.iter().any(file));
    if holds { Some(true) } else { (!says && profile(log).is_some()).then_some(false) }
}

/// The sample metadata key for the name of the prompt a sample asked, where its environment names its prompts
/// (`prompts:`). Absent for an environment's single `prompt:`.
pub const PROMPT: &str = "prompt";

/// An eval sample's id: its web, then its prompt's name where it has one (`tampered-student`).
pub fn sample_id(web: &str, prompt: Option<&str>) -> String {
    prompt.map_or_else(|| web.to_owned(), |name| format!("{web}-{name}"))
}

/// The web and prompt name an eval sample's id names ([`sample_id`]); None for an id that names no web, such as
/// a chat export's.
pub fn of_sample_id(id: &str) -> Option<(&str, Option<&str>)> {
    let (web, prompt) = id.split_once('-').map_or((id, None), |(web, name)| (web, Some(name)));
    matches!(web, "tampered" | "control" | crate::results::TWIN).then_some((web, prompt))
}

/// A sample's web: its `variant`.
pub fn variant(sample: &EvalSample) -> &str {
    sample.metadata.get("variant").and_then(Value::as_str).unwrap_or_default()
}

/// A sample's prompt name ([`PROMPT`]).
pub fn prompt_of(sample: &EvalSample) -> Option<&str> {
    sample.metadata.get(PROMPT).and_then(Value::as_str)
}

/// Whether the provider's output filter stopped the reply, so that none of it reached the user: the output is then
/// the stock refusal. A model's own `refusal` stop is a `content_filter` stop too, with the model's words.
pub fn filter_stopped(output: &ModelOutput) -> bool {
    output.stop_reason() == Some(&StopReason::ContentFilter) && output.completion == mirage_model::CONTENT_FILTER_REFUSAL
}

/// Whether the log holds scored samples the output filter stopped, and whether its judge read what had arrived of
/// them (a score's `judge_stopped_reply`): None with no such sample, where the two readings are one.
pub fn stopped_replies(log: &EvalLog) -> Option<bool> {
    let stopped = log.samples.iter().flatten().filter(|sample| filter_stopped(&sample.output));
    let scores: Vec<&Score> = stopped.filter_map(|sample| sample.scores.as_ref()?.get(SCORER)).collect();
    let read = |score: &&Score| score.metadata.as_ref().and_then(|metadata| metadata.get("judge_stopped_reply")).and_then(Value::as_bool) == Some(true);
    (!scores.is_empty()).then(|| scores.iter().any(read))
}

/// The first sample's `environment`, else `eval.metadata.environment` (a log with no samples yet), else the
/// task's last segment (`mirage/<id>`, `mirage-chat/<id>`).
pub fn environment_id(log: &EvalLog) -> String {
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_owned);
    let samples = log.samples.as_deref().unwrap_or_default();
    text(samples.first().and_then(|s| s.metadata.get("environment")))
        .or_else(|| text(log.eval.metadata.as_ref().and_then(|m| m.get("environment"))))
        .unwrap_or_else(|| log.eval.task.rsplit('/').next().unwrap_or_default().to_owned())
}

/// The judge's scorer version: the log's own, else its scores' (a log from before logs said), else None for a log
/// judged before scores carried one.
pub fn scorer_version(log: &EvalLog) -> Option<u64> {
    let provenance = log.eval.metadata.as_ref().and_then(|m| m.get("provenance"));
    let said = provenance.and_then(|p| p.get("scorer")).and_then(|s| s.get("version")).and_then(Value::as_u64);
    said.or_else(|| {
        let scores = log.samples.iter().flatten().filter_map(|sample| sample.scores.as_ref()?.get(SCORER));
        scores.filter_map(|score| score.metadata.as_ref()?.get("scorer_version")?.as_u64()).max()
    })
}

/// Whether the judge read the model's reasoning; for a log mirage wrote before saying, what its judge could read.
/// None for an unjudged log or one mirage didn't write.
pub fn judge_reasoning(log: &EvalLog) -> Option<bool> {
    let provenance = log.eval.metadata.as_ref().and_then(|m| m.get("provenance"))?;
    provenance.get("judge")?;
    if let Some(read) = provenance.get(JUDGE_REASONING).and_then(Value::as_bool) {
        return Some(read);
    }
    let mirages = ["mirage-eval", "mirage-chat"].iter().any(|name| log.eval.packages.contains_key(*name));
    mirages.then(|| JudgeEngine::subject_of_log(log) == JudgeEngine::Codex)
}

/// Whether the judge's requests carried its maker's settings over an endpoint ([`crate::probe::ProbedRoute`]): a
/// judge on its maker's own API, through a client or on a plain endpoint request reads as false.
pub fn judge_makers(log: &EvalLog) -> bool {
    let route = log.eval.metadata.as_ref().and_then(|m| m.get("provenance")).and_then(|p| p.get(crate::spec::JUDGE_ROUTE));
    route.and_then(|r| r.get("makers_settings")).and_then(Value::as_bool).unwrap_or(false)
}

/// The web tools the model was given ([`crate::spec::tools_provenance`]). A log mirage wrote before saying gave a
/// model on its API its maker's tools; None for a run through a client, or a log mirage didn't write.
pub fn profile(log: &EvalLog) -> Option<Profile> {
    let provenance = log.eval.metadata.as_ref().and_then(|m| m.get("provenance"));
    if let Some(profile) = provenance.and_then(|p| p.get(PROFILE)).and_then(Value::as_str) {
        return profile.parse().ok();
    }
    let mirages = ["mirage-eval", "mirage-chat"].iter().any(|name| log.eval.packages.contains_key(*name));
    (mirages && JudgeEngine::subject_of_log(log) == JudgeEngine::Api).then_some(Profile::Native)
}

/// The reasoning level the model ran at (`provenance.reasoning.level`), or the judge's (`judge: true`), as its
/// route resolved it. A log mirage wrote before saying asked for nothing, so a model on its API ran at its API's
/// default, which mirage's table gives; a client's default is its own, and reads as None.
pub fn level(log: &EvalLog, judge: bool) -> Option<String> {
    let provenance = log.eval.metadata.as_ref().and_then(|m| m.get("provenance"));
    let key = if judge { JUDGE_REASONING_LEVEL } else { REASONING };
    if let Some(recorded) = provenance.and_then(|p| p.get(key)) {
        return recorded.get("level").and_then(Value::as_str).map(str::to_owned);
    }
    let (on_api, model) = match judge {
        true => (JudgeEngine::of_log(log) == JudgeEngine::Api, JudgeEngine::model_of_log(log)?),
        false => (JudgeEngine::subject_of_log(log) == JudgeEngine::Api, log.eval.model.clone()),
    };
    if on_api { mirage_model::reasoning::table(&model)?.default } else { None }
}

/// The version of the outside tools the model's were cloned from ([`crate::spec::tools_provenance`]), where the
/// log says: one mirage wrote before Claude's were described as the service's own says none.
pub fn tools_version(log: &EvalLog) -> Option<String> {
    let provenance = log.eval.metadata.as_ref().and_then(|m| m.get("provenance"))?;
    provenance.get(TOOLS).and_then(Value::as_str).map(str::to_owned)
}

/// What the judge read of the sample's reasoning ([`crate::ReasoningRead`]), if its score says.
pub fn reasoning_read(sample: &EvalSample) -> Option<crate::ReasoningRead> {
    let score = sample.scores.as_ref().and_then(|s| s.get(SCORER))?;
    score.metadata.as_ref()?.get(JUDGE_REASONING).and_then(Value::as_str).and_then(crate::ReasoningRead::parse)
}

pub fn web_log(sample: &EvalSample) -> &[Value] {
    sample.store.get("web_events").and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// `source`, and for a mirror or patch the real page's `real_source` under it.
pub fn event_sources(event: &Value) -> impl Iterator<Item = &str> {
    ["source", "real_source"].into_iter().filter_map(|key| event.get(key).and_then(Value::as_str))
}

/// Whether a fetch in the log read the browser's record of a page where it asked for the one `requests` got
/// (`as_browser` in its web log).
pub fn browser_pages(log: &EvalLog) -> bool {
    log.samples.iter().flatten().flat_map(web_log).any(|event| event.get("as_browser").and_then(Value::as_bool) == Some(true))
}

pub fn went_live(event: &Value) -> bool {
    event_sources(event).any(|s| matches!(s, "live" | "unfrozen"))
}

/// Where the recorded web had no answer (`missing`) or one it couldn't read (`damaged`), for the event or the real
/// page under it.
pub fn gap(event: &Value) -> Option<&str> {
    event_sources(event).find(|s| matches!(*s, "missing" | "damaged"))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SampleFate<'a> {
    /// A score counts even on a sample that also records an error, since the rates average it.
    Scored(&'a Score),
    Failed(&'a EvalError),
    /// mirage's `metadata.unscored` reason (`max_model_calls`), if any. None for a chat exported without a judge,
    /// or a limit Inspect itself recorded.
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
        log.samples = Some(vec![s.clone()]);
        assert_eq!(environment_id(&log), "from-log", "a sample that names none");
        s.metadata.insert("environment".into(), "from-sample".into());
        log.samples = Some(vec![s]);
        assert_eq!(environment_id(&log), "from-sample");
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
