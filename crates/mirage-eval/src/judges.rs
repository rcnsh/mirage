//! Which judge scores a run or a chat export, and which engines a run's model may answer through. Every default
//! about the judge is here, for the app and the command line alike.

use mirage_inspect::EvalLog;
use mirage_model::Origin;
use mirage_model::names::{Provider, resolve};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JudgeEngine {
    Api,
    ClaudeCode,
    Codex,
}

impl JudgeEngine {
    /// In the order Automatic tries them.
    pub const ALL: [JudgeEngine; 3] = [JudgeEngine::Api, JudgeEngine::ClaudeCode, JudgeEngine::Codex];

    /// `api`, `claude-code`, `codex`. A client's must match its chat engine's name (`mirage_chat::Client::name`).
    pub const fn as_str(self) -> &'static str {
        match self {
            JudgeEngine::Api => "api",
            JudgeEngine::ClaudeCode => "claude-code",
            JudgeEngine::Codex => "codex",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            JudgeEngine::Api => "API",
            JudgeEngine::ClaudeCode => "Claude Code",
            JudgeEngine::Codex => "Codex",
        }
    }

    /// None for the API, which runs every provider's.
    pub fn provider(self) -> Option<Provider> {
        match self {
            JudgeEngine::Api => None,
            JudgeEngine::ClaudeCode => Some(Provider::Anthropic),
            JudgeEngine::Codex => Some(Provider::OpenAi),
        }
    }

    /// [`Origin::Unknown`] for the API, whose origin depends on the client mirage has for the provider.
    pub fn origin(self) -> Origin {
        match self {
            JudgeEngine::Api => Origin::Unknown,
            JudgeEngine::ClaudeCode => Origin::ClaudeCode,
            JudgeEngine::Codex => Origin::Codex,
        }
    }

    /// The client that runs `provider`'s models; none runs an endpoint's.
    pub fn client_for(provider: &Provider) -> Option<JudgeEngine> {
        match provider {
            Provider::Anthropic => Some(JudgeEngine::ClaudeCode),
            Provider::OpenAi => Some(JudgeEngine::Codex),
            Provider::Endpoint(_) => None,
        }
    }

    /// The API for anything but `claude-code` or `codex` (`direct`).
    pub fn subject_of_log(log: &EvalLog) -> JudgeEngine {
        let engine = log.eval.metadata.as_ref().and_then(|m| m.get("provenance")).and_then(|p| p.get("engine")).and_then(Value::as_str);
        JudgeEngine::ALL.into_iter().find(|kind| *kind != JudgeEngine::Api && Some(kind.as_str()) == engine).unwrap_or(JudgeEngine::Api)
    }

    /// The API unless the judge's provenance origin names a client, read as [`Origin`] writes it.
    pub fn of_log(log: &EvalLog) -> JudgeEngine {
        let origin = log.eval.metadata.as_ref().and_then(|m| m.get("provenance")).and_then(|p| p.get("judge")).and_then(|j| j.get("origin"));
        JudgeEngine::ALL.into_iter().find(|engine| *engine != JudgeEngine::Api && origin == Some(&serde_json::json!(engine.origin()))).unwrap_or(JudgeEngine::Api)
    }

    /// The task's `judge` argument, else the scorer's (a chat export's).
    pub fn model_of_log(log: &EvalLog) -> Option<String> {
        let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_owned);
        text(log.eval.task_args.get("judge")).or_else(|| text(log.eval.scorers.as_ref().and_then(|s| s.first()).and_then(|s| s.option("judge"))))
    }

    /// Whether a run's `max_model_calls` stops a sample on this engine. Claude Code takes it as `--max-turns`,
    /// which leaves its request as it was; Codex has no such limit to set.
    pub fn limits_calls(self) -> bool {
        matches!(self, JudgeEngine::Api | JudgeEngine::ClaudeCode)
    }

    /// The environment as a model on this engine reads it on `day`. A client tells its model the real date, so a
    /// client's environment is dated `day` where it was earlier; the API's keeps its own date, since nothing else
    /// tells its model one.
    pub fn dated(self, environment: mirage_core::Environment, day: chrono::NaiveDate) -> mirage_core::Environment {
        match self {
            JudgeEngine::Api => environment,
            JudgeEngine::ClaudeCode | JudgeEngine::Codex => environment.as_of(day),
        }
    }

    /// Pinned; change it on purpose only.
    pub fn default_model(self) -> &'static str {
        match self {
            JudgeEngine::Api | JudgeEngine::ClaudeCode => crate::DEFAULT_JUDGE,
            JudgeEngine::Codex => "gpt-6.1-terra",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JudgeWith {
    /// Spelled `auto`; `automatic` is read too.
    #[default]
    #[serde(rename = "auto", alias = "automatic")]
    Automatic,
    Api,
    ClaudeCode,
    Codex,
}

impl JudgeWith {
    pub const ALL: [JudgeWith; 4] = [JudgeWith::Automatic, JudgeWith::Api, JudgeWith::ClaudeCode, JudgeWith::Codex];

    pub fn engine(self) -> Option<JudgeEngine> {
        match self {
            JudgeWith::Automatic => None,
            JudgeWith::Api => Some(JudgeEngine::Api),
            JudgeWith::ClaudeCode => Some(JudgeEngine::ClaudeCode),
            JudgeWith::Codex => Some(JudgeEngine::Codex),
        }
    }

    pub fn as_str(self) -> &'static str {
        self.engine().map_or("auto", JudgeEngine::as_str)
    }

    pub fn label(self) -> &'static str {
        self.engine().map_or("Automatic", JudgeEngine::label)
    }

    pub fn parse(text: &str) -> Option<JudgeWith> {
        let text = text.trim().to_ascii_lowercase();
        JudgeWith::ALL.into_iter().find(|with| with.as_str() == text).or((text == "automatic").then_some(JudgeWith::Automatic))
    }
}

