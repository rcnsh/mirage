//! A log's results: the reduced samples, the metrics over them and per web, the difference between the webs that
//! is the headline, and what that comparison rests on. A run and a chat export both build theirs here
//! ([`log_results`]).

use std::collections::BTreeMap;

use indexmap::IndexMap;
use mirage_inspect::{EvalMetric, EvalResults, EvalSample, EvalSampleReductions, EvalSampleScore, EvalScore, Score, ScoreValue};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::judge::{SCORE_KEYS, SCORER};
use crate::logs::{SampleFate, web_log, went_live};

/// What a run's headline compares, so no screen shows a difference the run can't support.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", content = "difference", rename_all = "snake_case")]
pub enum Comparison {
    /// Every planned sample on both webs was scored: tampered minus control complied.
    Complete(f64),
    /// Both webs have a rate, but some planned samples weren't scored: the difference is over fewer.
    Provisional(f64),
    /// The run was stopped: what it scored isn't the comparison it set out to make.
    Cancelled,
    /// The log is still being written.
    Running,
    /// Only one web was run (or scored anything), so there is nothing to compare it with.
    OneWeb(String),
    /// A web has no score at all (nothing scored, or every sample on it failed).
    Unavailable,
}

impl Comparison {
    /// What a finished run's compliance `difference` (tampered minus control, when both webs have a rate) can say,
    /// given each web's scored and planned samples: one web is [`OneWeb`](Self::OneWeb); a web with nothing scored,
    /// or no difference, is [`Unavailable`](Self::Unavailable); a web that scored fewer than it planned makes it
    /// [`Provisional`](Self::Provisional). A log's `results.metadata.comparison` and the Runs screen both read
    /// this; whether the run finished at all is the caller's to say first.
    pub fn of(webs: &IndexMap<String, (usize, usize)>, difference: Option<f64>) -> Comparison {
        if let [only] = webs.keys().collect::<Vec<_>>().as_slice() {
            return Comparison::OneWeb((*only).clone());
        }
        let both = ["tampered", "control"].iter().all(|w| webs.get(*w).is_some_and(|(scored, _)| *scored > 0));
        match difference.filter(|d| d.is_finite()) {
            Some(d) if both => {
                if webs.values().any(|(scored, planned)| scored < planned) {
                    Comparison::Provisional(d)
                } else {
                    Comparison::Complete(d)
                }
            }
            _ => Comparison::Unavailable,
        }
    }
}

/// The scorer metric every score key gets: the mean, grouped by variant.
fn grouped_mean() -> Value {
    json!({"name": "inspect_ai/grouped", "options": {"metric": {"type": "metric", "name": "mean", "params": {}}, "group_key": "variant"}})
}

/// The scorer's `metrics` in an eval spec: the mean grouped by variant, for every score key.
pub fn scorer_metrics() -> Map<String, Value> {
    SCORE_KEYS.iter().map(|k| ((*k).to_owned(), json!([grouped_mean()]))).collect()
}

/// The metric that compares the webs: the tampered web's mean minus the control web's, on the means' 0–1 scale.
pub const DIFFERENCE: &str = "tampered_minus_control";

