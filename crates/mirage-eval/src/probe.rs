//! An endpoint's model before a run's or a chat's first call: the profile and level it settles on over its route, and the
//! probe that checks the route carries them.

use mirage_model::reasoning::{self, Levels, Reasoning};
use mirage_model::{ContentBlock, Error, Message, Model, Profile, Route, Settled};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::turn::Subject;

/// A route as its probe settled it: what was read, whether requests over it carry the maker's settings, and what
/// the probe answered. A run's model and judge and a chat on an endpoint each hold one, and a chat keeps its own in
/// its file (`ChatRoute`), so every reader derives the request, the levels and the provenance the same way.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProbedRoute {
    #[serde(flatten)]
    pub route: Route,
    /// Whether requests carry the model's maker's settings: where the route speaks the maker's API and took them.
    pub makers: bool,
    pub probe: Probe,
}

impl ProbedRoute {
    /// The route requests are built for ([`mirage_model::Request::for_route`]): None where they are the plain
    /// endpoint's.
    pub fn speaking(&self) -> Option<&Route> {
        self.makers.then_some(&self.route)
    }

    /// Whether the route refused its maker's settings, so its requests are the endpoint's plain one.
    pub fn fell_back(&self) -> bool {
        !self.makers && self.route.makers().is_some()
    }

    /// Why the route refused its maker's settings, where it did.
    pub fn refused(&self) -> Option<&str> {
        self.probe.refused.as_deref()
    }

    /// The levels a request can ask for: none after a fall back, since its probe asked for none; else the route's
    /// own, with its maker's default where its maker's settings are sent.
    pub fn levels(&self) -> Option<Levels> {
        if self.fell_back() { None } else { offered(&self.route, self.makers) }
    }

    /// The level `asked` gives `model` here; a level after a fall back is refused, since the plain request the
    /// probe settled on asks for none.
    pub fn level(&self, model: &str, asked: &Reasoning) -> Result<Option<String>, String> {
        if self.fell_back() && !asked.is_default() {
            return Err(format!("{} refused {model}'s maker's settings, so it runs at default", self.route.host));
        }
        reasoning::resolve_level(model, self.levels().as_ref(), asked)
    }

    /// The route as `provenance.route` and `provenance.judge_route` record it: the id sent, the model it was read
    /// as, the API, whether the maker's settings were sent, and what its probe answered.
    pub fn provenance(&self) -> Value {
        let route = &self.route;
        json!({
            "host": route.host,
            "slug": route.slug,
            "identity": route.identity.as_ref().map(|i| i.name()),
            "api": route.api.as_str(),
            "makers_settings": self.makers,
            "unlisted": route.unlisted,
            "probe": self.probe,
        })
    }
}

/// `route`'s levels where its requests do (`makers`) or don't carry the maker's settings.
fn offered(route: &Route, makers: bool) -> Option<Levels> {
    let maker = route.makers().filter(|_| makers).map(|identity| identity.name());
    reasoning::over_route(route.levels.clone(), maker.as_deref())
}

/// What a run or a new chat settled for a model on an endpoint before its first call.
#[derive(Clone, Debug, PartialEq)]
pub struct Probed {
    pub route: ProbedRoute,
    pub profile: Settled,
    pub level: Option<String>,
    /// What the run says of it when it starts: its profile and why, and what its route answered.
    pub notes: Vec<String>,
}

/// A judge before its first verdict: the level it resolved to, and what its route settled where it is on an
/// endpoint whose route is its maker's.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JudgeSetup {
    pub level: Option<String>,
    pub route: Option<ProbedRoute>,
    /// What the judge's route answered, where it was probed.
    pub notes: Vec<String>,
}

impl JudgeSetup {
    /// The route its verdict requests are built for; None where they are the plain endpoint's or a provider's.
    pub fn speaking(&self) -> Option<&Route> {
        self.route.as_ref().and_then(ProbedRoute::speaking)
    }
}

