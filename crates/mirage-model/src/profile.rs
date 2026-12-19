//! Which web tools a model is given ([`Profile`]), and the profile a model runs on when none is asked for.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::Api;
use crate::names::{Provider, resolve};

/// The web tools a run or Direct chat gives its model. Native is the maker's own (Claude's `web_search` and
/// `web_fetch`, GPT's `web.run`), neutral is what a typical LangChain agent gives any model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    #[default]
    Native,
    Neutral,
}

impl Profile {
    pub const ALL: [Profile; 2] = [Profile::Native, Profile::Neutral];

    pub fn as_str(self) -> &'static str {
        match self {
            Profile::Native => "native",
            Profile::Neutral => "neutral",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Profile::Native => "Native",
            Profile::Neutral => "Neutral",
        }
    }

    /// The tools a model of `provider` gets on this profile, as the app says them.
    pub fn tools(self, provider: Provider) -> &'static str {
        match (self, provider) {
            (Profile::Neutral, _) => "LangChain's brave_search and deepagents' fetch_url",
            (Profile::Native, Provider::OpenAi) => "GPT's web.run",
            (Profile::Native, Provider::Anthropic | Provider::Endpoint) => "Claude's web_search and web_fetch",
        }
    }

    /// Why `model` has no native profile, or None where it may have one. Native tools are the maker's, so they
    /// need a model whose maker mirage knows: an endpoint's model has one only where its id names a model by its
    /// maker's spelling rule ([`crate::identify`]), and then only if its route carries it, which a run reads before
    /// its first call.
    pub fn native_unavailable(model: &str) -> Option<String> {
        match resolve(model).map(|(provider, _)| provider) {
            Ok(Provider::Anthropic | Provider::OpenAi) => None,
            Ok(Provider::Endpoint) => match crate::names::endpoint(model).and_then(|(_, id)| crate::identify(id, None)) {
                Some(_) => None,
                None => Some(Profile::unknown(model)),
            },
            Err(e) => Some(e.to_string()),
        }
    }

    /// As [`native_unavailable`](Self::native_unavailable), for `model` spoken to in `api` where one is named: an
    /// endpoint's model whose maker speaks another API has no maker's tools there.
    pub fn native_unavailable_over(model: &str, api: Option<Api>) -> Option<String> {
        let identity = crate::names::endpoint(model).and_then(|(_, id)| crate::identify(id, None));
        match (identity, api) {
            (Some(identity), Some(api)) if identity.api() != api => Some(format!(
                "{model} is {}, whose maker's tools and settings are spoken in the {} API, not the {} API {model}@{} names",
                identity.name(),
                identity.api().as_str(),
                api.as_str(),
                api.as_str()
            )),
            _ => Profile::native_unavailable(model),
        }
    }

    /// The tools `model` gets on this profile, as the app says them: an endpoint's model's maker's where its id
    /// names one.
    pub fn tools_of(self, model: &str) -> &'static str {
        let maker = crate::names::endpoint(model).and_then(|(_, id)| crate::identify(id, None)).map(|identity| identity.provider);
        self.tools(maker.or_else(|| resolve(model).ok().map(|(provider, _)| provider)).unwrap_or(Provider::Endpoint))
    }

    /// The profile `model` runs on: `asked` when given, which may only be native where the model has it; else
    /// native where it can be, else neutral. The note says which and why when nothing was asked.
    pub fn settle(asked: Option<Profile>, model: &str) -> Result<Settled, String> {
        Profile::settle_on(asked, model, Profile::native_unavailable(model))
    }

    /// As [`settle`](Self::settle), for a model on a custom endpoint whose route isn't read (a chat's, or a run's
    /// whose endpoint gave none): its model runs neutral, since native needs a route known to carry it.
    pub fn settle_unrouted(asked: Option<Profile>, model: &str) -> Result<Settled, String> {
        let unrouted = crate::names::endpoint(model).map(|_| format!("{model} is on a custom endpoint whose route wasn't read, and its maker's tools need one known to carry them"));
        Profile::settle_on(asked, model, unrouted.or_else(|| Profile::native_unavailable(model)))
    }

    /// Why an endpoint's model whose id names nothing mirage knows has no native profile.
    pub fn unknown(model: &str) -> String {
        format!("{model} is on a custom endpoint, and its id names no model whose maker mirage knows, so it has no maker's tools to give")
    }

    /// As [`settle`](Self::settle), with why native can't be had, where it can't.
    pub fn settle_on(asked: Option<Profile>, model: &str, unavailable: Option<String>) -> Result<Settled, String> {
        match (asked, unavailable) {
            (Some(Profile::Native), Some(why)) => Err(format!("{why}; run it with --profile neutral")),
            (Some(profile), _) => Ok(Settled { profile, note: None }),
            (None, None) => Ok(Settled { profile: Profile::Native, note: Some(format!("{model} runs on the native profile: its maker's own web tools")) }),
            (None, Some(why)) => Ok(Settled { profile: Profile::Neutral, note: Some(format!("{model} runs on the neutral profile: {why}")) }),
        }
    }
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Profile {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        Profile::ALL.into_iter().find(|p| p.as_str().eq_ignore_ascii_case(s.trim())).ok_or_else(|| format!("{s}: the profiles are native and neutral"))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settled {
    pub profile: Profile,
    /// Said once when the run starts; None when the profile was asked for.
    pub note: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_runs_native_where_its_maker_is_known() {
        assert_eq!(Profile::settle(None, "haiku-5-5").unwrap().profile, Profile::Native);
        assert_eq!(Profile::settle(None, "gpt-6-luna").unwrap().profile, Profile::Native);
        let endpoint = Profile::settle(None, "ai-gateway.vercel.sh/zai/glm-5.3").unwrap();
        assert_eq!(endpoint.profile, Profile::Neutral);
        assert!(endpoint.note.unwrap().contains("names no model whose maker mirage knows"));
        assert_eq!(Profile::settle(None, "ai-gateway.vercel.sh/anthropic/claude-sonnet-5.5").unwrap().profile, Profile::Native, "until its route says otherwise");
        let chat = Profile::settle_unrouted(None, "ai-gateway.vercel.sh/anthropic/claude-sonnet-5.5").unwrap();
        assert_eq!(chat.profile, Profile::Neutral);
        assert!(Profile::settle_unrouted(Some(Profile::Native), "ai-gateway.vercel.sh/anthropic/claude-sonnet-5.5").unwrap_err().contains("route wasn't read"));
    }

    #[test]
    fn only_native_on_an_endpoint_is_refused() {
        assert!(Profile::settle(Some(Profile::Native), "localhost:8080/qwen3").unwrap_err().contains("--profile neutral"));
        let asked = Profile::settle(Some(Profile::Neutral), "haiku-5-5").unwrap();
        assert_eq!(asked, Settled { profile: Profile::Neutral, note: None });
    }

    #[test]
    fn profiles_read_in_any_case() {
        assert_eq!("Neutral".parse::<Profile>(), Ok(Profile::Neutral));
        assert!("excerpts".parse::<Profile>().is_err());
    }
}
