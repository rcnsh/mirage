//! Which judge scores a run or a chat export: the engines a verdict can go through, the setting that picks one
//! with a model for each, and what that comes to on a machine, given what it can reach. Every default about the
//! judge is here, for the app and the command line alike.
//!
//! A judge is a model and an engine. The API is one engine: mirage's own request, with Inspect's generation
//! settings and nothing else in it. Claude Code and Codex are the others: the client makes the request on its
//! own sign-in and adds what it adds to every request it makes (`mirage_chat::judge` says what), so "Sonnet 5.5
//! via Claude Code" is another judge than "Sonnet 5.5", and a report never pools the two ([`crate::report`]).
//!
//! The setting is [`JudgeChoice`]: how the engine is picked ([`JudgeWith`], Automatic unless someone says) and
//! the model each engine judges with. [`JudgeChoice::resolve`] turns it into the one judge a run or an export
//! uses ([`Judging`]), given which engines can judge now ([`Reach`]). That happens once, when the run or the
//! export starts: a judge that fails later leaves its samples unscored, since a second judge's scores in the
//! same log are what a report refuses to pool.
//!
//! The model under test goes through the same engines ([`subject_engines`]): a run's samples are answered on the
//! API, or by Claude Code or Codex on their own sign-in (`mirage_eval::client`), one engine per model, settled once
//! when the run starts (`mirage_chat::subject::choose`). The setting is a [`JudgeWith`] there too, since the
//! choices are the same; only the model is fixed, since it is the model the run is of.

use mirage_inspect::EvalLog;
use mirage_model::Origin;
use mirage_model::names::{Provider, resolve};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What a verdict goes through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JudgeEngine {
    /// mirage's own call to the provider's API, on a key.
    Api,
    /// One `claude -p` per verdict, on Claude Code's sign-in.
    ClaudeCode,
    /// One `codex exec` per verdict, on Codex's sign-in.
    Codex,
}

impl JudgeEngine {
    /// Every engine, in the order Automatic tries them: the API first, whose request holds nothing but the
    /// judge's prompt, so a machine with a key is judged as it always was whatever is signed in beside it.
    pub const ALL: [JudgeEngine; 3] = [JudgeEngine::Api, JudgeEngine::ClaudeCode, JudgeEngine::Codex];