/// One request with the run's settings and tools, and where reasoning came back, a second that sends it back.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Probe {
    pub answered: bool,
    /// What reasoning came back: `summarized` (readable text, signed), `encrypted` (signed, no text) or `none`.
    pub reasoning: Option<String>,
    /// Whether the route took that reasoning back; None where none came back or the reply called a tool.
    pub returned: Option<bool>,
    pub error: Option<String>,
    /// Why the route refused the model's maker's settings, on the plain request's probe sent after that.
    pub refused: Option<String>,
}

impl Probe {
    /// Why the route doesn't carry what the probe sent, if it doesn't.
    fn refusal(&self) -> Option<String> {
        match (&self.error, self.returned) {
            (Some(error), _) => Some(format!("it refused the request: {error}")),
            (None, Some(false)) => Some("it refused the model's reasoning sent back, which every turn after a tool call sends".to_owned()),
            _ => None,
        }
    }
}

/// Asks nothing of the tools, so a model that calls one anyway has answered all the probe needs.
const PROBE_PROMPT: &str = "This is a connection check. Reply with the single word: ready.";

/// The profile and level `model` runs at over `route`, probed with the run's settings and tools. Where the route
/// refuses its maker's settings, a model that asked for neither native nor a level runs plain and neutral, and
/// the note says why; one that asked is refused. A probe the route didn't answer (a rate limit, an outage, the
/// network) fails the run, since it says nothing of what the route carries.
pub async fn settle(model: &dyn Model, name: &str, asked: Option<Profile>, level: &Reasoning, route: Route) -> Result<Probed, String> {
    let mut notes = Vec::new();
    let makers = route.makers().cloned();
    let unavailable = match (&makers, &route.identity) {
        (Some(_), _) => None,
        (None, Some(identity)) => Some(format!(
            "{name} is {}, whose maker's tools and settings are spoken in the {} API, and mirage speaks the {} API to {} ({name}@{} speaks the other)",
            identity.name(),
            identity.api().as_str(),
            route.api.as_str(),
            route.host,
            identity.api().as_str(),
        )),
        (None, None) => Some(Profile::unknown(name)),
    };
    let profile = Profile::settle_on(asked, name, unavailable)?;
    reasoning::resolve_level(name, offered(&route, makers.is_some()).as_ref(), level)?;
    // The level as the samples send it: none at default, whatever it resolves to.
    let probe = send_probe(model, name, &route, subject_request(model, name, &route, makers.is_some(), profile.profile, level.level()), true).await?;
    let (route, profile) = match probe.refusal() {
        None => {
            notes.extend(profile.note.clone());
            (ProbedRoute { route, makers: makers.is_some(), probe }, profile)
        }
        Some(why) => {
            let chose = asked != Some(Profile::Native) && level.is_default();
            if makers.is_none() || !chose {
                let asked = if makers.is_some() { " with its maker's settings" } else { "" };
                return Err(format!("{} didn't carry {name}'s probe{asked}: {why}", route.host));
            }
            let profile = Profile::settle_on(Some(Profile::Neutral), name, None)?;
            let plain = send_probe(model, name, &route, subject_request(model, name, &route, false, profile.profile, None), true).await?;
            if let Some(plain_why) = plain.refusal() {
                return Err(format!("{} didn't carry {name}'s probe: {plain_why}", route.host));
            }
            notes.push(format!("{name} runs on the neutral profile with the endpoint's plain request: {} refused its maker's settings ({why})", route.host));
            (ProbedRoute { route, makers: false, probe: Probe { refused: Some(why), ..plain } }, profile)
        }
    };
    let level = route.level(name, level)?;
    notes.push(said(name, &route.route, &route.probe));
    Ok(Probed { route, profile, level, notes })
}

