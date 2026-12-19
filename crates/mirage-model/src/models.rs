//! The models a set of credentials can use (`GET /v1/models`), for pickers.
//!
//! For Anthropic's models, an API key, a Claude Code OAuth token and a local subscription proxy all answer the
//! same route. A proxy may list other providers' models too (`owned_by` other than `anthropic`, with ids that
//! can still start `claude-`), so those are dropped here rather than by name. OpenAI's list is read and cut
//! down in [`crate::openai`], and comes here as models that say they are OpenAI's.

use serde::Deserialize;

use crate::names::Provider;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    /// Whose model it is. No list says, so each client's does: Anthropic's unless [`of`](Self::of) says otherwise.
    #[serde(skip)]
    pub provider: Provider,
    /// The host of the endpoint that listed it, for an endpoint's model.
    #[serde(skip)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub display_name: String,
    /// RFC 3339; a proxy may leave it out.
    #[serde(default)]
    pub created_at: Option<String>,
    /// The family (`opus`, `sonnet`, ...); the API sends it, a proxy may not.
    #[serde(default)]
    pub line: Option<String>,
    /// Whose model the list says it is, where it says (OpenAI's list and an aggregator's do).
    #[serde(default)]
    pub owned_by: Option<String>,
    /// Anthropic's list says which reasoning levels each model takes.
    #[serde(default)]
    capabilities: Option<serde_json::Value>,
    /// Its reasoning levels, where the list says (Anthropic's and a client's do).
    #[serde(skip)]
    pub levels: Option<crate::Levels>,
}

#[derive(Deserialize)]
pub(crate) struct Page {
    pub data: Vec<ModelInfo>,
    #[serde(default)]
    pub has_more: bool,
    #[serde(default)]
    pub last_id: Option<String>,
}

impl ModelInfo {
    pub fn new(id: &str, display_name: &str, created_at: Option<&str>) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            provider: Provider::Anthropic,
            endpoint: None,
            display_name: display_name.into(),
            created_at: created_at.map(Into::into),
            line: None,
            owned_by: None,
            capabilities: None,
            levels: None,
        }
    }

    /// With the levels Anthropic's list gave it, its default the table's, since the list doesn't say.
    pub(crate) fn with_listed_levels(mut self) -> ModelInfo {
        let listed = self.capabilities.as_ref().and_then(|c| crate::reasoning::anthropic_capabilities(&serde_json::json!({"capabilities": c})));
        self.levels = listed.map(|levels| {
            let default = crate::reasoning::table(&format!("anthropic/{}", self.id)).and_then(|t| t.default).filter(|d| levels.contains(d));
            crate::Levels { levels, default, source: "Anthropic's model list".into() }
        });
        self
    }

    pub fn of(mut self, provider: Provider) -> ModelInfo {
        self.provider = provider;
        self
    }

    /// An endpoint's model, listed by the endpoint at `host`.
    pub fn on(mut self, host: &str) -> ModelInfo {
        self.provider = Provider::Endpoint;
        self.endpoint = Some(host.to_ascii_lowercase());
        self
    }

    /// Its name as `mirage run -m` takes it, whole: `anthropic/claude-opus-5-5`, `openai/gpt-6-luna`,
    /// `ai-gateway.vercel.sh/zai/glm-5.3`.
    pub fn name(&self) -> String {
        match (&self.endpoint, self.provider) {
            (Some(host), Provider::Endpoint) => format!("{host}/{}", self.id),
            _ => format!("{}/{}", self.provider.as_str(), self.id),
        }
    }

    /// Whether the list it came from says it is its provider's own: a proxy on Anthropic's route names who owns
    /// each model, and OpenAI's models reach here already chosen.
    pub(crate) fn is_its_providers(&self) -> bool {
        self.provider != Provider::Anthropic || self.owned_by.as_deref().is_none_or(|o| o == "anthropic")
    }

    pub fn label(&self) -> &str {
        if self.display_name.trim().is_empty() { &self.id } else { &self.display_name }
    }

    pub fn short(&self) -> &str {
        match self.provider {
            Provider::Anthropic => self.id.strip_prefix("claude-").unwrap_or(&self.id),
            Provider::OpenAi | Provider::Endpoint => &self.id,
        }
    }

    /// The family, which a picker shows the newest of. For Claude: `line` when sent, else the id's first word
    /// (`claude-opus-5-5` → `opus`) or, for the old order (`claude-3-5-sonnet-…`), its first word after the
    /// version. For GPT: the word after the version (`gpt-6.3-astra` → `astra`, `gpt-5.4-mini` → `mini`), and
    /// `gpt` for a model with none (`gpt-5.5`, `gpt-4o`).
    pub fn family(&self) -> String {
        if let Some(line) = self.line.as_deref().filter(|l| !l.trim().is_empty()) {
            return line.trim().to_lowercase();
        }
        fn claude(id: &str) -> (&str, Option<&'static str>) {
            (id.strip_prefix("claude-").unwrap_or(id), None)
        }
        fn gpt(id: &str) -> (&str, Option<&'static str>) {
            id.strip_prefix("gpt-").map_or((id, None), |rest| (rest, Some("gpt")))
        }
        let (rest, unnamed) = match self.provider {
            Provider::Anthropic => claude(&self.id),
            Provider::OpenAi => gpt(&self.id),
            // An aggregator's ids name their maker first (`zai/glm-5.3`, `anthropic/claude-opus-5.5`), and a
            // Claude or GPT model after it has its own family.
            Provider::Endpoint => {
                let id = self.id.rsplit('/').next().unwrap_or(&self.id);
                if id.starts_with("gpt-") { gpt(id) } else { claude(id) }
            }
        };
        rest.split('-').find(|p| p.chars().next().is_some_and(|c| c.is_ascii_alphabetic())).or(unnamed).unwrap_or(rest).to_lowercase()
    }
}