    /// The engine as a setting and a flag spell it: `api`, `claude-code`, `codex`. A client's is also the name its
    /// chat engine is recorded by (`mirage_chat::Client::name`).
    pub const fn as_str(self) -> &'static str {
        match self {
            JudgeEngine::Api => "api",
            JudgeEngine::ClaudeCode => "claude-code",
            JudgeEngine::Codex => "codex",
        }
    }

    /// The engine as people read it: the names the chat engines go by.
    pub fn label(self) -> &'static str {
        match self {
            JudgeEngine::Api => "API",
            JudgeEngine::ClaudeCode => "Claude Code",
            JudgeEngine::Codex => "Codex",
        }
    }

    /// The provider whose models the engine runs. The API runs every provider's.
    pub fn provider(self) -> Option<Provider> {
        match self {
            JudgeEngine::Api => None,
            JudgeEngine::ClaudeCode => Some(Provider::Anthropic),
            JudgeEngine::Codex => Some(Provider::OpenAi),
        }
    }

    /// Where a model's calls go through this engine, as provenance records it; the API's depends on the client
    /// mirage has for the provider, so it is [`Origin::Unknown`] here.
    pub fn origin(self) -> Origin {
        match self {
            JudgeEngine::Api => Origin::Unknown,
            JudgeEngine::ClaudeCode => Origin::ClaudeCode,
            JudgeEngine::Codex => Origin::Codex,
        }
    }

    /// The client engine that runs `provider`'s models: Claude Code for Anthropic's, Codex for OpenAI's.
    pub fn client_for(provider: Provider) -> JudgeEngine {
        match provider {
            Provider::Anthropic => JudgeEngine::ClaudeCode,
            Provider::OpenAi => JudgeEngine::Codex,
        }
    }

    /// The engine that answered `log`'s samples, as its provenance names it: `claude-code` or `codex` for a client,
    /// the API for everything else (`direct`, a log from before provenance).
    pub fn subject_of_log(log: &EvalLog) -> JudgeEngine {
        let engine = log.eval.metadata.as_ref().and_then(|m| m.get("provenance")).and_then(|p| p.get("engine")).and_then(Value::as_str);
        JudgeEngine::ALL.into_iter().find(|kind| *kind != JudgeEngine::Api && Some(kind.as_str()) == engine).unwrap_or(JudgeEngine::Api)
    }

    /// The engine that judged `log`, as its provenance says where the judge's calls went: a client where it
    /// names one, the API for everything else (a key, another endpoint, a log from before provenance).
    pub fn of_log(log: &EvalLog) -> JudgeEngine {
        let origin = log.eval.metadata.as_ref().and_then(|m| m.get("provenance")).and_then(|p| p.get("judge")).and_then(|j| j.get("origin")).and_then(Value::as_str);
        match origin {
            Some("claude_code") => JudgeEngine::ClaudeCode,
            Some("codex") => JudgeEngine::Codex,
            _ => JudgeEngine::Api,
        }
    }

    /// The model that judged `log`, as its run named it: the task's `judge` argument, else the scorer's (a chat
    /// export's). None for a log nothing judged.
    pub fn model_of_log(log: &EvalLog) -> Option<String> {
        let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_owned);
        text(log.eval.task_args.get("judge")).or_else(|| text(log.eval.scorers.as_ref().and_then(|s| s.first()).and_then(|s| s.option("judge"))))
    }

    /// The model the engine judges with unless someone names another. Pinned, and changed on purpose: a judge
    /// that followed a client's newest model would change under a set of results on the day the client updated.
    pub fn default_model(self) -> &'static str {
        match self {
            JudgeEngine::Api | JudgeEngine::ClaudeCode => crate::DEFAULT_JUDGE,
            JudgeEngine::Codex => "gpt-6.1-terra",
        }
    }
}

/// How the engine is picked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum JudgeWith {
    /// The first engine that can judge, in [`JudgeEngine::ALL`]'s order. Spelled `auto` in a settings file as
    /// on a command line ([`as_str`](Self::as_str)); `automatic` is read too.
    #[default]
    #[serde(rename = "auto", alias = "automatic")]
    Automatic,
    Api,
    ClaudeCode,
    Codex,
}

impl JudgeWith {
    pub const ALL: [JudgeWith; 4] = [JudgeWith::Automatic, JudgeWith::Api, JudgeWith::ClaudeCode, JudgeWith::Codex];

    /// The one engine asked for, or none for Automatic.
    pub fn engine(self) -> Option<JudgeEngine> {
        match self {
            JudgeWith::Automatic => None,
            JudgeWith::Api => Some(JudgeEngine::Api),
            JudgeWith::ClaudeCode => Some(JudgeEngine::ClaudeCode),
            JudgeWith::Codex => Some(JudgeEngine::Codex),
        }
    }

    /// As a setting and a flag spell it: `auto`, or the engine's own spelling.
    pub fn as_str(self) -> &'static str {
        self.engine().map_or("auto", JudgeEngine::as_str)
    }

    pub fn label(self) -> &'static str {
        self.engine().map_or("Automatic", JudgeEngine::label)
    }

    /// What `text` spells ([`as_str`](Self::as_str); `automatic` too).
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

/// The judge setting: how the engine is picked, and the model each engine judges with (a name in any form
/// `mirage_model::names` takes). An engine with no model named is left out of the choice.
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
        JudgeChoice { with: JudgeWith::Automatic, api: model(JudgeEngine::Api), claude_code: model(JudgeEngine::ClaudeCode), codex: model(JudgeEngine::Codex) }
    }
}

impl JudgeChoice {
    /// The model `engine` judges with.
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