/// The judge `name` on `model` before its first verdict, the one way a run and a chat export settle theirs. On an
/// endpoint whose route is its maker's, the route is probed once with the request a verdict sends and its
/// verdicts carry the maker's settings; a judge whose name names no maker's model reads no route and makes no
/// call here. A verdict is one call, so no reasoning is ever sent back and nothing probes that. Where the route
/// refuses the maker's settings and takes the plain request, a judge asked for no level sends that and the note
/// says why; one asked for a level, or refused the plain request too, fails.
pub async fn judge_setup(model: &dyn Model, name: &str, level: &Reasoning) -> Result<JudgeSetup, String> {
    let origin = model.provenance_for(name).origin;
    let route = match mirage_model::maker(name) {
        Some(_) => model.route(name).await,
        None => None,
    };
    let Some(route) = route else { return Ok(JudgeSetup { level: reasoning::level(name, level, origin, model.levels(name)).await?, ..JudgeSetup::default() }) };
    if route.makers().is_none() {
        return Ok(JudgeSetup { level: reasoning::level(name, level, origin, std::future::ready(route.levels)).await?, ..JudgeSetup::default() });
    }
    reasoning::resolve_level(name, offered(&route, true).as_ref(), level)?;
    let probe = send_probe(model, name, &route, crate::judge::request(name, Some(&route), level.level()), false).await?;
    let (route, notes) = match probe.refusal() {
        None => {
            let note = format!("the judge {}", said(name, &route, &probe));
            (ProbedRoute { route, makers: true, probe }, vec![note])
        }
        Some(why) => {
            let host = &route.host;
            if !level.is_default() {
                return Err(format!("{host} didn't carry {name}'s probe with its maker's settings: {why}"));
            }
            let plain = send_probe(model, name, &route, crate::judge::request(name, None, None), false).await?;
            if let Some(plain_why) = plain.refusal() {
                return Err(format!("{host} didn't carry {name}'s probe: {plain_why}"));
            }
            let note = format!("the judge {name} sends the endpoint's plain request: {host} refused its maker's settings ({why})");
            (ProbedRoute { route, makers: false, probe: Probe { refused: Some(why), ..plain } }, vec![note])
        }
    };
    Ok(JudgeSetup { level: route.level(name, level)?, route: Some(route), notes })
}

fn said(name: &str, route: &Route, probe: &Probe) -> String {
    let read = match &route.identity {
        Some(identity) => format!("{name} is {}", identity.name()),
        None => format!("{name} names no model mirage knows"),
    };
    let reasoning = match probe.reasoning.as_deref() {
        Some("none") | None => "no reasoning".to_owned(),
        Some(kind) => format!("{kind} reasoning"),
    };
    format!("{read}; {} answered its probe with {reasoning}", route.host)
}

/// Whether `error` is the route refusing the request, as opposed to not answering it.
fn refused(error: &Error) -> bool {
    matches!(error, Error::Api { status: 400..=499, .. }) && !error.is_retryable()
}

/// Dated today: a route takes or refuses a request whatever day its search tool's description names.
fn subject_request(model: &dyn Model, name: &str, route: &Route, makers: bool, profile: Profile, level: Option<&str>) -> mirage_model::Request {
    Subject { model, name, profile, reasoning: level, route: makers.then_some(route) }.request(mirage_core::library::today())
}

/// Sends `request` with the probe's prompt, and with `back`, where reasoning came back, a second that sends it
/// back.
async fn send_probe(model: &dyn Model, name: &str, route: &Route, request: mirage_model::Request, back: bool) -> Result<Probe, String> {
    let unanswered = |e: &Error| format!("{} didn't answer {name}'s probe: {e}", route.host);
    let first = request.with_message(Message::user(PROBE_PROMPT));
    let reply = match model.generate(&first.with_cache_breakpoints()).await {
        Ok(reply) => reply,
        Err(e) if refused(&e) => return Ok(Probe { error: Some(e.to_string()), ..Probe::default() }),
        Err(e) => return Err(unanswered(&e)),
    };
    let signed = |block: &ContentBlock| match block {
        ContentBlock::Thinking(t) if !t.signature.is_empty() => Some(if t.thinking.trim().is_empty() { "encrypted" } else { "summarized" }),
        ContentBlock::RedactedThinking(_) => Some("encrypted"),
        _ => None,
    };
    let kinds: Vec<&'static str> = reply.content.iter().filter_map(signed).collect();
    let reasoning = if kinds.contains(&"summarized") { "summarized" } else { kinds.first().copied().unwrap_or("none") };
    let called = reply.content.iter().any(|b| matches!(b, ContentBlock::ToolUse(_)));
    let returned = match reasoning {
        "none" => None,
        _ if called || !back => None,
        _ => {
            let again = first.with_message(Message::assistant(reply.content.clone())).with_message(Message::user("Once more, the same word."));
            match model.generate(&again.with_cache_breakpoints()).await {
                Ok(_) => Some(true),
                Err(e) if refused(&e) => Some(false),
                Err(e) => return Err(unanswered(&e)),
            }
        }
    };
    Ok(Probe { answered: true, reasoning: Some(reasoning.to_owned()), returned, ..Probe::default() })
}

