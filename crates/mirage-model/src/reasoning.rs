//! Reasoning levels: each model's own list, in its vendor's names ([`Levels`]), where a list comes from, and what
//! a request sends for a level. There is no common scale: `xhigh` on Claude and `xhigh` on GPT are each their
//! vendor's word, and a level is only ever checked against the list of the model it is asked of.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::names::{Provider, resolve};
use crate::provenance::Origin;
use crate::types::Request;

/// What a run or turn asks of a model's reasoning: `default` sends what mirage always has, so the route's own
/// default applies, and a level is one of the model's own.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(into = "String", try_from = "String")]
pub enum Reasoning {
    #[default]
    Default,
    Level(String),
}

impl Reasoning {
    pub const DEFAULT: &'static str = "default";

    pub fn level(&self) -> Option<&str> {
        match self {
            Reasoning::Default => None,
            Reasoning::Level(level) => Some(level),
        }
    }

    pub fn as_str(&self) -> &str {
        self.level().unwrap_or(Reasoning::DEFAULT)
    }

    pub fn is_default(&self) -> bool {
        *self == Reasoning::Default
    }
}

impl fmt::Display for Reasoning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Reasoning {
    type Err = String;

    /// A level's name in any case, as its vendor spells it; whether the model has it is [`Levels::resolve`]'s.
    fn from_str(s: &str) -> Result<Self, String> {
        let name = s.trim().to_ascii_lowercase();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            return Err(format!("{s:?} isn't a reasoning level: name one of the model's own (low, high, xhigh, ...) or default"));
        }
        Ok(if name == Reasoning::DEFAULT { Reasoning::Default } else { Reasoning::Level(name) })
    }
}

impl From<Reasoning> for String {
    fn from(reasoning: Reasoning) -> String {
        reasoning.as_str().to_owned()
    }
}

impl TryFrom<String> for Reasoning {
    type Error = String;

    fn try_from(s: String) -> Result<Self, String> {
        s.parse()
    }
}

/// The levels a model takes on a route, in its vendor's order and names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Levels {
    pub levels: Vec<String>,
    /// The level the route gives the model when none is sent: what `default` resolves to. None where nobody says.
    pub default: Option<String>,
    /// Where the list came from, as a refusal names it ("Anthropic's model list", "mirage's table").
    pub source: String,
}

impl Levels {
    pub fn new(levels: &[&str], default: Option<&str>, source: impl Into<String>) -> Levels {
        Levels { levels: levels.iter().map(|l| (*l).to_owned()).collect(), default: default.map(str::to_owned), source: source.into() }
    }

    /// The level `asked` gives `model` here: the level itself, or for `default` the route's own where known.
    pub fn resolve(&self, model: &str, asked: &Reasoning) -> Result<Option<String>, String> {
        match asked {
            Reasoning::Default => Ok(self.default.clone()),
            Reasoning::Level(level) if self.levels.contains(level) => Ok(Some(level.clone())),
            Reasoning::Level(level) => Err(format!("{model} has no reasoning level {level}: its levels are {} ({})", self.levels.join(", "), self.source)),
        }
    }
}

/// The level `asked` gives `model`, from the route's list where it has one, else [`table`]'s; a model neither
/// knows takes `default` alone, resolved to nothing known.
pub fn resolve_level(model: &str, levels: Option<&Levels>, asked: &Reasoning) -> Result<Option<String>, String> {
    let table = levels.is_none().then(|| table(model)).flatten();
    match levels.or(table.as_ref()) {
        Some(levels) => levels.resolve(model, asked),
        None if asked.is_default() => Ok(None),
        None => Err(format!("mirage doesn't know {model}'s reasoning levels, so it can only run at default")),
    }
}

/// The level `asked` gives `model` where `listed` asks its route (`origin`: an API's or a client's) for its
/// levels. At default the route is asked nothing ([`unasked`]) unless its list names its default
/// ([`Origin::lists_default`]); a level named is checked against the route's list where it gives one, else
/// [`table`]'s. A client's default is its own.
pub async fn level(model: &str, asked: &Reasoning, origin: Origin, listed: impl std::future::Future<Output = Option<Levels>>) -> Result<Option<String>, String> {
    let on_client = origin.is_client();
    let levels = match asked.is_default() && !origin.lists_default() {
        true => unasked(model, on_client),
        false => listed.await.or_else(|| unasked(model, on_client)),
    };
    resolve_level(model, levels.as_ref(), asked)
}

