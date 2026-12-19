//! A model and what reaches it, written as `-m` and `--judge` take it: `MODEL[@ROUTE]`.

use std::fmt;

use mirage_model::Api;
use mirage_model::names::{Provider, inspect_name, resolve};

use crate::judges::JudgeEngine;

/// `api` names the API spoken to an endpoint; `None` is the endpoint's first.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Routed {
    pub model: String,
    pub engine: JudgeEngine,
    pub api: Option<Api>,
}

const ROUTES: &str = "@claude-code, @codex, or for an endpoint's model @messages or @responses";

impl Routed {
    pub fn api(model: impl Into<String>) -> Routed {
        Routed { model: model.into(), engine: JudgeEngine::Api, api: None }
    }

    pub fn through(model: impl Into<String>, engine: JudgeEngine) -> Routed {
        Routed { model: model.into(), engine, api: None }
    }

    pub fn parse(text: &str) -> Result<Routed, String> {
        let routed = Routed::read(text)?;
        routed.check()?;
        Ok(routed)
    }

    /// [`Routed::parse`] without [`Routed::check`], for a caller that rewrites the model's name first (an
    /// endpoint's short name). Splits at the last `@` only where a route follows it, so a provider's id with an
    /// `@` in it (`claude-3-5-sonnet@20240620` on Vertex) stays one name.
    pub fn read(text: &str) -> Result<Routed, String> {
        let text = text.trim();
        let (model, route) = match text.rsplit_once('@') {
            Some((model, route)) if route_of(route).is_some() => (model.trim(), route_of(route)),
            Some((_, route)) if near_route(route) => {
                return Err(format!("'{text}': no route is called @{route}: use {ROUTES}"));
            }
            _ => (text, None),
        };
        if model.is_empty() {
            return Err(format!("'{text}' names no model"));
        }
        let (engine, api) = route.unwrap_or((JudgeEngine::Api, None));
        Ok(Routed { model: model.to_owned(), engine, api })
    }

    /// As `--judge` takes it: [`Routed::read`], or a client alone (`@codex`), which judges with that
    /// client's default model, left empty here.
    pub fn read_judge(text: &str) -> Result<Routed, String> {
        let text = text.trim();
        match text.strip_prefix('@').map(route_of) {
            Some(Some((engine, None))) => Ok(Routed::through("", engine)),
            Some(Some((_, Some(api)))) => Err(format!("'{text}': @{} goes after an endpoint's model", api.as_str())),
            Some(None) | None => Routed::read(text),
        }
    }

    /// Why this route can't reach this model, whatever the machine has.
    pub fn check(&self) -> Result<(), String> {
        let (provider, _) = resolve(&self.model).map_err(|e| e.to_string())?;
        if let Some(runs) = self.engine.provider()
            && runs != provider
        {
            return Err(format!("{} runs {} models only, not '{}'", self.engine.label(), runs.label(), self.model));
        }
        if let Some(api) = self.api
            && provider != Provider::Endpoint
        {
            return Err(format!("@{} is for an endpoint's model; '{}' is spoken to in its provider's own API", api.as_str(), self.model));
        }
        Ok(())
    }

    /// The same model on the same route, however its name is spelled.
    pub fn same(&self, other: &Routed) -> bool {
        inspect_name(&self.model) == inspect_name(&other.model) && self.engine == other.engine && self.api == other.api
    }

    /// As [`Display`](fmt::Display) writes it, with the model's short name ([`mirage_model::names::short`]).
    pub fn short(&self) -> String {
        let model = mirage_model::names::short(&self.model);
        match self.route() {
            Some(route) => format!("{model}@{route}"),
            None => model.to_owned(),
        }
    }

    pub fn route(&self) -> Option<&'static str> {
        match (self.engine, self.api) {
            (JudgeEngine::Api, None) => None,
            (JudgeEngine::Api, Some(api)) => Some(api.as_str()),
            (client, _) => Some(client.as_str()),
        }
    }
}

impl fmt::Display for Routed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.route() {
            Some(route) => write!(f, "{}@{route}", self.model),
            None => f.write_str(&self.model),
        }
    }
}