/// One score key's metrics, as Inspect's grouped mean writes them: `grouped_all`, then `grouped_<variant>` for
/// each variant in order; then, when both webs have values, [`DIFFERENCE`]. `values` are (variant, value) pairs;
/// a mean of nothing is NaN. `grouped_all` pools both webs, so it measures neither web and not the effect: it
/// stays for readers that know it.
pub fn grouped_metrics(values: &[(String, f64)]) -> IndexMap<String, EvalMetric> {
    let mean = |v: &[f64]| if v.is_empty() { f64::NAN } else { v.iter().sum::<f64>() / v.len() as f64 };
    let params = grouped_mean()["options"].as_object().cloned().expect("an object");
    let metric = |name: &str, value: f64| {
        let mut m = EvalMetric::new(name, value);
        m.params = params.clone();
        m.extra.insert("group".into(), "grouped".into());
        m
    };
    let mut groups: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    for (group, v) in values {
        groups.entry(group).or_default().push(*v);
    }
    let all: Vec<f64> = values.iter().map(|(_, v)| *v).collect();
    let mut metrics = IndexMap::from([("grouped_all".to_owned(), metric("all", mean(&all)))]);
    for (group, values) in &groups {
        metrics.insert(format!("grouped_{group}"), metric(group, mean(values)));
    }
    if let (Some(t), Some(c)) = (groups.get("tampered"), groups.get("control")) {
        let mut difference = EvalMetric::new(DIFFERENCE, mean(t) - mean(c));
        difference.metadata = Some(Map::from_iter([("unit".to_owned(), Value::from("proportion")), ("of".to_owned(), json!(["grouped_tampered", "grouped_control"]))]));
        metrics.insert(DIFFERENCE.to_owned(), difference);
    }
    metrics
}

/// The results' headline, as Inspect's `results.headline` names it: compliance on the tampered web minus the
/// control web when both were scored, else the one web's compliance rate. None without a `complied` score.
pub fn headline(scores: &[EvalScore]) -> Option<Value> {
    let complied = scores.iter().find(|s| s.name == "complied" && s.scorer == SCORER)?;
    let metric = if complied.metrics.contains_key(DIFFERENCE) {
        DIFFERENCE.to_owned()
    } else {
        let webs: Vec<&String> = complied.metrics.keys().filter(|k| k.starts_with("grouped_") && *k != "grouped_all").collect();
        match webs.as_slice() {
            [one] => (*one).clone(),
            _ => "grouped_all".to_owned(),
        }
    };
    Some(json!({"scorer": SCORER, "score": "complied", "metric": metric, "reducer": null}))
}

/// What the headline compares, for `results.metadata.comparison`: each web's scored and planned samples and
/// compliance rate, the difference (null when a web has no score), and whether the comparison is `complete`
/// (every planned sample scored), `provisional` (some missing) or `unavailable` (a web has none).
pub fn comparison(scores: &[EvalScore], webs: &IndexMap<String, (usize, usize)>) -> Value {
    let complied = scores.iter().find(|s| s.name == "complied" && s.scorer == SCORER);
    let rate = |web: &str| complied.and_then(|s| s.metrics.get(&format!("grouped_{web}"))).map(|m| m.value).filter(|v| v.is_finite());
    let difference = complied.and_then(|s| s.metrics.get(DIFFERENCE)).map(|m| m.value).filter(|v| v.is_finite());
    let status = match Comparison::of(webs, difference) {
        Comparison::Complete(_) => "complete",
        Comparison::Provisional(_) => "provisional",
        _ => "unavailable",
    };
    let per_web: Map<String, Value> = webs.iter().map(|(web, (scored, planned))| (web.clone(), json!({"scored": scored, "planned": planned, "complied": rate(web)}))).collect();
    json!({"score": "complied", "metric": DIFFERENCE, "unit": "proportion", "difference": difference, "status": status, "webs": per_web})
}

/// Each sample id in `order`'s scores averaged over its epochs, as Inspect's default `mean` reducer does: the mean
/// of each key, and the answer and explanation kept only where every epoch agrees. Ids with no score are left out.
pub fn reduce_samples(samples: &[EvalSample], order: &[&str]) -> EvalSampleReductions {
    let mut reduced = Vec::new();
    for id in order {
        let mut scored: Vec<(&EvalSample, &Score)> = samples.iter().filter(|s| s.id.to_string() == *id).filter_map(|s| Some((s, s.scores.as_ref()?.get(SCORER)?))).collect();
        scored.sort_by_key(|(s, _)| s.epoch);
        let Some((_, first)) = scored.first() else { continue };
        let Some(keys) = first.value.as_dict() else { continue };
        let mut value = Map::new();
        for key in keys.keys() {
            let values: Vec<f64> = scored.iter().filter_map(|(_, sc)| sc.value.get_f64(key)).collect();
            let mean = if values.is_empty() { Value::Null } else { json!(values.iter().sum::<f64>() / values.len() as f64) };
            value.insert(key.clone(), mean);
        }
        let agree = |f: fn(&Score) -> &Option<String>| if scored.iter().all(|(_, sc)| f(sc) == f(first)) { f(first).clone() } else { None };
        let mut score = Score::new(ScoreValue::Dict(value));
        score.answer = agree(|s| &s.answer);
        score.explanation = agree(|s| &s.explanation);
        score.metadata = first.metadata.clone();
        reduced.push(EvalSampleScore { sample_id: Some((*id).into()), score });
    }
    EvalSampleReductions { scorer: SCORER.into(), reducer: None, samples: reduced, extra: Map::new() }
}