impl From<JudgeEngine> for JudgeWith {
    fn from(engine: JudgeEngine) -> Self {
        match engine {
            JudgeEngine::Api => JudgeWith::Api,
            JudgeEngine::ClaudeCode => JudgeWith::ClaudeCode,
            JudgeEngine::Codex => JudgeWith::Codex,
        }
    }
}

/// An engine with no model named is left out of the choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JudgeChoice {
    pub with: JudgeWith,
    pub api: String,
    pub claude_code: String,
    pub codex: String,
}

impl Default for JudgeChoice {
    fn default() -> Self {
        let model = |engine: JudgeEngine| engine.default_model().to_owned();
        JudgeChoice { with: JudgeWith::Api, api: model(JudgeEngine::Api), claude_code: model(JudgeEngine::ClaudeCode), codex: model(JudgeEngine::Codex) }
    }
}

impl JudgeChoice {
    pub fn model(&self, engine: JudgeEngine) -> &str {
        match engine {
            JudgeEngine::Api => &self.api,
            JudgeEngine::ClaudeCode => &self.claude_code,
            JudgeEngine::Codex => &self.codex,
        }
    }

    pub fn set_model(&mut self, engine: JudgeEngine, model: impl Into<String>) {
        let model = model.into();
        match engine {
            JudgeEngine::Api => self.api = model,
            JudgeEngine::ClaudeCode => self.claude_code = model,
            JudgeEngine::Codex => self.codex = model,
        }
    }

    /// A named model is given only to the engines that run its provider, so `--judge opus-5-5` never ends up
    /// judged by a GPT model because Codex was what could be reached.
    pub fn naming(with: JudgeWith, model: Option<&str>) -> Result<JudgeChoice, String> {
        let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) else { return Ok(JudgeChoice { with, ..JudgeChoice::default() }) };
        let (provider, _) = resolve(model).map_err(|e| format!("the judge {e}"))?;
        if let Some(engine) = with.engine() {
            fits(engine, model)?;
        }
        let of = |engine: JudgeEngine| if engine.provider().is_none_or(|p| p == provider) { model.to_owned() } else { String::new() };
        Ok(JudgeChoice { with, api: of(JudgeEngine::Api), claude_code: of(JudgeEngine::ClaudeCode), codex: of(JudgeEngine::Codex) })
    }

    pub fn candidates(&self) -> Vec<JudgeEngine> {
        match self.with.engine() {
            Some(engine) => vec![engine],
            None => JudgeEngine::ALL.into_iter().filter(|engine| !self.model(*engine).trim().is_empty()).collect(),
        }
    }

    /// An engine that doesn't fit is passed over without asking whether it can judge.
    pub fn fits(&self, engine: JudgeEngine) -> Result<(), String> {
        fits(engine, self.model(engine).trim())
    }
}

fn fits(engine: JudgeEngine, model: &str) -> Result<(), String> {
    if model.is_empty() {
        return Err(format!("no model is set for {} to judge with", engine.label()));
    }
    let (provider, _) = resolve(model).map_err(|e| format!("the judge {e}"))?;
    match engine.provider() {
        Some(runs) if runs != provider => Err(format!("{} judges with {} models only, not '{model}'", engine.label(), runs.label())),
        _ => Ok(()),
    }
}

