//! Which model an endpoint's id names ([`identify`]), and what a run reads of its route before its first call
//! ([`Route`]).

use serde::{Deserialize, Serialize};

use crate::endpoint::Api;
use crate::names::{Provider, resolve};
use crate::reasoning::Levels;

/// A model on its maker's API, which an endpoint's id was read as.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Identity {
    pub provider: Provider,
    /// Its id on its maker's API (`claude-sonnet-5-5`).
    pub id: String,
}

impl Identity {
    /// As a name mirage takes for the model on its maker's API (`anthropic/claude-sonnet-5-5`).
    pub fn name(&self) -> String {
        format!("{}/{}", self.provider.as_str(), self.id)
    }

    /// The API its maker's settings and tools are spoken in: Claude's are the Messages API's, GPT's the
    /// Responses API's.
    pub fn api(&self) -> Api {
        match self.provider {
            Provider::OpenAi => Api::Responses,
            Provider::Anthropic | Provider::Endpoint(_) => Api::Messages,
        }
    }
}

/// Kept as its [`Identity::name`], which names it alone.
impl Serialize for Identity {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.name())
    }
}

impl<'de> Deserialize<'de> for Identity {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        match resolve(&name) {
            Ok((provider, id)) if provider.host().is_none() => Ok(Identity { provider, id }),
            _ => Err(serde::de::Error::custom(format!("'{name}' names no model on its maker's API"))),
        }
    }
}

/// The model an endpoint's own id names (`anthropic/claude-sonnet-5.5`): its maker is the id's first part, which
/// the endpoint's `owned_by` must agree with where its list gives one, and the rest is read by that maker's
/// spelling rule alone. An aggregator writes a Claude version with dots where Anthropic writes dashes; a GPT id is
/// as OpenAI writes it. Any other id is no model mirage knows, since a rule beyond these would be a guess.
pub fn identify(id: &str, owned_by: Option<&str>) -> Option<Identity> {
    let (maker, rest) = id.split_once('/')?;
    let maker = maker.to_ascii_lowercase();
    if rest.contains('/') || owned_by.is_some_and(|owner| !owner.eq_ignore_ascii_case(&maker)) {
        return None;
    }
    let (provider, model) = match maker.as_str() {
        "anthropic" if rest.starts_with("claude-") => (Provider::Anthropic, rest.replace('.', "-")),
        "openai" if rest.starts_with("gpt-") => (Provider::OpenAi, rest.to_owned()),
        _ => return None,
    };
    let identity = Identity { provider, id: model };
    matches!(resolve(&identity.name()), Ok((p, id)) if p == identity.provider && id == identity.id).then_some(identity)
}

/// The model an endpoint's model's id names (`ai-gateway.vercel.sh/anthropic/claude-sonnet-5.5`), as its name
/// alone says, before any list of the endpoint's is read. None for a model on its provider's own API.
pub fn maker(model: &str) -> Option<Identity> {
    crate::names::endpoint(model).and_then(|(_, id)| identify(id, None))
}

/// An endpoint's model as a run reads it before its first call: the endpoint, the API mirage speaks to it in,
/// the model its id names and the levels its list gives.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Route {
    pub host: String,
    /// The endpoint's own id for the model, as its requests name it.
    pub slug: String,
    pub api: Api,
    pub identity: Option<Identity>,
    /// Its levels as the endpoint lists them.
    pub levels: Option<Levels>,
    /// Why the endpoint's list couldn't be read, where it couldn't; the identity is then read from the id alone.
    pub unlisted: Option<String>,
}

impl Route {
    /// The identity, where the route speaks its maker's API, so a request can carry the maker's settings and the
    /// model its maker's tools.
    pub fn makers(&self) -> Option<&Identity> {
        self.identity.as_ref().filter(|identity| identity.api() == self.api)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_makers_id_is_read_by_its_spelling_rule_alone() {
        let claude = identify("anthropic/claude-sonnet-5.5", Some("anthropic")).unwrap();
        assert_eq!((&claude.provider, claude.id.as_str(), claude.name().as_str()), (&Provider::Anthropic, "claude-sonnet-5-5", "anthropic/claude-sonnet-5-5"));
        assert_eq!(claude.api(), Api::Messages);
        let gpt = identify("openai/gpt-6.3-astra", None).unwrap();
        assert_eq!((&gpt.provider, gpt.id.as_str(), gpt.api()), (&Provider::OpenAi, "gpt-6.3-astra", Api::Responses), "GPT's dots are its own");
        for unknown in ["zai/glm-5.3", "claude-sonnet-5-5", "anthropic/sonnet", "openai/o3", "anthropic/claude-x/y", "meta/llama-4"] {
            assert_eq!(identify(unknown, None), None, "{unknown}");
        }
        assert_eq!(identify("anthropic/claude-sonnet-5.5", Some("bedrock")), None, "the endpoint's own word wins");
    }

    #[test]
    fn a_route_is_kept_and_read_back_as_it_was() {
        let levels = Levels::new(&["low", "high"], None, "gw.example's model list");
        let route = Route { host: "gw.example".into(), slug: "openai/gpt-6-luna".into(), api: Api::Responses, identity: identify("openai/gpt-6-luna", None), levels: Some(levels), unlisted: None };
        let kept = serde_json::to_value(&route).unwrap();
        assert_eq!((&kept["identity"], &kept["api"]), (&serde_json::json!("openai/gpt-6-luna"), &serde_json::json!("responses")));
        assert_eq!(serde_json::from_value::<Route>(kept.clone()).unwrap(), route);
        let mut other = kept;
        other["identity"] = serde_json::json!("gw.example/openai/gpt-6-luna");
        assert!(serde_json::from_value::<Route>(other).is_err(), "an identity is a maker's own model");
    }

    #[test]
    fn a_route_carries_its_makers_settings_only_in_its_makers_api() {
        let route = |slug: &str, api| Route { host: "gw.example".into(), slug: slug.into(), api, identity: identify(slug, None), levels: None, unlisted: None };
        assert!(route("anthropic/claude-sonnet-5.5", Api::Messages).makers().is_some());
        assert!(route("anthropic/claude-sonnet-5.5", Api::Responses).makers().is_none());
        assert!(route("openai/gpt-6-luna", Api::Responses).makers().is_some());
        assert!(route("zai/glm-5.3", Api::Messages).makers().is_none());
    }
}