/// The models split for a picker: the newest of each family, newest first, then the rest, newest first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModelList {
    pub latest: Vec<ModelInfo>,
    pub older: Vec<ModelInfo>,
}

impl ModelList {
    pub fn new(mut models: Vec<ModelInfo>) -> ModelList {
        models.retain(ModelInfo::is_its_providers);
        // Newest first; models with no date go last, by id descending, which puts a family's
        // higher version first (`opus-5-5`, `opus-5`, `opus-4-8`).
        models.sort_by(|a, b| b.created_at.is_some().cmp(&a.created_at.is_some()).then_with(|| b.created_at.cmp(&a.created_at)).then_with(|| b.id.cmp(&a.id)));
        ModelList::in_order(models)
    }

    /// The models as a list that is already in the order it means: the first of each family leads, and the
    /// rest follow as the older ones, both as given. For a catalogue that ranks its own models (Codex's),
    /// where a date or an id would say less than the order does. A model named twice is kept once.
    pub fn in_order(models: Vec<ModelInfo>) -> ModelList {
        let mut list = ModelList::default();
        let mut seen = Vec::new();
        for m in models {
            if list.iter().any(|kept| kept.id == m.id && kept.provider == m.provider && kept.endpoint == m.endpoint) {
                continue;
            }
            let family = (m.provider, m.family());
            if seen.contains(&family) {
                list.older.push(m);
            } else {
                seen.push(family);
                list.latest.push(m);
            }
        }
        list
    }

    pub fn len(&self) -> usize {
        self.latest.len() + self.older.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = &ModelInfo> {
        self.latest.iter().chain(&self.older)
    }

    pub fn find(&self, name: &str) -> Option<&ModelInfo> {
        let (provider, id) = crate::names::resolve(name).ok()?;
        let host = crate::names::endpoint(name).map(|(host, _)| host);
        self.iter().find(|m| m.provider == provider && m.id == id && m.endpoint == host)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(id: &str, created: Option<&str>) -> ModelInfo {
        ModelInfo::new(id, "", created)
    }

    #[test]
    fn newest_of_each_family_leads() {
        let list = ModelList::new(vec![
            m("claude-sonnet-5", Some("2026-07-01T00:00:00Z")),
            m("claude-opus-5-5", Some("2026-09-22T00:00:00Z")),
            m("claude-haiku-4-5-20251001", Some("2025-10-01T00:00:00Z")),
            m("claude-sonnet-5-5", Some("2026-09-28T00:00:00Z")),
            m("claude-opus-4-8", Some("2026-05-28T00:00:00Z")),
            m("claude-3-5-sonnet-20241022", Some("2024-10-22T00:00:00Z")),
        ]);
        let ids = |v: &[ModelInfo]| v.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&list.latest), ["claude-sonnet-5-5", "claude-opus-5-5", "claude-haiku-4-5-20251001"]);
        assert_eq!(ids(&list.older), ["claude-sonnet-5", "claude-opus-4-8", "claude-3-5-sonnet-20241022"]);
    }