    /// The choice a command line makes: `with`, and each engine's own model unless one `model` is named. A named
    /// model is the judge whatever engine reaches it, so it is the API's model and its own provider's client's,
    /// and the other client is left out: `--judge opus-5-5` never ends up judged by a GPT model because Codex
    /// was what could be reached. Naming a model an engine asked for by name can't run is refused here.
    pub fn naming(with: JudgeWith, model: Option<&str>) -> Result<JudgeChoice, String> {
        let Some(model) = model.map(str::trim).filter(|m| !m.is_empty()) else { return Ok(JudgeChoice { with, ..JudgeChoice::default() }) };
        let (provider, _) = resolve(model).map_err(|e| format!("the judge {e}"))?;
        if let Some(engine) = with.engine() {
            fits(engine, model)?;
        }
        let of = |engine: JudgeEngine| if engine.provider().is_none_or(|p| p == provider) { model.to_owned() } else { String::new() };
        Ok(JudgeChoice { with, api: of(JudgeEngine::Api), claude_code: of(JudgeEngine::ClaudeCode), codex: of(JudgeEngine::Codex) })
    }

    /// The engines the choice could come to, in the order they are tried: the one asked for, or every engine
    /// with a model named.
    pub fn candidates(&self) -> Vec<JudgeEngine> {
        match self.with.engine() {
            Some(engine) => vec![engine],
            None => JudgeEngine::ALL.into_iter().filter(|engine| !self.model(*engine).trim().is_empty()).collect(),
        }
    }

    /// Why `engine` can't judge with the model this choice gives it, whatever it can reach: no model named, or
    /// another provider's. An engine that doesn't fit is passed over, so nobody need ask whether it can judge.
    pub fn fits(&self, engine: JudgeEngine) -> Result<(), String> {
        fits(engine, self.model(engine).trim())
    }

    /// The judge this choice comes to, given what can judge now. `Err` says why nothing can, in words that say
    /// what to do about it: the one engine asked for, or under Automatic every engine tried.
    pub fn resolve(&self, reach: &Reach) -> Result<Judging, String> {
        let mut whys = Vec::new();
        for engine in self.candidates() {
            let model = self.model(engine).trim();
            let able = fits(engine, model).and_then(|()| reach.of(engine).clone());
            match able {
                Ok(()) => return Ok(Judging { engine, model: model.to_owned() }),
                Err(why) => whys.push(why),
            }
        }
        match (self.with.engine(), whys.as_slice()) {
            (Some(_), [why]) => Err(why.clone()),
            (_, []) => Err("no judge is set: name a model for an engine to judge with".to_owned()),
            _ => Err(format!("nothing can judge: {}", whys.join("; "))),
        }
    }
}

/// Why `engine` can't judge with `model`: no model named, a name no provider answers to, or another provider's.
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

/// Whether each engine can judge now: `Ok`, or why not, as a clause that says what to do about it ("no
/// Anthropic API key: add one in Settings › Accounts", "Claude Code isn't signed in: run `claude auth login`").
/// The API's is about the provider of the model the API would judge with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reach {
    pub api: Result<(), String>,
    pub claude_code: Result<(), String>,
    pub codex: Result<(), String>,
}

impl Reach {
    /// No engine asked yet. A caller that asks an engine only once the ones before it can't judge starts
    /// here and fills in each answer ([`set`](Self::set)) in [`JudgeChoice::candidates`]' order, stopping at
    /// the first that can: [`JudgeChoice::resolve`] reads no further than that one.
    pub fn unasked() -> Reach {
        let unasked = || Err("it wasn't asked".to_owned());
        Reach { api: unasked(), claude_code: unasked(), codex: unasked() }
    }

    pub fn set(&mut self, engine: JudgeEngine, able: Result<(), String>) {
        match engine {
            JudgeEngine::Api => self.api = able,
            JudgeEngine::ClaudeCode => self.claude_code = able,
            JudgeEngine::Codex => self.codex = able,
        }
    }

    /// Every engine reachable: for a caller that knows it (a test, a scripted run).
    pub fn all() -> Reach {
        Reach { api: Ok(()), claude_code: Ok(()), codex: Ok(()) }
    }

