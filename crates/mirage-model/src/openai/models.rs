//! Which of the models a key lists (`GET /models`) a picker offers.
//!
//! The list holds everything the key can call: text models, each with its dated snapshots, and models that
//! speak, listen, draw, transcribe, embed and moderate. mirage runs a model on text with tools, so it offers the
//! GPT and o-series text models, each once.

use serde::Deserialize;

use crate::models::{ModelInfo, ModelList};
use crate::names::Provider;

/// One model as `/models` lists it: `{"id": "gpt-6-luna", "object": "model", "created": 1789344000, "owned_by": "system"}`.
#[derive(Deserialize)]
pub(super) struct Listed {
    id: String,
    /// Unix seconds.
    #[serde(default)]
    created: Option<i64>,
}

#[derive(Deserialize)]
pub(super) struct Page {
    pub data: Vec<Listed>,
}

/// Words in an id that name something other than a text model (`gpt-audio`, `gpt-4o-mini-tts`,
/// `gpt-5-search-api`), or a text model kept for one field (`gpt-6-luna-healthcare`).
const NOT_OFFERED: [&str; 13] = ["audio", "diarize", "embedding", "healthcare", "image", "instruct", "live", "moderation", "realtime", "search", "transcribe", "tts", "whisper"];

/// Whether a picker offers `id`: a GPT or o-series model (`gpt-…`, `o3`) with none of [`NOT_OFFERED`] in its name.
fn offered(id: &str) -> bool {
    let named = id.starts_with("gpt-") || id.strip_prefix('o').is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
    named && !id.split(['-', '.']).any(|word| NOT_OFFERED.contains(&word))
}

/// The alias a dated snapshot is one of: `gpt-5.5` for `gpt-5.5-2026-04-23`.
fn alias(id: &str) -> Option<&str> {
    let (alias, date) = id.split_at_checked(id.len().checked_sub("-0000-00-00".len())?)?;
    let dated = date.bytes().enumerate().all(|(at, byte)| if matches!(at, 0 | 5 | 8) { byte == b'-' } else { byte.is_ascii_digit() });
    dated.then_some(alias)
}

/// The models a picker offers from `listed`: the offered ones, without a dated snapshot whose alias is listed
/// too (a snapshot listed alone stays).
pub(super) fn model_list(listed: Vec<Listed>) -> ModelList {
    let ids: Vec<&str> = listed.iter().map(|model| model.id.as_str()).collect();
    let models = listed
        .iter()
        .filter(|model| offered(&model.id) && !alias(&model.id).is_some_and(|alias| ids.contains(&alias)))
        .map(|model| {
            let created = model.created.and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0)).map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
            ModelInfo::new(&model.id, "", created.as_deref()).of(Provider::OpenAi)
        })
        .collect();
    ModelList::new(models)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(ids: &[(&str, i64)]) -> Vec<Listed> {
        ids.iter().map(|(id, created)| Listed { id: (*id).to_owned(), created: Some(*created) }).collect()
    }

    // A cut of what an API key listed on 2026-12-18.
    #[test]
    fn a_picker_gets_the_text_models_once_each() {
        let list = model_list(listed(&[
            ("gpt-6.3-astra", 1796515200),
            ("gpt-6.3-astra-healthcare", 1796428800),
            ("gpt-live-1.1", 1794960000),
            ("gpt-6.2-sol", 1793577600),
            ("gpt-image-2.6-sunburst", 1793145600),
            ("gpt-6-luna", 1789344000),
            ("gpt-live-transcribe", 1785110400),
            ("gpt-realtime-2.1-mini", 1782172800),
            ("chat-latest", 1777680000),
            ("gpt-5.5-pro-2026-04-23", 1776816000),
            ("gpt-5.5-pro", 1776816000),
            ("gpt-5.5-2026-04-23", 1776816000),
            ("gpt-5.5", 1776816000),
            ("gpt-5.4-mini", 1773446400),
            ("gpt-audio-1.5", 1771545600),
            ("gpt-5.3-codex", 1770508800),
            ("gpt-5-search-api", 1759449600),
            ("gpt-4o-mini-tts", 1742342400),
            ("gpt-4o-2024-11-20", 1739318400),
            ("omni-moderation-latest", 1731628800),
            ("gpt-4o", 1715299200),
            ("text-embedding-3-large", 1705881600),
            ("tts-1", 1681940951),
            ("whisper-1", 1677456000),
        ]));
        let ids = |models: &[ModelInfo]| models.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&list.latest), ["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6-luna", "gpt-5.5-pro", "gpt-5.5", "gpt-5.4-mini", "gpt-5.3-codex"]);
        assert_eq!(ids(&list.older), ["gpt-4o"], "the plain GPT line's newest leads, and its older ones follow");
        assert_eq!(list.latest[0].created_at.as_deref(), Some("2026-12-06T00:00:00Z"), "Unix seconds, kept as the list's RFC 3339");
        assert!(list.iter().all(|m| m.provider == Provider::OpenAi));
    }

    #[test]
    fn a_snapshot_listed_without_its_alias_stays() {
        let list = model_list(listed(&[("gpt-6-luna-2026-09-14", 2), ("o3", 1), ("o3-2025-04-16", 1)]));
        assert_eq!(list.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["gpt-6-luna-2026-09-14", "o3"]);
        assert_eq!(alias("gpt-5.5-2026-04-23"), Some("gpt-5.5"));
        assert_eq!(alias("gpt-4-0613"), None);
        assert_eq!(alias("2026-04-23"), None);
    }

    #[test]
    fn names_read_back_and_find_their_model() {
        let list = model_list(listed(&[("gpt-6-luna", 1), ("o3", 1)]));
        for name in ["gpt-6-luna", "openai/gpt-6-luna"] {
            assert_eq!(list.find(name).map(|m| m.short()), Some("gpt-6-luna"));
        }
        assert!(list.find("anthropic/gpt-6-luna").is_none(), "another provider's model of the same id is another model");
        assert!(list.iter().all(|m| crate::names::resolve(m.short()) == Ok((Provider::OpenAi, m.id.clone()))), "a listed model's short name is its own");
    }
}
