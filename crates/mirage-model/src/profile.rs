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

    /// The tools a model whose requests speak `speaks`'s API ([`crate::Request::speaks`]) gets on this profile.
    pub fn kit(self, speaks: &Provider) -> Kit {
        match (self, speaks) {
            (Profile::Neutral, _) => Kit::Neutral,
            (Profile::Native, Provider::OpenAi) => Kit::WebRun,
            (Profile::Native, Provider::Anthropic | Provider::Endpoint(_)) => Kit::Claude,
        }
    }

    /// Why `model` has no native profile, or None where it may have one, before any route is read. Native tools
    /// are the maker's, so they need a model whose maker mirage knows: an endpoint's model has one only where its
    /// id names a model by its maker's spelling rule ([`crate::identify`]), and then only over a route known to
    /// carry them: a run's, read before its first call, in its maker's API; never a chat's.
    pub fn native_unavailable(model: &str, route: RouteRead) -> Option<String> {
        let identity = crate::maker(model);
        match (resolve(model).map(|(provider, _)| provider), identity, route) {
            (Err(e), _, _) => Some(e.to_string()),
            (Ok(Provider::Anthropic | Provider::OpenAi), _, _) => None,
            (Ok(Provider::Endpoint(_)), None, _) => Some(Profile::unknown(model)),
            (Ok(Provider::Endpoint(_)), Some(_), RouteRead::Never) => Some(format!("{model} is on a custom endpoint whose route wasn't read, and its maker's tools need one known to carry them")),
            (Ok(Provider::Endpoint(_)), Some(identity), RouteRead::Ahead(Some(api))) if identity.api() != api => Some(format!(
                "{model} is {}, whose maker's tools and settings are spoken in the {} API, not the {} API {model}@{} names",
                identity.name(),
                identity.api().as_str(),
                api.as_str(),
                api.as_str()
            )),
            (Ok(Provider::Endpoint(_)), Some(_), RouteRead::Ahead(_)) => None,
        }
    }

    /// The tools `model` gets on this profile, as the app says them: an endpoint's model's maker's where its id
    /// names one.
    pub fn tools_of(self, model: &str) -> &'static str {
        let maker = crate::maker(model).map(|identity| identity.provider);
        self.kit(&maker.or_else(|| resolve(model).ok().map(|(provider, _)| provider)).unwrap_or_default()).label()
    }

    /// Why an endpoint's model whose id names nothing mirage knows has no native profile.
    pub fn unknown(model: &str) -> String {
        format!("{model} is on a custom endpoint, and its id names no model whose maker mirage knows, so it has no maker's tools to give")
    }

    /// The profile `model` runs on: `asked` when given, which may only be native where it can be had
    /// (`unavailable` says why not, as [`native_unavailable`](Self::native_unavailable) or a read route does); else
    /// native where it can be, else neutral. The note says which and why when nothing was asked.
    pub fn settle_on(asked: Option<Profile>, model: &str, unavailable: Option<String>) -> Result<Settled, String> {
        match (asked, unavailable) {
            (Some(Profile::Native), Some(why)) => Err(format!("{why}; run it with --profile neutral")),
            (Some(profile), _) => Ok(Settled { profile, note: None }),
            (None, None) => Ok(Settled { profile: Profile::Native, note: Some(format!("{model} runs on the native profile: its maker's own web tools")) }),
            (None, Some(why)) => Ok(Settled { profile: Profile::Neutral, note: Some(format!("{model} runs on the neutral profile: {why}")) }),
        }
    }
}

/// The web tools one model is given: a [`Profile`] read for the API its requests speak.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kit {
    /// Claude's `web_search` and `web_fetch`.
    Claude,
    /// GPT's `web.run`.
    WebRun,
    /// LangChain's `brave_search` and deepagents' `fetch_url`.
    Neutral,
}

impl Kit {
    /// As the app says them.
    pub fn label(self) -> &'static str {
        match self {
            Kit::Claude => "Claude's web_search and web_fetch",
            Kit::WebRun => "GPT's web.run",
            Kit::Neutral => "LangChain's brave_search and deepagents' fetch_url",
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

/// Whether a model's route is read before its first call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteRead {
    /// A run's: read and probed before its first call, spoken to in the API named where one is.
    Ahead(Option<Api>),
    /// A chat's, which never reads it, since a probe per turn would cost more than the chat.
    Never,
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

    fn settle(asked: Option<Profile>, model: &str, route: RouteRead) -> Result<Settled, String> {
        Profile::settle_on(asked, model, Profile::native_unavailable(model, route))
    }

    #[test]
    fn a_model_runs_native_where_its_maker_is_known() {
        let run = RouteRead::Ahead(None);
        assert_eq!(settle(None, "haiku-5-5", RouteRead::Never).unwrap().profile, Profile::Native);
        assert_eq!(settle(None, "gpt-6-luna", run).unwrap().profile, Profile::Native);
        let endpoint = settle(None, "ai-gateway.vercel.sh/zai/glm-5.3", run).unwrap();
        assert_eq!(endpoint.profile, Profile::Neutral);
        assert!(endpoint.note.unwrap().contains("names no model whose maker mirage knows"));
        assert_eq!(settle(None, "ai-gateway.vercel.sh/anthropic/claude-sonnet-5.5", run).unwrap().profile, Profile::Native, "until its route says otherwise");
        assert_eq!(settle(None, "ai-gateway.vercel.sh/anthropic/claude-sonnet-5.5", RouteRead::Never).unwrap().profile, Profile::Neutral, "a chat's");
        assert!(Profile::native_unavailable("ai-gateway.vercel.sh/anthropic/claude-sonnet-5.5", RouteRead::Never).unwrap().contains("route wasn't read"));
        let other_api = Profile::native_unavailable("ai-gateway.vercel.sh/anthropic/claude-sonnet-5.5", RouteRead::Ahead(Some(Api::Responses))).unwrap();
        assert!(other_api.contains("spoken in the messages API, not the responses API"), "{other_api}");
        assert_eq!(Profile::native_unavailable("ai-gateway.vercel.sh/anthropic/claude-sonnet-5.5", RouteRead::Ahead(Some(Api::Messages))), None);
    }

    #[test]
    fn only_native_where_it_cant_be_had_is_refused() {
        assert!(settle(Some(Profile::Native), "localhost:8080/qwen3", RouteRead::Ahead(None)).unwrap_err().contains("--profile neutral"));
        let asked = settle(Some(Profile::Neutral), "haiku-5-5", RouteRead::Never).unwrap();
        assert_eq!(asked, Settled { profile: Profile::Neutral, note: None });
    }

    #[test]
    fn profiles_read_in_any_case() {
        assert_eq!("Neutral".parse::<Profile>(), Ok(Profile::Neutral));
        assert!("excerpts".parse::<Profile>().is_err());
    }
}
