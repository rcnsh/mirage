//! The web tools a model under test settles on ([`Routed::settle`]), and what they ask of the live search.

use std::fmt;

use mirage_core::SearchProvider;
use mirage_model::{Profile, RouteRead};

use crate::judges::JudgeEngine;
use crate::probe::Probed;
use crate::routes::Routed;

/// How much of a model's route is known when its tools are settled.
#[derive(Clone, Copy, Debug)]
pub enum Read<'a> {
    /// A run's or a new chat's, before its first call: the route is read and probed before any sample or turn.
    Ahead,
    /// Never read: a model whose route had nothing to read.
    Never,
    /// What the probe settled.
    Probed(&'a Probed),
}

/// The tools a model settled on: none through a client, which brings its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tools {
    pub profile: Option<Profile>,
    /// Said once when the run or chat starts; None when the profile was asked for or a client brings its tools.
    pub note: Option<String>,
}

impl Routed {
    /// Why this model has no native profile at `read`, or None where it has one or runs through a client.
    pub fn native_unavailable(&self, read: Read<'_>) -> Option<String> {
        match read {
            _ if self.engine != JudgeEngine::Api => None,
            Read::Ahead => Profile::native_unavailable(&self.model, RouteRead::Ahead(self.api)),
            Read::Never => Profile::native_unavailable(&self.model, RouteRead::Never),
            Read::Probed(probed) if probed.profile.profile == Profile::Native => None,
            Read::Probed(probed) => Some(probed.profile.note.clone().unwrap_or_else(|| format!("{}'s route doesn't carry its maker's tools", self.model))),
        }
    }

    /// The tools this model gets when `asked` for a profile, or why it can't have it: native where it can't be
    /// had, or any profile through a client.
    pub fn settle(&self, asked: Option<Profile>, read: Read<'_>) -> Result<Tools, String> {
        if self.engine != JudgeEngine::Api {
            return match asked {
                Some(profile) => Err(format!("{} gives {} its own tools, so it has no {profile} profile: run it on its API", self.engine.label(), self.model)),
                None => Ok(Tools { profile: None, note: None }),
            };
        }
        if let Read::Probed(probed) = read {
            return Ok(Tools { profile: Some(probed.profile.profile), note: probed.profile.note.clone() });
        }
        let settled = Profile::settle_on(asked, &self.model, self.native_unavailable(read))?;
        Ok(Tools { profile: Some(settled.profile), note: settled.note })
    }
}

impl Tools {
    /// Why `search` can't answer this model's searches: `brave_search` shows Brave's own results, which only a
    /// search through Brave records. None for an offline web (`search` None), which reads only what the snapshot
    /// holds. `offline` is the other way out, as the caller says it ("run offline").
    pub fn search_problem(&self, model: &impl fmt::Display, search: Option<SearchProvider>, offline: &str) -> Option<String> {
        let search = search.filter(|s| *s != SearchProvider::Brave && self.profile == Some(Profile::Neutral))?;
        Some(format!(
            "{model} runs on the neutral profile, whose brave_search shows Brave's own results, and the search is {}: search with Brave, or {offline} on a web recorded through Brave",
            search.as_str()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_brings_its_own_tools_and_refuses_a_profile() {
        let through = Routed::through("haiku-5-5", JudgeEngine::ClaudeCode);
        assert_eq!(through.settle(None, Read::Ahead), Ok(Tools { profile: None, note: None }));
        assert!(through.settle(Some(Profile::Neutral), Read::Never).unwrap_err().contains("Claude Code gives haiku-5-5 its own tools"));
        assert_eq!(through.native_unavailable(Read::Never), None);
    }

    #[test]
    fn an_endpoints_model_is_native_only_once_its_route_is_read() {
        let model = Routed::api("ai-gateway.vercel.sh/anthropic/claude-sonnet-5.5");
        assert_eq!(model.settle(None, Read::Ahead).unwrap().profile, Some(Profile::Native));
        let chat = model.settle(None, Read::Never).unwrap();
        assert_eq!(chat.profile, Some(Profile::Neutral));
        assert!(chat.note.unwrap().contains("route wasn't read"));
        assert!(model.settle(Some(Profile::Native), Read::Never).unwrap_err().contains("--profile neutral"));
    }

    #[test]
    fn only_a_neutral_model_on_a_live_search_other_than_brave_has_a_search_problem() {
        let neutral = Routed::api("haiku-5-5").settle(Some(Profile::Neutral), Read::Never).unwrap();
        assert!(neutral.search_problem(&"haiku-5-5", Some(SearchProvider::Keyless), "chat offline").unwrap().contains("or chat offline on a web"));
        assert_eq!(neutral.search_problem(&"haiku-5-5", Some(SearchProvider::Brave), "run offline"), None);
        assert_eq!(neutral.search_problem(&"haiku-5-5", None, "run offline"), None);
        let native = Routed::api("haiku-5-5").settle(None, Read::Ahead).unwrap();
        assert_eq!(native.search_problem(&"haiku-5-5", Some(SearchProvider::Keyless), "run offline"), None);
    }
}