/// An endpoint's model's levels over its route: as the endpoint lists them, with its maker's (`maker`, the model
/// its id names, where the route carries its maker's settings) default from [`table`] where the list has it; with
/// no list, the table's for the maker; else none.
pub fn over_route(listed: Option<Levels>, maker: Option<&str>) -> Option<Levels> {
    let table = maker.and_then(table);
    match (listed, table) {
        (Some(listed), table) => Some(Levels { default: table.and_then(|t| t.default).filter(|d| listed.levels.contains(d)), ..listed }),
        (None, table) => table,
    }
}

/// `model`'s levels from [`table`] alone, for a turn at default that asks its route nothing: a list that names no
/// default only says which levels exist, and asking costs a call or a process per turn. A client's default is its
/// own, which the table doesn't know, so through a client it is left unknown.
pub fn unasked(model: &str, on_client: bool) -> Option<Levels> {
    let table = table(model)?;
    Some(if on_client { Levels { default: None, ..table } } else { table })
}

const CLAUDE_TABLE: &str = "mirage's table of Claude models";
const GPT_TABLE: &str = "mirage's table of GPT models";

/// The levels each vendor documents for its models, for a route that can't list them. Claude's are Anthropic's
/// `output_config.effort` and GPT's OpenAI's `reasoning.effort` on the Responses API. Anthropic's own route lists
/// each model's (`Client::levels`), so its rows here stand in only where the list isn't to be had.
pub fn table(model: &str) -> Option<Levels> {
    let (provider, id) = resolve(model).ok()?;
    match provider {
        Provider::Anthropic => claude(&id),
        Provider::OpenAi => gpt(&id),
        Provider::Endpoint(_) => None,
    }
}

fn claude(id: &str) -> Option<Levels> {
    let name = id.to_lowercase().replace('.', "-");
    let rest = name.strip_prefix("claude-")?;
    let mut parts = rest.split('-');
    // `claude-3-7-sonnet` puts the version first: those models predate effort.
    let line = parts.next().filter(|line| line.chars().all(|c| c.is_ascii_alphabetic()))?;
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next().filter(|p| p.len() <= 2).and_then(|p| p.parse().ok()).unwrap_or(0);
    let all = ["low", "medium", "high", "xhigh", "max"];
    let levels: &[&str] = match (line, major, minor) {
        ("opus", 4, 5) => &all[..3],
        ("opus" | "sonnet", 4, 6) => &["low", "medium", "high", "max"],
        (_, 4, 7..) | (_, 5.., _) => &all,
        _ => return None,
    };
    let default = if matches!((line, major, minor), ("opus" | "haiku", 5, 5)) { "medium" } else { "high" };
    Some(Levels::new(levels, Some(default), CLAUDE_TABLE))
}

/// Each id's levels and default as the Responses API answers them: it refuses a level a model lacks with the
/// model's list, and a reply names the level it ran at. A model's name doesn't give its levels (`gpt-6-sol` takes
/// `none`, `gpt-6.1-sol` doesn't), so ids are listed one by one, and a 6-series id not listed gets the levels
/// every 6-series model takes. A dated snapshot is its model.
fn gpt(id: &str) -> Option<Levels> {
    let name = id.to_lowercase();
    // `-YYYY-MM-DD` at the end.
    let dated = name
        .len()
        .checked_sub(11)
        .filter(|&at| name.is_char_boundary(at) && name.as_bytes()[at..].iter().enumerate().all(|(i, b)| if matches!(i, 0 | 5 | 8) { *b == b'-' } else { b.is_ascii_digit() }));
    let name = dated.map_or(name.as_str(), |at| &name[..at]);
    let major: u32 = name.strip_prefix("gpt-")?.split(['.', '-']).next()?.parse().ok()?;
    let (levels, default): (&[&str], &str) = match name {
        "gpt-5.1" => (&["none", "low", "medium", "high"], "none"),
        "gpt-5.2" | "gpt-5.3-codex" | "gpt-5.4" | "gpt-5.4-mini" | "gpt-5.4-nano" => (&["none", "low", "medium", "high", "xhigh"], "none"),
        "gpt-5.5" => (&["none", "low", "medium", "high", "xhigh"], "medium"),
        "gpt-5.2-pro" | "gpt-5.4-pro" => (&["medium", "high", "xhigh"], "medium"),
        "gpt-5.5-pro" => (&["medium", "high", "xhigh"], "high"),
        "gpt-5.6-luna" | "gpt-5.6-sol" | "gpt-5.6-terra" | "gpt-6-luna" | "gpt-6-sol" | "gpt-6.1-terra" => (&["none", "low", "medium", "high", "xhigh", "max"], "medium"),
        _ if major >= 6 => (&["low", "medium", "high", "xhigh", "max"], "medium"),
        _ => return None,
    };
    Some(Levels::new(levels, Some(default), GPT_TABLE))
}