/// A suffix that reads as a mistyped route (`@claude`, `@claudecode`, `@response`) rather than part of an id
/// (`@20240620`, `@instruct`, `@latest`).
fn near_route(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    ["claude", "codex", "message", "response"].iter().any(|route| text.contains(route))
}

fn route_of(text: &str) -> Option<(JudgeEngine, Option<Api>)> {
    match text {
        "messages" => Some((JudgeEngine::Api, Some(Api::Messages))),
        "responses" => Some((JudgeEngine::Api, Some(Api::Responses))),
        _ => JudgeEngine::ALL.into_iter().find(|e| *e != JudgeEngine::Api && e.as_str() == text).map(|e| (e, None)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_route_follows_the_model_after_an_at() {
        assert_eq!(Routed::parse("opus-5-5"), Ok(Routed::api("opus-5-5")));
        assert_eq!(Routed::parse(" opus-5-5@claude-code "), Ok(Routed::through("opus-5-5", JudgeEngine::ClaudeCode)));
        assert_eq!(Routed::parse("gpt-6-luna@codex"), Ok(Routed::through("gpt-6-luna", JudgeEngine::Codex)));
        let glm = Routed::parse("ai-gateway.vercel.sh/zai/glm-5.3@responses").unwrap();
        assert_eq!((glm.model.as_str(), glm.engine, glm.api), ("ai-gateway.vercel.sh/zai/glm-5.3", JudgeEngine::Api, Some(Api::Responses)));
        for text in ["opus-5-5", "opus-5-5@claude-code", "gpt-6-luna@codex", "localhost:8080/qwen3@messages"] {
            assert_eq!(Routed::parse(text).unwrap().to_string(), text, "written back as given");
        }
    }

    #[test]
    fn an_at_that_names_no_route_is_part_of_the_name() {
        assert_eq!(Routed::parse("anthropic/claude-3-5-sonnet@20240620").map(|r| r.model), Ok("anthropic/claude-3-5-sonnet@20240620".to_owned()));
        assert_eq!(Routed::read("localhost:8080/llama3@instruct").map(|r| r.model), Ok("localhost:8080/llama3@instruct".to_owned()), "an id's own suffix");
        assert_eq!(Routed::parse("opus-5-5@claude"), Err("'opus-5-5@claude': no route is called @claude: use @claude-code, @codex, or for an endpoint's model @messages or @responses".to_owned()));
        assert_eq!(Routed::parse("@codex"), Err("'@codex' names no model".to_owned()));
        assert_eq!(Routed::read_judge("@codex"), Ok(Routed::through("", JudgeEngine::Codex)), "a judge may name its client alone");
        assert_eq!(Routed::read_judge("@responses"), Err("'@responses': @responses goes after an endpoint's model".to_owned()));
        assert_eq!(Routed::read_judge("opus-5-5@claude-code"), Routed::read("opus-5-5@claude-code"));
    }

    #[test]
    fn a_route_takes_only_the_models_it_can_reach() {
        assert_eq!(Routed::parse("gpt-6-luna@claude-code"), Err("Claude Code runs Anthropic models only, not 'gpt-6-luna'".to_owned()));
        assert_eq!(Routed::parse("opus-5-5@codex"), Err("Codex runs OpenAI models only, not 'opus-5-5'".to_owned()));
        assert_eq!(Routed::parse("ai-gateway.vercel.sh/zai/glm-5.3@claude-code"), Err("Claude Code runs Anthropic models only, not 'ai-gateway.vercel.sh/zai/glm-5.3'".to_owned()));
        assert_eq!(Routed::parse("opus-5-5@responses"), Err("@responses is for an endpoint's model; 'opus-5-5' is spoken to in its provider's own API".to_owned()));
        assert!(Routed::parse("mystery/model").is_err());
    }

    #[test]
    fn one_model_on_two_routes_is_two_subjects() {
        let api = Routed::api("haiku-5-5");
        assert!(api.same(&Routed::api("anthropic/claude-haiku-5-5")));
        assert!(!api.same(&Routed::through("haiku-5-5", JudgeEngine::ClaudeCode)));
    }
}