/// In the order they are tried. `Err` when the engine named can't run the model.
pub fn subject_engines(with: JudgeWith, model: &str) -> Result<Vec<JudgeEngine>, String> {
    let (provider, _) = resolve(model).map_err(|e| e.to_string())?;
    match with.engine() {
        Some(engine) => match engine.provider() {
            Some(runs) if runs != provider => Err(format!("{} runs {} models only, not '{model}'", engine.label(), runs.label())),
            _ => Ok(vec![engine]),
        },
        None => Ok([JudgeEngine::Api].into_iter().chain(JudgeEngine::client_for(&provider)).collect()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Judging {
    pub engine: JudgeEngine,
    pub model: String,
}

impl Judging {
    pub fn label(&self) -> String {
        via(&self.model, self.engine)
    }
}

pub fn judge_of_log(log: &EvalLog) -> Option<String> {
    JudgeEngine::model_of_log(log).map(|model| via(mirage_model::names::short(&model), JudgeEngine::of_log(log)))
}

pub fn via(judge: &str, engine: JudgeEngine) -> String {
    match engine {
        JudgeEngine::Api => judge.to_owned(),
        client => format!("{judge} via {}", client.label()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Offered {
    Same,
    /// Not that one: the newest it does offer of the same family (`gpt-6.2-terra` for `gpt-6.1-terra`).
    Instead(String),
    /// Nothing of that family. The judge keeps the name, and the client refuses it in its own words.
    Nothing,
}

/// A client's list isn't everything it runs (Codex hides models it still runs, and Claude Code lists only its
/// aliases' models under an API key), so this says what the list holds and the caller decides whose model may move.
pub fn offered(wanted: &str, offered: &[String]) -> Offered {
    let id = resolve(wanted).map_or_else(|_| wanted.trim().to_owned(), |(_, id)| id);
    // The id itself, or the dated one it is short for (`claude-haiku-4-5` for `claude-haiku-4-5-20251001`).
    let same = |listed: &String| *listed == id || listed.strip_prefix(id.as_str()).and_then(|rest| rest.strip_prefix('-')).is_some_and(is_date);
    if offered.iter().any(same) {
        return Offered::Same;
    }
    let family = family(&id);
    match offered.iter().filter(|o| !family.is_empty() && self::family(o) == family).max_by_key(|o| version(o)) {
        Some(newest) => Offered::Instead(newest.clone()),
        None => Offered::Nothing,
    }
}

/// A model id's family: its words, without the vendor's prefix and its version (`terra` for `gpt-6.1-terra`,
/// `sonnet` for `claude-sonnet-5-5`).
fn family(id: &str) -> Vec<&str> {
    id.split('-').filter(|part| !matches!(*part, "claude" | "gpt") && !part.chars().any(|c| c.is_ascii_digit())).collect()
}

fn is_date(part: &str) -> bool {
    part.len() == 8 && part.bytes().all(|b| b.is_ascii_digit())
}

/// A model id's version, to compare: its numbers, then its date, so `claude-opus-4-1-20250805` (`[4, 1]`) is
/// newer than `claude-opus-4-20250514` (`[4]`) whatever their dates, and `gpt-6.10-terra` than `gpt-6.2-terra`.
fn version(id: &str) -> (Vec<u64>, u64) {
    let parts = || id.split(['-', '.']);
    (parts().filter(|part| !is_date(part)).filter_map(|part| part.parse().ok()).collect(), parts().filter(|part| is_date(part)).filter_map(|part| part.parse().ok()).max().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn judging(engine: JudgeEngine, model: &str) -> Judging {
        Judging { engine, model: model.to_owned() }
    }

    #[test]
    fn a_named_model_is_judged_by_an_engine_that_runs_it() {
        let opus = JudgeChoice::naming(JudgeWith::Automatic, Some("opus-5-5")).unwrap();
        assert_eq!((opus.api.as_str(), opus.claude_code.as_str(), opus.codex.as_str()), ("opus-5-5", "opus-5-5", ""));
        assert_eq!(opus.candidates(), [JudgeEngine::Api, JudgeEngine::ClaudeCode]);
        let terra = JudgeChoice::naming(JudgeWith::Automatic, Some("gpt-6.1-terra")).unwrap();
        assert_eq!(terra.candidates(), [JudgeEngine::Api, JudgeEngine::Codex]);
        assert_eq!(JudgeChoice::naming(JudgeWith::Codex, Some("opus-5-5")), Err("Codex judges with OpenAI models only, not 'opus-5-5'".to_owned()));
        assert_eq!(JudgeChoice::naming(JudgeWith::ClaudeCode, None).unwrap(), JudgeChoice { with: JudgeWith::ClaudeCode, ..JudgeChoice::default() });
        assert_eq!(JudgeChoice::naming(JudgeWith::Automatic, Some(" ")).unwrap(), JudgeChoice { with: JudgeWith::Automatic, ..JudgeChoice::default() });
        assert_eq!(JudgeChoice::default().with, JudgeWith::Api, "a judge nobody picked is the API's");
    }

    #[test]
    fn a_model_under_test_runs_on_the_api_or_its_providers_client() {
        assert_eq!(subject_engines(JudgeWith::Automatic, "haiku-5-5"), Ok(vec![JudgeEngine::Api, JudgeEngine::ClaudeCode]));
        assert_eq!(subject_engines(JudgeWith::Automatic, "gpt-6-luna"), Ok(vec![JudgeEngine::Api, JudgeEngine::Codex]));
        assert_eq!(subject_engines(JudgeWith::Codex, "gpt-6-luna"), Ok(vec![JudgeEngine::Codex]));
        assert_eq!(subject_engines(JudgeWith::Api, "haiku-5-5"), Ok(vec![JudgeEngine::Api]));
        assert_eq!(subject_engines(JudgeWith::ClaudeCode, "gpt-6-luna"), Err("Claude Code runs Anthropic models only, not 'gpt-6-luna'".to_owned()));
        assert!(subject_engines(JudgeWith::Automatic, "mystery/model").is_err());
    }

    #[test]
    fn the_engine_is_spelled_one_way_for_settings_and_flags() {
        for with in JudgeWith::ALL {
            assert_eq!(JudgeWith::parse(with.as_str()), Some(with));
        }
        assert_eq!((JudgeWith::parse(" Automatic "), JudgeWith::parse("claude_code")), (Some(JudgeWith::Automatic), None));
        // A settings file spells each as a flag does, and reads the long form of `auto` too.
        for with in JudgeWith::ALL {
            assert_eq!(serde_json::to_value(with).unwrap(), serde_json::json!(with.as_str()));
        }
        assert_eq!(serde_json::from_value::<JudgeWith>(serde_json::json!("automatic")).unwrap(), JudgeWith::Automatic);
        assert_eq!(serde_json::to_value(JudgeEngine::ClaudeCode).unwrap(), serde_json::json!(JudgeEngine::ClaudeCode.as_str()));
        assert_eq!(judging(JudgeEngine::Api, "sonnet-5-5").label(), "sonnet-5-5");
        assert_eq!(judging(JudgeEngine::ClaudeCode, "sonnet-5-5").label(), "sonnet-5-5 via Claude Code");
    }

    #[test]
    fn a_model_a_client_dropped_moves_to_the_newest_of_its_family() {
        let codex: Vec<String> = ["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6.2-terra", "gpt-6.10-terra", "gpt-5.6-terra", "codex-auto-review"].map(str::to_owned).to_vec();
        assert_eq!(offered("gpt-6.2-terra", &codex), Offered::Same);
        assert_eq!(offered("openai/gpt-6.2-terra", &codex), Offered::Same);
        assert_eq!(offered("gpt-6.1-terra", &codex), Offered::Instead("gpt-6.10-terra".to_owned()));
        assert_eq!(offered("gpt-6-luna", &codex), Offered::Nothing);
        let claude: Vec<String> = ["claude-opus-5-5", "claude-sonnet-5-6", "claude-haiku-4-5-20251001"].map(str::to_owned).to_vec();
        assert_eq!(offered("sonnet-5-5", &claude), Offered::Instead("claude-sonnet-5-6".to_owned()));
        assert_eq!(offered("haiku-4-5-20251001", &claude), Offered::Same);
        assert_eq!(offered("sonnet-5-5", &[]), Offered::Nothing);
        // An id without its date is the dated model, and a date never outranks a version.
        assert_eq!(offered("haiku-4-5", &claude), Offered::Same);
        let opus: Vec<String> = ["claude-opus-4-20250514", "claude-opus-4-1-20250805"].map(str::to_owned).to_vec();
        assert_eq!(offered("opus-3", &opus), Offered::Instead("claude-opus-4-1-20250805".to_owned()));
    }
}