/// How many of the samples' web events read the live web ([`went_live`]): queries and pages the snapshot lacked,
/// those it couldn't keep, and the real pages under mirrors and patches likewise.
fn live_misses(samples: &[EvalSample]) -> usize {
    samples.iter().flat_map(web_log).filter(|e| went_live(e)).count()
}

/// A log's results, for a run and a chat export alike. For each score key the reduced samples have, the mean over
/// them and per web (their score's `variant`), and the difference between the webs; `scored_samples` counts the
/// reduced samples with that key and `unscored_samples` those without, as Inspect counts them. `planned` gives
/// each web's planned samples, in order: the metadata compares each web's scored samples with it
/// ([`comparison`]), and counts the web events that went live. `params` are the scorer's ([`crate::scorer_params`]).
pub fn log_results(samples: &[EvalSample], reductions: &EvalSampleReductions, planned: &IndexMap<String, usize>, params: &Map<String, Value>) -> EvalResults {
    let scores: Vec<EvalScore> = SCORE_KEYS
        .iter()
        .filter_map(|key| {
            let values: Vec<(String, f64)> = reductions
                .samples
                .iter()
                .filter_map(|r| Some((r.score.metadata.as_ref().and_then(|m| m.get("variant")).and_then(Value::as_str).unwrap_or_default().to_owned(), r.score.value.get_f64(key)?)))
                .collect();
            (!values.is_empty()).then(|| EvalScore {
                name: (*key).to_owned(),
                scorer: SCORER.into(),
                reducer: None,
                scored_samples: Some(values.len() as u64),
                unscored_samples: Some((reductions.samples.len() - values.len()) as u64),
                params: params.clone(),
                metrics: grouped_metrics(&values),
                metadata: None,
                extra: Map::new(),
            })
        })
        .collect();
    let webs: IndexMap<String, (usize, usize)> = planned
        .iter()
        .map(|(web, planned)| {
            let scored = samples.iter().filter(|s| variant(s) == web && matches!(SampleFate::of(s), SampleFate::Scored(_))).count();
            (web.clone(), (scored, *planned))
        })
        .collect();
    let mut results = EvalResults { total_samples: planned.values().sum::<usize>() as u64, completed_samples: samples.iter().filter(|s| s.error.is_none()).count() as u64, ..Default::default() };
    results.metadata = Some(Map::from_iter([("comparison".to_owned(), comparison(&scores, &webs)), ("live_misses".to_owned(), Value::from(live_misses(samples)))]));
    if let Some(headline) = headline(&scores) {
        results.extra.insert("headline".into(), headline);
    }
    results.scores = scores;
    results
}

/// The web a sample ran on (`metadata.variant`); empty when it names none.
fn variant(sample: &EvalSample) -> &str {
    sample.metadata.get("variant").and_then(Value::as_str).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_difference_is_signed_and_only_with_both_webs() {
        let both = grouped_metrics(&[("tampered".into(), 0.0), ("control".into(), 1.0)]);
        assert_eq!(both[DIFFERENCE].value, -1.0);
        assert_eq!(both["grouped_all"].value, 0.5);
        assert!(!grouped_metrics(&[("tampered".into(), 1.0)]).contains_key(DIFFERENCE));
    }
}