    #[test]
    fn undated_models_put_the_higher_version_first() {
        let list = ModelList::new(vec![m("claude-opus-4-8", None), m("claude-opus-5-5", None), m("claude-opus-5", None)]);
        assert_eq!(list.latest.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["claude-opus-5-5"]);
        assert_eq!(list.older.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["claude-opus-5", "claude-opus-4-8"]);
    }

    #[test]
    fn a_ranked_list_keeps_its_order() {
        let gpt = |id: &str| m(id, None).of(Provider::OpenAi);
        // Codex's order: by id alone `gpt-6.2-sol` would come before `gpt-6.2-astra`.
        let list = ModelList::in_order(vec![gpt("gpt-6.3-astra"), gpt("gpt-6.2-astra"), gpt("gpt-6.2-sol"), gpt("gpt-6-luna"), gpt("gpt-6.2-sol"), gpt("gpt-5.6-luna")]);
        let ids = |v: &[ModelInfo]| v.iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&list.latest), ["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6-luna"]);
        assert_eq!(ids(&list.older), ["gpt-6.2-astra", "gpt-5.6-luna"], "a model named twice is kept once");
    }

    #[test]
    fn other_providers_models_are_dropped_whatever_their_id() {
        let page: Page = serde_json::from_str(
            r#"{"data":[
                {"id":"claude-haiku-5-5","display_name":"Claude Haiku 5.5","owned_by":"anthropic","created_at":"2026-09-28T00:00:00Z"},
                {"id":"claude-fable-5-dd-hsalf-3-inimeg","display_name":"Gemini 3 Flash","owned_by":"antigravity"},
                {"id":"claude-opus-5-5","display_name":"Claude Opus 5.5","line":"opus","created_at":"2026-09-22T00:00:00Z"}
            ]}"#,
        )
        .unwrap();
        let list = ModelList::new(page.data);
        assert_eq!(list.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["claude-haiku-5-5", "claude-opus-5-5"]);
    }

    #[test]
    fn family_prefers_line_and_reads_both_id_orders() {
        let mut a = m("claude-mythos-5-2", None);
        assert_eq!(a.family(), "mythos");
        a.line = Some("Mythos".into());
        assert_eq!(a.family(), "mythos");
        assert_eq!(m("claude-3-7-sonnet-latest", None).family(), "sonnet");
    }

    #[test]
    fn an_aggregators_claude_and_gpt_models_keep_their_families() {
        let on = |id: &str| ModelInfo::new(id, "", None).on("ai-gateway.vercel.sh");
        let families: Vec<String> = ["anthropic/claude-opus-5.5", "anthropic/claude-sonnet-5.5", "openai/gpt-6.3-astra", "openai/gpt-5.5", "zai/glm-5.3"].map(|id| on(id).family()).into();
        assert_eq!(families, ["opus", "sonnet", "astra", "gpt", "glm"]);
        let list = ModelList::new(["anthropic/claude-opus-5.5", "anthropic/claude-sonnet-5.5", "anthropic/claude-haiku-5.5"].map(on).into());
        assert_eq!((list.latest.len(), list.older.len()), (3, 0), "each Claude line leads");
    }

    #[test]
    fn find_takes_every_name_form_and_labels_fall_back_to_the_id() {
        let list = ModelList::new(vec![ModelInfo::new("claude-sonnet-5-5", "Claude Sonnet 5.5", None), m("claude-x-1", None)]);
        for name in ["sonnet-5-5", "claude-sonnet-5-5", "anthropic/claude-sonnet-5-5"] {
            assert_eq!(list.find(name).map(|m| m.label()), Some("Claude Sonnet 5.5"));
        }
        assert_eq!(list.find("x-1").map(|m| (m.label(), m.short())), Some(("claude-x-1", "x-1")));
        assert!(list.find("openai/gpt-5").is_none());
    }
}
