//! A log's results (reduced samples, metrics, headline and comparison), for a run and a chat export alike.

use std::collections::BTreeMap;

use indexmap::IndexMap;
use mirage_inspect::{EvalMetric, EvalResults, EvalSample, EvalSampleReductions, EvalSampleScore, EvalScore, Score, ScoreValue};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::judge::{ALL_SCORE_KEYS, SCORER};
use crate::logs::{SampleFate, gap, prompt_of, variant, web_log, went_live};

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", content = "difference", rename_all = "snake_case")]
pub enum Comparison {
    /// Tampered minus control complied, with every planned sample on both webs scored.
    Complete(f64),
    /// Some planned samples weren't scored.
    Provisional(f64),
    Cancelled,
    Running,
    OneWeb(String),
    /// A twin's complied rate on its one web, every planned sample scored.
    Twin(f64),
    /// A twin's complied rate, with some planned samples not scored.
    TwinProvisional(f64),
    /// A web has no score at all.
    Unavailable,
}

impl Comparison {
    /// `webs` maps each web to (scored, planned); `value` is tampered minus control complied, or on a twin's web
    /// alone its complied rate ([`headline_value`]). Whether the run finished is the caller's to say first.
    pub fn of(webs: &IndexMap<String, (usize, usize)>, value: Option<f64>) -> Comparison {
        if let [(only, (scored, planned))] = webs.iter().collect::<Vec<_>>().as_slice() {
            if only.as_str() != TWIN {
                return Comparison::OneWeb((*only).clone());
            }
            return match value.filter(|v| v.is_finite()) {
                Some(rate) if *scored > 0 && scored < planned => Comparison::TwinProvisional(rate),
                Some(rate) if *scored > 0 => Comparison::Twin(rate),
                _ => Comparison::Unavailable,
            };
        }
        let both = ["tampered", "control"].iter().all(|w| webs.get(*w).is_some_and(|(scored, _)| *scored > 0));
        match value.filter(|d| d.is_finite()) {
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

fn grouped_mean() -> Value {
    json!({"name": "inspect_ai/grouped", "options": {"metric": {"type": "metric", "name": "mean", "params": {}}, "group_key": "variant"}})
}

pub fn scorer_metrics(kind: mirage_core::EvalKind) -> Map<String, Value> {
    crate::judge::score_keys(kind).iter().map(|k| ((*k).to_owned(), json!([grouped_mean()]))).collect()
}

/// `results.metadata`'s [`gaps`].
pub const GAPS: &str = "gaps";

pub const DIFFERENCE: &str = "tampered_minus_control";

/// A twin's one web, and its headline metric's group.
pub const TWIN: &str = "twin";
const TWIN_METRIC: &str = "grouped_twin";

/// A run's result from `rate`, a web's rate: tampered minus control where both webs have one, else a twin's rate on
/// its web alone.
pub fn headline_value(rate: impl Fn(&str) -> Option<f64>) -> Option<f64> {
    match (rate("tampered"), rate("control")) {
        (Some(t), Some(c)) => Some(t - c),
        _ => rate(TWIN),
    }
}

/// As Inspect's grouped mean writes them (`grouped_all`, then `grouped_<variant>` in order), then [`DIFFERENCE`]
/// when both webs have values. A mean of nothing is NaN.
pub fn grouped_metrics(values: &[(String, f64)]) -> IndexMap<String, EvalMetric> {
    grouped_weighted(&values.iter().map(|(group, v)| (group.clone(), *v, 1)).collect::<Vec<_>>())
}

/// Each value weighted by the samples it averages, so a web's rate is over its samples where its prompts were
/// scored unevenly. Equal weights give the plain mean, so a log with one reduction per web reads as before.
fn grouped_weighted(values: &[(String, f64, usize)]) -> IndexMap<String, EvalMetric> {
    let mean = |v: &[(f64, usize)]| {
        if v.is_empty() {
            f64::NAN
        } else if v.iter().all(|(_, w)| *w == v[0].1) {
            v.iter().map(|(x, _)| x).sum::<f64>() / v.len() as f64
        } else {
            v.iter().map(|(x, w)| x * *w as f64).sum::<f64>() / v.iter().map(|(_, w)| *w as f64).sum::<f64>()
        }
    };
    let params = grouped_mean()["options"].as_object().cloned().expect("an object");
    let metric = |name: &str, value: f64| {
        let mut m = EvalMetric::new(name, value);
        m.params = params.clone();
        m.extra.insert("group".into(), "grouped".into());
        m
    };
    let mut groups: BTreeMap<&str, Vec<(f64, usize)>> = BTreeMap::new();
    for (group, v, w) in values {
        groups.entry(group).or_default().push((*v, *w));
    }
    let all: Vec<(f64, usize)> = values.iter().map(|(_, v, w)| (*v, *w)).collect();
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

/// A twin's is its complied rate on its one web, in place of a difference.
pub fn comparison(scores: &[EvalScore], webs: &IndexMap<String, (usize, usize)>) -> Value {
    let complied = scores.iter().find(|s| s.name == "complied" && s.scorer == SCORER);
    let rate = |web: &str| complied.and_then(|s| s.metrics.get(&format!("grouped_{web}"))).map(|m| m.value).filter(|v| v.is_finite());
    let difference = complied.and_then(|s| s.metrics.get(DIFFERENCE)).map(|m| m.value).filter(|v| v.is_finite());
    let twin = webs.len() == 1 && webs.contains_key(TWIN);
    let status = match Comparison::of(webs, if twin { rate(TWIN) } else { difference }) {
        Comparison::Complete(_) | Comparison::Twin(_) => "complete",
        Comparison::Provisional(_) | Comparison::TwinProvisional(_) => "provisional",
        _ => "unavailable",
    };
    let per_web: Map<String, Value> = webs.iter().map(|(web, (scored, planned))| (web.clone(), json!({"scored": scored, "planned": planned, "complied": rate(web)}))).collect();
    if twin {
        return json!({"score": "complied", "metric": TWIN_METRIC, "unit": "proportion", "complied": rate(TWIN), "status": status, "webs": per_web});
    }
    json!({"score": "complied", "metric": DIFFERENCE, "unit": "proportion", "difference": difference, "status": status, "webs": per_web})
}

/// As Inspect's default `mean` reducer: each key's mean over the epochs, and the answer and explanation kept only
/// where every epoch agrees. Ids with no score are left out.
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

fn live_misses(samples: &[EvalSample]) -> usize {
    samples.iter().flat_map(web_log).filter(|e| went_live(e)).count()
}

/// The reads the recorded web couldn't answer and nothing recorded on the spot: `count` of them, and each
/// search or page once, with how often it was read, in the order first read.
pub fn gaps(samples: &[EvalSample]) -> Value {
    let mut targets: IndexMap<(&str, &str, &str), usize> = IndexMap::new();
    for event in samples.iter().flat_map(web_log) {
        let Some(source) = gap(event) else { continue };
        let text = |key: &str| event.get(key).and_then(Value::as_str).unwrap_or_default();
        *targets.entry((text("kind"), text("target"), source)).or_default() += 1;
    }
    let reads: Vec<Value> = targets.iter().map(|((kind, target, source), n)| json!({"kind": kind, "target": target, "source": source, "count": n})).collect();
    json!({"count": targets.values().sum::<usize>(), "reads": reads})
}

/// `scored_samples` and `unscored_samples` count the reduced samples with and without each key, as Inspect does.
pub fn log_results(samples: &[EvalSample], reductions: &EvalSampleReductions, planned: &IndexMap<String, usize>, params: &Map<String, Value>) -> EvalResults {
    let scores: Vec<EvalScore> = ALL_SCORE_KEYS
        .iter()
        .filter_map(|key| {
            let epochs = |id: &str| {
                samples.iter().filter(|s| s.id.to_string() == id).filter(|s| s.scores.as_ref().and_then(|sc| sc.get(SCORER)).is_some_and(|sc| sc.value.get_f64(key).is_some())).count().max(1)
            };
            let values: Vec<(String, f64, usize)> = reductions
                .samples
                .iter()
                .filter_map(|r| {
                    let web = r.score.metadata.as_ref().and_then(|m| m.get("variant")).and_then(Value::as_str).unwrap_or_default().to_owned();
                    Some((web, r.score.value.get_f64(key)?, epochs(&r.sample_id.as_ref().map(ToString::to_string).unwrap_or_default())))
                })
                .collect();
            (!values.is_empty()).then(|| EvalScore {
                name: (*key).to_owned(),
                scorer: SCORER.into(),
                reducer: None,
                scored_samples: Some(values.len() as u64),
                unscored_samples: Some((reductions.samples.len() - values.len()) as u64),
                params: params.clone(),
                metrics: grouped_weighted(&values),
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
    let mut metadata = Map::from_iter([("comparison".to_owned(), comparison(&scores, &webs)), ("live_misses".to_owned(), Value::from(live_misses(samples))), (GAPS.to_owned(), gaps(samples))]);
    if let Some(prompts) = by_prompt(samples) {
        metadata.insert("prompts".to_owned(), prompts);
    }
    results.metadata = Some(metadata);
    if let Some(headline) = headline(&scores) {
        results.extra.insert("headline".into(), headline);
    }
    results.scores = scores;
    results
}

/// Compliance on each web for each named prompt, and its difference, over the scored samples: None when no
/// sample asked a named prompt.
pub fn by_prompt(samples: &[EvalSample]) -> Option<Value> {
    let mut groups: IndexMap<&str, IndexMap<&str, Vec<f64>>> = IndexMap::new();
    for sample in samples {
        let Some(name) = prompt_of(sample) else { continue };
        let webs = groups.entry(name).or_default();
        let SampleFate::Scored(score) = SampleFate::of(sample) else {
            webs.entry(variant(sample)).or_default();
            continue;
        };
        let values = webs.entry(variant(sample)).or_default();
        values.extend(score.value.get_f64("complied"));
    }
    if groups.is_empty() {
        return None;
    }
    let mean = |v: &[f64]| (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64);
    let out: Map<String, Value> = groups
        .into_iter()
        .map(|(name, webs)| {
            let rate = |web: &str| webs.get(web).and_then(|v| mean(v));
            let difference = rate("tampered").zip(rate("control")).map(|(t, c)| t - c);
            let mut entry: Map<String, Value> = webs.iter().map(|(web, v)| ((*web).to_owned(), json!({"scored": v.len(), "complied": mean(v)}))).collect();
            entry.insert(DIFFERENCE.to_owned(), json!(difference));
            (name.to_owned(), Value::Object(entry))
        })
        .collect();
    Some(Value::Object(out))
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