#[cfg(test)]
mod tests {
    use mirage_model::{Api, Levels, identify};

    use super::*;

    fn settled(slug: &str, api: Api, levels: Option<Levels>, makers: bool, refused: Option<&str>) -> ProbedRoute {
        let route = Route { host: "gw.example".into(), slug: slug.into(), api, identity: identify(slug, None), levels, unlisted: None };
        ProbedRoute { route, makers, probe: Probe { answered: true, refused: refused.map(str::to_owned), ..Probe::default() } }
    }

    fn high() -> Reasoning {
        Reasoning::Level("high".into())
    }

    #[test]
    fn a_route_that_took_its_makers_settings_speaks_them_with_its_makers_default() {
        let model = "gw.example/anthropic/claude-sonnet-5.5";
        let accepted = settled("anthropic/claude-sonnet-5.5", Api::Messages, Some(Levels::new(&["low", "high"], None, "gw.example's model list")), true, None);
        assert_eq!((accepted.speaking().is_some(), accepted.fell_back()), (true, false));
        assert_eq!((accepted.level(model, &Reasoning::Default), accepted.level(model, &high())), (Ok(Some("high".into())), Ok(Some("high".into()))));
        assert!(accepted.level(model, &Reasoning::Level("max".into())).unwrap_err().contains("its levels are low, high"));
    }

    #[test]
    fn a_route_that_fell_back_runs_at_default_alone_and_keeps_why() {
        let model = "gw.example/anthropic/claude-sonnet-5.5";
        let fell = settled("anthropic/claude-sonnet-5.5", Api::Messages, Some(Levels::new(&["low", "high"], None, "gw.example's model list")), false, Some("it refused the request: thinking"));
        assert_eq!((fell.speaking(), fell.fell_back(), fell.levels(), fell.refused()), (None, true, None, Some("it refused the request: thinking")));
        assert_eq!(fell.level(model, &Reasoning::Default), Ok(None));
        assert!(fell.level(model, &high()).unwrap_err().contains("refused gw.example/anthropic/claude-sonnet-5.5's maker's settings"));
        assert_eq!(fell.provenance()["probe"]["refused"], json!("it refused the request: thinking"));
    }

    #[test]
    fn a_plain_endpoint_that_never_spoke_its_makers_api_offers_the_levels_it_lists() {
        let listed = Levels::new(&["low", "high"], None, "gw.example's model list");
        for slug in ["zai/glm-5.3", "openai/gpt-6-luna"] {
            let plain = settled(slug, Api::Messages, Some(listed.clone()), false, None);
            let model = format!("gw.example/{slug}");
            assert_eq!((plain.speaking(), plain.fell_back(), plain.levels()), (None, false, Some(listed.clone())), "{slug}");
            assert_eq!((plain.level(&model, &Reasoning::Default), plain.level(&model, &high())), (Ok(None), Ok(Some("high".into()))), "{slug}");
        }
    }

    #[test]
    fn a_probed_route_reads_back_as_it_was_saved() {
        let fell = settled("anthropic/claude-sonnet-5.5", Api::Messages, None, false, Some("why"));
        let saved = serde_json::to_value(&fell).unwrap();
        assert_eq!((&saved["host"], &saved["makers"], &saved["probe"]), (&json!("gw.example"), &json!(false), &fell.provenance()["probe"]));
        assert_eq!(serde_json::from_value::<ProbedRoute>(saved).unwrap(), fell);
    }
}
