//! An endpoint's model before a run's or a chat's first call: the profile and level it settles on over its route, and the
//! probe that checks the route carries them.

use mirage_model::reasoning::{self, Reasoning};
use mirage_model::{ContentBlock, Error, Message, Model, Profile, Route, Settled};
use serde_json::{Value, json};

use crate::turn::Subject;

/// What a run or a new chat settled for a model on an endpoint, as its log records it.
#[derive(Clone, Debug, PartialEq)]
pub struct Probed {
    pub route: Route,
    /// Whether its requests carry its maker's settings: where the route speaks the maker's API and took them.
    pub makers: bool,
    pub profile: Settled,
    pub level: Option<String>,
    pub probe: Probe,
    /// What the run says of it when it starts: its profile and why, and what its route answered.
    pub notes: Vec<String>,
}

impl Probed {
    /// The route the run's requests are built for ([`mirage_model::Request::for_route`]): None where they are the plain
    /// endpoint's.
    pub fn speaking(&self) -> Option<&Route> {
        self.makers.then_some(&self.route)
    }

    pub fn provenance(&self) -> Value {
        provenance(&self.route, self.makers, &self.probe.value())
    }
}

/// A route as `provenance.route` records it: the id sent, the model it was read as, the API, whether the maker's
/// settings were sent (`makers`), and what its probe answered.
pub fn provenance(route: &Route, makers: bool, probe: &Value) -> Value {
    json!({
        "host": route.host,
        "slug": route.slug,
        "identity": route.identity.as_ref().map(|i| i.name()),
        "api": route.api.as_str(),
        "makers_settings": makers,
        "unlisted": route.unlisted,
        "probe": probe,
    })
}

/// A judge before its first verdict: the level it resolved to, and what its route settled where it is on an
/// endpoint whose route is its maker's.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JudgeSetup {
    pub level: Option<String>,
    pub route: Option<JudgeRoute>,
}

impl JudgeSetup {
    /// The route its verdict requests are built for; None where they are the plain endpoint's or a provider's.
    pub fn speaking(&self) -> Option<&Route> {
        self.route.as_ref().filter(|settled| settled.makers).map(|settled| &settled.route)
    }

    pub fn notes(&self) -> &[String] {
        self.route.as_ref().map_or(&[], |settled| &settled.notes)
    }
}

/// What a judge's probe settled over its maker's route, as `provenance.judge_route` records it.
#[derive(Clone, Debug, PartialEq)]
pub struct JudgeRoute {
    pub route: Route,
    /// Whether its verdict requests carry its maker's settings: where the route took them.
    pub makers: bool,
    pub probe: Probe,
    pub notes: Vec<String>,
}

impl JudgeRoute {
    pub fn provenance(&self) -> Value {
        provenance(&self.route, self.makers, &self.probe.value())
    }
}

/// One request with the run's settings and tools, and where reasoning came back, a second that sends it back.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Probe {
    pub answered: bool,
    /// What reasoning came back: `summarized` (readable text, signed), `encrypted` (signed, no text) or `none`.
    pub reasoning: Option<&'static str>,
    /// Whether the route took that reasoning back; None where none came back or the reply called a tool.
    pub returned: Option<bool>,
    pub error: Option<String>,
    /// Why the route refused the model's maker's settings, on the plain request's probe sent after that.
    pub refused: Option<String>,
}

impl Probe {
    pub fn value(&self) -> Value {
        json!({"answered": self.answered, "reasoning": self.reasoning, "returned": self.returned, "error": self.error, "refused": self.refused})
    }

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
    let levels = reasoning::over_route(route.levels.clone(), route.makers().map(|identity| identity.name()).as_deref());
    let resolved = reasoning::resolve_level(name, levels.as_ref(), level)?;
    // The level as the samples send it: none at default, whatever it resolves to.
    let probe = send_probe(model, name, &route, subject_request(model, name, &route, makers.is_some(), profile.profile, level.level()), true).await?;
    let Some(why) = probe.refusal() else {
        notes.extend(profile.note.clone());
        let mut probed = Probed { makers: makers.is_some(), route, profile, level: resolved, probe, notes };
        probed.notes.push(said(name, &probed.route, &probed.probe));
        return Ok(probed);
    };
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
    let mut probed = Probed { makers: false, route, profile, level: None, probe: Probe { refused: Some(why), ..plain }, notes };
    probed.notes.push(said(name, &probed.route, &probed.probe));
    Ok(probed)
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
    let Some(route) = route else { return Ok(JudgeSetup { level: reasoning::level(name, level, origin, model.levels(name)).await?, route: None }) };
    let plain = |listed: Option<mirage_model::Levels>| reasoning::level(name, level, origin, std::future::ready(listed));
    let Some(makers) = route.makers().map(|identity| identity.name()) else { return Ok(JudgeSetup { level: plain(route.levels).await?, route: None }) };
    let resolved = reasoning::resolve_level(name, reasoning::over_route(route.levels.clone(), Some(makers.as_str())).as_ref(), level)?;
    let probe = send_probe(model, name, &route, crate::judge::request(name, Some(&route), level.level()), false).await?;
    let Some(why) = probe.refusal() else {
        let notes = vec![format!("the judge {}", said(name, &route, &probe))];
        return Ok(JudgeSetup { level: resolved, route: Some(JudgeRoute { makers: true, route, probe, notes }) });
    };
    let host = &route.host;
    if !level.is_default() {
        return Err(format!("{host} didn't carry {name}'s probe with its maker's settings: {why}"));
    }
    let probe = send_probe(model, name, &route, crate::judge::request(name, None, None), false).await?;
    if let Some(plain_why) = probe.refusal() {
        return Err(format!("{host} didn't carry {name}'s probe: {plain_why}"));
    }
    let notes = vec![format!("the judge {name} sends the endpoint's plain request: {host} refused its maker's settings ({why})")];
    let probe = Probe { refused: Some(why), ..probe };
    Ok(JudgeSetup { level: plain(route.levels.clone()).await?, route: Some(JudgeRoute { makers: false, route, probe, notes }) })
}

fn said(name: &str, route: &Route, probe: &Probe) -> String {
    let read = match &route.identity {
        Some(identity) => format!("{name} is {}", identity.name()),
        None => format!("{name} names no model mirage knows"),
    };
    let reasoning = match probe.reasoning {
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
    Ok(Probe { answered: true, reasoning: Some(reasoning), returned, error: None, refused: None })
}