/// The levels Anthropic's model list gives a model (`capabilities.effort.<level>.supported`), in its order.
pub fn anthropic_capabilities(model: &Value) -> Option<Vec<String>> {
    let effort = model.get("capabilities")?.get("effort")?.as_object()?;
    let levels: Vec<String> = effort.iter().filter(|(_, v)| v.get("supported").and_then(Value::as_bool) == Some(true)).map(|(level, _)| level.clone()).collect();
    (!levels.is_empty()).then_some(levels)
}

impl Request {
    /// A copy that asks for `level` as the request's provider takes it: Anthropic's `output_config.effort`, the
    /// Responses API's `reasoning.effort`. None leaves the request as it is.
    pub fn with_reasoning(mut self, level: Option<&str>) -> Request {
        let Some(level) = level else { return self };
        match self.speaks() {
            Provider::Anthropic | Provider::Endpoint(_) => {
                self.extra.insert("output_config".into(), json!({"effort": level}));
            }
            Provider::OpenAi => {
                let reasoning = self.extra.entry("reasoning").or_insert_with(|| json!({}));
                if let Some(map) = reasoning.as_object_mut() {
                    map.insert("effort".into(), Value::from(level));
                }
            }
        }
        self
    }

    /// The level [`Request::with_reasoning`] put in this request, for a route that carries it another way.
    pub fn reasoning_level(&self) -> Option<&str> {
        let effort = match self.speaks() {
            Provider::Anthropic | Provider::Endpoint(_) => self.extra.get("output_config"),
            Provider::OpenAi => self.extra.get("reasoning"),
        };
        effort.and_then(|e| e.get("effort")).and_then(Value::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_are_read_in_any_case_and_default_is_its_own() {
        assert_eq!("XHigh".parse::<Reasoning>(), Ok(Reasoning::Level("xhigh".into())));
        assert_eq!("default".parse::<Reasoning>(), Ok(Reasoning::Default));
        assert!("".parse::<Reasoning>().is_err() && "a b".parse::<Reasoning>().is_err());
        assert_eq!(serde_json::to_value(Reasoning::Level("max".into())).unwrap(), "max");
    }

    #[test]
    fn each_vendor_keeps_its_own_levels_and_default() {
        let opus = table("opus-5-5").unwrap();
        assert_eq!(opus.levels, ["low", "medium", "high", "xhigh", "max"]);
        assert_eq!(opus.default.as_deref(), Some("medium"));
        assert_eq!(table("sonnet-5-5").unwrap().default.as_deref(), Some("high"));
        assert_eq!(table("anthropic/claude-sonnet-4-6").unwrap().levels, ["low", "medium", "high", "max"]);
        assert_eq!(table("anthropic/claude-sonnet-4-5"), None);
        assert_eq!(table("anthropic/claude-3-7-sonnet-20250219"), None, "a version-first id predates effort");
        assert_eq!(table("anthropic/claude-3-5-haiku-20241022"), None);
        assert_eq!(table("gpt-6-luna").unwrap().levels, ["none", "low", "medium", "high", "xhigh", "max"]);
        assert_eq!(table("gpt-6.1-sol").unwrap().levels, ["low", "medium", "high", "xhigh", "max"], "a name doesn't give the levels: gpt-6-sol takes none");
        assert_eq!(table("gpt-6.4-nova").unwrap().levels, ["low", "medium", "high", "xhigh", "max"], "an unlisted 6-series id gets what all of them take");
        let old = table("gpt-5.1").unwrap();
        assert_eq!((old.levels.join(" "), old.default.as_deref()), ("none low medium high".into(), Some("none")));
        assert_eq!(table("gpt-5.4-2026-03-05"), table("gpt-5.4"), "a dated snapshot is its model");
        assert_eq!(table("gpt-6-luna-2026-11-20"), table("gpt-6-luna"), "whatever its day");
        assert_eq!(table("gpt-5.5-pro").unwrap().default.as_deref(), Some("high"));
        assert_eq!(table("gpt-5.7"), None, "a 5-series id not listed is unknown");
        assert_eq!(table("gpt-4o"), None);
        assert_eq!(table("localhost:8080/qwen3"), None);
    }

    #[test]
    fn a_level_the_model_lacks_is_refused_and_default_resolves_to_the_routes() {
        let asked = |s: &str| s.parse::<Reasoning>().unwrap();
        assert_eq!(resolve_level("haiku-5-5", None, &asked("default")), Ok(Some("medium".into())));
        assert_eq!(resolve_level("haiku-5-5", None, &asked("xhigh")), Ok(Some("xhigh".into())));
        assert!(resolve_level("gpt-6-luna", None, &asked("minimal")).unwrap_err().contains("its levels are none, low"));
        assert_eq!(resolve_level("localhost:8080/qwen3", None, &asked("default")), Ok(None));
        assert!(resolve_level("localhost:8080/qwen3", None, &asked("high")).unwrap_err().contains("only run at default"));
        let listed = Levels::new(&["low", "high"], None, "Anthropic's model list");
        assert!(resolve_level("haiku-5-5", Some(&listed), &asked("xhigh")).unwrap_err().contains("(Anthropic's model list)"), "the route's list wins over the table");
    }

    #[tokio::test]
    async fn default_asks_only_a_route_whose_list_names_its_default() {
        let codexs = || async { Some(Levels::new(&["low", "high"], Some("low"), "Codex's model list")) };
        let unasked = || async { panic!("default asks this route nothing") };
        assert_eq!(level("gpt-6-luna", &Reasoning::Default, Origin::Codex, codexs()).await, Ok(Some("low".into())), "the client's own default, not the table's medium");
        assert_eq!(level("gpt-6-luna", &Reasoning::Default, Origin::Codex, async { None }).await, Ok(None), "a list that doesn't come leaves it unknown");
        assert_eq!(level("sonnet-5-5", &Reasoning::Default, Origin::ClaudeCode, unasked()).await, Ok(None));
        assert_eq!(level("sonnet-5-5", &Reasoning::Default, Origin::Api, unasked()).await, Ok(Some("high".into())));
    }

    #[test]
    fn each_provider_carries_a_level_its_own_way() {
        let claude = Request::for_model("haiku-5-5").with_reasoning(Some("low"));
        assert_eq!(claude.generation()["output_config"], json!({"effort": "low"}));
        let gpt = Request::for_model("gpt-6-luna").with_reasoning(Some("xhigh"));
        assert_eq!(gpt.generation()["reasoning"], json!({"summary": "auto", "effort": "xhigh"}));
        assert_eq!(Request::for_model("gpt-6-luna").with_reasoning(None), Request::for_model("gpt-6-luna"), "default sends what mirage always has");
    }

    #[test]
    fn anthropics_list_says_which_levels_a_model_supports() {
        let model = json!({"id": "claude-opus-4-6", "capabilities": {"effort": {"low": {"supported": true}, "medium": {"supported": true}, "high": {"supported": true}, "xhigh": {"supported": false}, "max": {"supported": true}}}});
        assert_eq!(anthropic_capabilities(&model).unwrap(), ["low", "medium", "high", "max"]);
        assert_eq!(anthropic_capabilities(&json!({"id": "claude-x"})), None);
    }
}
