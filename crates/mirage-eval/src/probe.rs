//! An endpoint's model before a run's first call: the profile and level it settles on over its route, and the
//! probe that checks the route carries them.

use mirage_model::reasoning::{self, Levels, Reasoning};
use mirage_model::{ContentBlock, Error, Message, Model, Profile, Request, Route, Settled, Tool};
use serde_json::{Value, json};

use crate::tools::WebTools;

/// What a run settled for a model on an endpoint, as its log records it.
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
    /// The route the run's requests are built for ([`Request::for_route`]): None where they are the plain
    /// endpoint's.
    pub fn speaking(&self) -> Option<&Route> {
        self.makers.then_some(&self.route)
    }

    /// As `provenance.route` records it: the id sent, the model it was read as, the API, whether the maker's
    /// settings were sent, and the probe.
    pub fn provenance(&self) -> Value {
        json!({
            "host": self.route.host,
            "slug": self.route.slug,
            "identity": self.route.identity.as_ref().map(|i| i.name()),
            "api": self.route.api.as_str(),
            "makers_settings": self.makers,
            "unlisted": self.route.unlisted,
            "probe": self.probe.value(),
        })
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
}

impl Probe {
    fn value(&self) -> Value {
        json!({"answered": self.answered, "reasoning": self.reasoning, "returned": self.returned, "error": self.error})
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
    let levels = route_levels(&route);
    let resolved = reasoning::resolve_level(name, levels.as_ref(), level)?;
    // The level as the samples send it: none at default, whatever it resolves to.
    let probe = send_probe(model, name, &route, makers.is_some(), profile.profile, level.level()).await?;
    let Some(why) = probe.refusal() else {
        notes.extend(profile.note.clone());
        let mut probed = Probed { makers: makers.is_some(), route, profile, level: resolved, probe, notes };
        probed.notes.push(said(name, &probed));
        return Ok(probed);
    };
    let chose = asked != Some(Profile::Native) && level.is_default();
    if makers.is_none() || !chose {
        let asked = if makers.is_some() { " with its maker's settings" } else { "" };
        return Err(format!("{} didn't carry {name}'s probe{asked}: {why}", route.host));
    }
    let profile = Profile::settle_on(Some(Profile::Neutral), name, None)?;
    let plain = send_probe(model, name, &route, false, profile.profile, None).await?;
    if let Some(plain_why) = plain.refusal() {
        return Err(format!("{} didn't carry {name}'s probe: {plain_why}", route.host));
    }
    notes.push(format!("{name} runs on the neutral profile with the endpoint's plain request: {} refused its maker's settings ({why})", route.host));
    let mut probed = Probed { makers: false, route, profile, level: None, probe: plain, notes };
    probed.notes.push(said(name, &probed));
    Ok(probed)
}

/// The model's levels over its route: as the endpoint lists them, with its maker's API default where the route
/// carries the maker's settings, else what mirage's table has for the maker's API, else none.
fn route_levels(route: &Route) -> Option<Levels> {
    let table = route.makers().and_then(|identity| reasoning::table(&identity.name()));
    match (route.levels.clone(), table) {
        (Some(listed), table) => Some(Levels { default: table.and_then(|t| t.default).filter(|d| listed.levels.contains(d)), ..listed }),
        (None, table) => table,
    }
}

fn said(name: &str, probed: &Probed) -> String {
    let read = match &probed.route.identity {
        Some(identity) => format!("{name} is {}", identity.name()),
        None => format!("{name} names no model mirage knows"),
    };
    let reasoning = match probed.probe.reasoning {
        Some("none") | None => "no reasoning".to_owned(),
        Some(kind) => format!("{kind} reasoning"),
    };
    format!("{read}; {} answered its probe with {reasoning}", probed.route.host)
}

/// Whether `error` is the route refusing the request, as opposed to not answering it.
fn refused(error: &Error) -> bool {
    matches!(error, Error::Api { status: 400..=499, .. }) && !error.is_retryable()
}

async fn send_probe(model: &dyn Model, name: &str, route: &Route, makers: bool, profile: Profile, level: Option<&str>) -> Result<Probe, String> {
    let unanswered = |e: &Error| format!("{} didn't answer {name}'s probe: {e}", route.host);
    let request = Request::for_route(name, makers.then_some(route)).with_reasoning(level);
    let tool_model = request.identity.as_ref().map_or_else(|| request.model.clone(), |identity| identity.id.clone());
    let tools: Vec<Tool> = WebTools::definitions_for(request.speaks(), &tool_model, profile);
    let first = request.with_tools(tools).with_message(Message::user(PROBE_PROMPT));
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
        _ if called => None,
        _ => {
            let again = first.with_message(Message::assistant(reply.content.clone())).with_message(Message::user("Once more, the same word."));
            match model.generate(&again.with_cache_breakpoints()).await {
                Ok(_) => Some(true),
                Err(e) if refused(&e) => Some(false),
                Err(e) => return Err(unanswered(&e)),
            }
        }
    };
    Ok(Probe { answered: true, reasoning: Some(reasoning), returned, error: None })
}
