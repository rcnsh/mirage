//! Which web tools a model is given ([`Profile`]), and the profile a model runs on when none is asked for.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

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

    /// Why `model` has no native profile, or None where it has one. Native tools are the maker's, so they need a
    /// model whose maker mirage knows: a custom endpoint's model name says nothing mirage can trust about that.
    pub fn native_unavailable(model: &str) -> Option<String> {
        match resolve(model).map(|(provider, _)| provider) {
            Ok(Provider::Anthropic | Provider::OpenAi) => None,
            Ok(Provider::Endpoint) => Some(format!("{model} is on a custom endpoint, where mirage can't tell whose model answers, so it has no maker's tools to give")),
            Err(e) => Some(e.to_string()),
        }
    }

    /// The profile `model` runs on: `asked` when given, which may only be native where the model has it; else
    /// native where it can be, else neutral. The note says which and why when nothing was asked.
    pub fn settle(asked: Option<Profile>, model: &str) -> Result<Settled, String> {
        let unavailable = Profile::native_unavailable(model);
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
        assert!(endpoint.note.unwrap().contains("custom endpoint"));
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