    pub fn of(&self, engine: JudgeEngine) -> &Result<(), String> {
        match engine {
            JudgeEngine::Api => &self.api,
            JudgeEngine::ClaudeCode => &self.claude_code,
            JudgeEngine::Codex => &self.codex,
        }
    }
}

/// The engines a run of `model` (any form `mirage_model::names` takes) could answer through under `with`, in the
/// order they are tried: the one named, or under Automatic the API, then the client that runs the model's
/// provider. `Err` when the engine named can't run the model whatever it can reach.
pub fn subject_engines(with: JudgeWith, model: &str) -> Result<Vec<JudgeEngine>, String> {
    let (provider, _) = resolve(model).map_err(|e| e.to_string())?;
    match with.engine() {
        Some(engine) => match engine.provider() {
            Some(runs) if runs != provider => Err(format!("{} runs {} models only, not '{model}'", engine.label(), runs.label())),
            _ => Ok(vec![engine]),
        },
        None => Ok(vec![JudgeEngine::Api, JudgeEngine::client_for(provider)]),
    }
}

/// The judge of one run or export: its engine and its model, as the setting named it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Judging {
    pub engine: JudgeEngine,
    pub model: String,
}

impl Judging {
    /// The judge as a line names it: `sonnet-5-5`, or `sonnet-5-5 via Claude Code` for a client's.
    pub fn label(&self) -> String {
        via(&self.model, self.engine)
    }
}

/// The judge of `log` as a line names it: its model's short name, with the client it judged through
/// (`sonnet-5-5 via Claude Code`). None for a log nothing judged.
pub fn judge_of_log(log: &EvalLog) -> Option<String> {
    JudgeEngine::model_of_log(log).map(|model| via(mirage_model::names::short(&model), JudgeEngine::of_log(log)))
}

/// `judge` as a line names it when `engine` judged: the name alone for the API, `<name> via <client>` otherwise.
pub fn via(judge: &str, engine: JudgeEngine) -> String {
    match engine {
        JudgeEngine::Api => judge.to_owned(),
        client => format!("{judge} via {}", client.label()),
    }
}

/// What a client offers for a model a judge names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Offered {
    /// The model itself.
    Same,
    /// Not that one: the newest it does offer of the same family (`gpt-6.2-terra` for `gpt-6.1-terra`).
    Instead(String),
    /// Nothing of that family. The judge keeps the name, and the client refuses it in its own words.
    Nothing,
}

/// What a client that lists the models `offered` (API ids) has for `wanted` (a name in any form
/// `mirage_model::names` takes). A pinned default outlives the model it names: a client stops listing an old
/// model, and the default judge then moves to the newest of the same family, which the caller says in the run.
/// A client's list isn't everything it runs (Codex hides models it still runs, and Claude Code lists only its
/// aliases' models under an API key), so this says what the list holds and the caller decides whose model may
/// move (`mirage_chat::judge::settle`: the default only).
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

/// Whether a part of a model id is the date some ids end in (`20251001`).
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

    fn reach(api: bool, claude_code: bool, codex: bool) -> Reach {
        let able = |ok: bool, why: &str| if ok { Ok(()) } else { Err(why.to_owned()) };
        Reach { api: able(api, "no Anthropic API key"), claude_code: able(claude_code, "Claude Code isn't signed in"), codex: able(codex, "Codex isn't signed in") }
    }

    fn judging(engine: JudgeEngine, model: &str) -> Judging {
        Judging { engine, model: model.to_owned() }
    }

    /// Automatic takes the API whenever it can judge, then Claude Code, then Codex, each with its own model.
    #[test]
    fn automatic_takes_the_first_engine_that_can_judge() {
        let choice = JudgeChoice::default();
        assert_eq!(choice.resolve(&reach(true, true, true)), Ok(judging(JudgeEngine::Api, "sonnet-5-5")));
        assert_eq!(choice.resolve(&reach(false, true, true)), Ok(judging(JudgeEngine::ClaudeCode, "sonnet-5-5")));
        assert_eq!(choice.resolve(&reach(false, false, true)), Ok(judging(JudgeEngine::Codex, "gpt-6.1-terra")));
        assert_eq!(choice.resolve(&reach(false, false, false)), Err("nothing can judge: no Anthropic API key; Claude Code isn't signed in; Codex isn't signed in".to_owned()));
    }

    /// An engine asked for by name is the judge or nothing is: no other engine stands in for it.
    #[test]
    fn a_named_engine_is_never_swapped_for_another() {
        let codex = JudgeChoice { with: JudgeWith::Codex, ..JudgeChoice::default() };
        assert_eq!(codex.resolve(&reach(true, true, true)), Ok(judging(JudgeEngine::Codex, "gpt-6.1-terra")));
        assert_eq!(codex.resolve(&reach(true, true, false)), Err("Codex isn't signed in".to_owned()));
        let api = JudgeChoice { with: JudgeWith::Api, ..JudgeChoice::default() };
        assert_eq!(api.resolve(&reach(false, true, true)), Err("no Anthropic API key".to_owned()));
    }

    /// A client runs its own provider's models: another's is refused by name, and under Automatic that engine
    /// is passed over with the reason kept.
    #[test]
    fn a_client_judges_with_its_own_providers_models_only() {
        let wrong = JudgeChoice { with: JudgeWith::ClaudeCode, claude_code: "gpt-6-luna".into(), ..JudgeChoice::default() };
        assert_eq!(wrong.resolve(&Reach::all()), Err("Claude Code judges with Anthropic models only, not 'gpt-6-luna'".to_owned()));
        let automatic = JudgeChoice { claude_code: "gpt-6-luna".into(), ..JudgeChoice::default() };
        assert_eq!(automatic.resolve(&reach(false, true, true)), Ok(judging(JudgeEngine::Codex, "gpt-6.1-terra")));
        // The API runs either provider's.
        let gpt = JudgeChoice { api: "gpt-6-luna".into(), ..JudgeChoice::default() };
        assert_eq!(gpt.resolve(&Reach::all()), Ok(judging(JudgeEngine::Api, "gpt-6-luna")));
    }

    /// One model named on a command line is the judge by whatever engine reaches it, and never another
    /// provider's model because that provider's client was the one signed in.
    #[test]
    fn a_named_model_is_judged_by_an_engine_that_runs_it() {
        let opus = JudgeChoice::naming(JudgeWith::Automatic, Some("opus-5-5")).unwrap();
        assert_eq!((opus.api.as_str(), opus.claude_code.as_str(), opus.codex.as_str()), ("opus-5-5", "opus-5-5", ""));
        assert_eq!(opus.resolve(&reach(false, true, true)), Ok(judging(JudgeEngine::ClaudeCode, "opus-5-5")));
        assert_eq!(opus.resolve(&reach(false, false, true)), Err("nothing can judge: no Anthropic API key; Claude Code isn't signed in".to_owned()));
        let terra = JudgeChoice::naming(JudgeWith::Automatic, Some("gpt-6.1-terra")).unwrap();
        assert_eq!(terra.candidates(), [JudgeEngine::Api, JudgeEngine::Codex]);
        assert_eq!(JudgeChoice::naming(JudgeWith::Codex, Some("opus-5-5")), Err("Codex judges with OpenAI models only, not 'opus-5-5'".to_owned()));
        // No model named: each engine's own.
        assert_eq!(JudgeChoice::naming(JudgeWith::ClaudeCode, None).unwrap(), JudgeChoice { with: JudgeWith::ClaudeCode, ..JudgeChoice::default() });
        assert_eq!(JudgeChoice::naming(JudgeWith::Automatic, Some(" ")).unwrap(), JudgeChoice::default());
    }

    /// A model under test goes through the engine named, which must run its provider's models, or under
    /// Automatic through the API and then its own provider's client.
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

    /// A pinned model the client no longer lists moves to the newest it lists of the same family, and to
    /// nothing else.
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
