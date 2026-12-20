//! Which engine (the API, Claude Code, Codex) runs a model under test, or judges: one walk, for both.
//! [`walk`] is the pure decision; [`decide`] asks a [`Machine`] exactly what it waits on, and the app walks its cache.

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use mirage_eval::judges::{JudgeChoice, JudgeEngine, JudgeWith, subject_engines};
use mirage_model::{Api, ModelList};

use crate::client::Client;
use crate::harness::SignIn;

#[derive(Clone, Copy, Debug)]
pub enum Choosing<'a> {
    Subject { with: JudgeWith, model: &'a str },
    Judge(&'a JudgeChoice),
}

/// `fits`: why the engine can't take the model whatever it can reach.
struct Step {
    engine: JudgeEngine,
    model: String,
    fits: Result<(), String>,
}

impl Choosing<'_> {
    fn steps(&self) -> Result<Vec<Step>, String> {
        match self {
            Choosing::Subject { with, model } => Ok(subject_engines(*with, model)?.into_iter().map(|engine| Step { engine, model: (*model).to_owned(), fits: Ok(()) }).collect()),
            Choosing::Judge(choice) => Ok(choice.candidates().into_iter().map(|engine| Step { engine, model: choice.model(engine).trim().to_owned(), fits: choice.fits(engine) }).collect()),
        }
    }

    /// `said` is as [`Client::usable`] reads it. `Err` is a clause that says what to do.
    pub fn able(&self, client: Client, said: &Result<SignIn, String>) -> Result<(), String> {
        let cant = match self {
            Choosing::Subject { .. } => "can't run it",
            Choosing::Judge(_) => "can't judge",
        };
        match said {
            Ok(SignIn::In { .. }) => Ok(()),
            Ok(SignIn::Out) => Err(client.signed_out()),
            Err(why) => Err(format!("{} {cant}: {why}", client.label())),
        }
    }

    fn refused(&self, whys: &[String]) -> String {
        let named = match self {
            Choosing::Subject { with, .. } => with.engine(),
            Choosing::Judge(choice) => choice.with.engine(),
        };
        match (self, named, whys) {
            (_, Some(_), [why]) => why.clone(),
            (Choosing::Judge(_), _, []) => "no judge is set: name a model for an engine to judge with".to_owned(),
            (Choosing::Judge(_), _, _) => format!("nothing can judge: {}", whys.join("; ")),
            (Choosing::Subject { model, .. }, _, _) => format!("nothing can run {model}: {}", whys.join("; ")),
        }
    }
}

pub trait Known {
    /// Whether the API can call `model` now: `Err` says which credentials are missing.
    fn api(&self, model: &str) -> Result<(), String>;

    /// As [`Client::usable`] reads it; `None` while it hasn't answered.
    fn sign_in(&self, client: Client) -> Option<Result<SignIn, String>>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Walked {
    Chosen {
        engine: JudgeEngine,
        model: String,
    },
    /// It turns on what `client` says of its sign-in, which isn't known yet; the engines after it matter only once
    /// it can't.
    Waiting(Client),
    Refused(String),
}

/// Where `choosing` comes to on what is `known`: the first engine that can, a client that hasn't said, or a
/// refusal in words that say what to do about it.
pub fn walk(choosing: &Choosing, known: &dyn Known) -> Walked {
    let steps = match choosing.steps() {
        Ok(steps) => steps,
        Err(why) => return Walked::Refused(why),
    };
    let mut whys = Vec::new();
    for Step { engine, model, fits } in steps {
        let able = match (fits, Client::of(engine)) {
            (Err(why), _) => Err(why),
            (Ok(()), None) => known.api(&model),
            (Ok(()), Some(client)) => match known.sign_in(client) {
                Some(said) => choosing.able(client, &said),
                None => return Walked::Waiting(client),
            },
        };
        match able {
            Ok(()) => return Walked::Chosen { engine, model },
            Err(why) => whys.push(why),
        }
    }
    Walked::Refused(choosing.refused(&whys))
}

/// The clients to ask again: those the walk reaches before an engine that can, were every client not known to be
/// signed in unable, since one signed out when last asked may have signed in since. Empty where the API can.
pub fn turns_on(choosing: &Choosing, known: &dyn Known) -> Vec<Client> {
    struct Doubting<'a> {
        known: &'a dyn Known,
        passed: Mutex<Vec<Client>>,
    }
    impl Known for Doubting<'_> {
        fn api(&self, model: &str) -> Result<(), String> {
            self.known.api(model)
        }
        fn sign_in(&self, client: Client) -> Option<Result<SignIn, String>> {
            match self.known.sign_in(client) {
                Some(Ok(SignIn::In { with })) => Some(Ok(SignIn::In { with })),
                _ => {
                    self.passed.lock().unwrap_or_else(|e| e.into_inner()).push(client);
                    Some(Ok(SignIn::Out))
                }
            }
        }
    }
    let doubting = Doubting { known, passed: Mutex::new(Vec::new()) };
    walk(choosing, &doubting);
    doubting.passed.into_inner().unwrap_or_else(|e| e.into_inner())
}

#[async_trait]
pub trait Machine: Sync {
    /// Whether the API can run `model` now: `Err` says which credentials are missing.
    fn api(&self, model: &str) -> Result<(), String>;

    /// As [`Client::usable`] reads it.
    async fn sign_in(&self, client: Client) -> Result<SignIn, String>;

    async fn models(&self, client: Client) -> Result<ModelList, String>;

    /// Whether an endpoint's `model` can be spoken to in `api`: `Err` says why not (its endpoint doesn't serve it).
    fn speaks(&self, model: &str, api: Api) -> Result<(), String>;
}

/// What a [`Machine`] has said so far: each answer is asked for once.
struct Asked<'a> {
    machine: &'a dyn Machine,
    api: Mutex<HashMap<String, Result<(), String>>>,
    said: HashMap<Client, Result<SignIn, String>>,
}

impl Known for Asked<'_> {
    fn api(&self, model: &str) -> Result<(), String> {
        let mut api = self.api.lock().unwrap_or_else(|e| e.into_inner());
        api.entry(model.to_owned()).or_insert_with(|| self.machine.api(model)).clone()
    }

    fn sign_in(&self, client: Client) -> Option<Result<SignIn, String>> {
        self.said.get(&client).cloned()
    }
}

/// The engine `choosing` comes to on `machine`, and its model. The machine is asked only what the walk waits on,
/// so a machine with a key starts no client.
pub async fn decide(choosing: &Choosing<'_>, machine: &dyn Machine) -> Result<(JudgeEngine, String), String> {
    let mut asked = Asked { machine, api: Mutex::new(HashMap::new()), said: HashMap::new() };
    loop {
        let walked = walk(choosing, &asked);
        match walked {
            Walked::Chosen { engine, model } => return Ok((engine, model)),
            Walked::Refused(why) => return Err(why),
            Walked::Waiting(client) => {
                let said = machine.sign_in(client).await;
                asked.said.insert(client, said);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Table {
        api: Result<(), String>,
        claude_code: Option<Result<SignIn, String>>,
        codex: Option<Result<SignIn, String>>,
    }

    const NO_KEY: &str = "no Anthropic API key";
    const CLAUDE_OUT: &str = "Claude Code isn't signed in: run `claude auth login` in a terminal";
    const CODEX_OUT: &str = "Codex isn't signed in: run `codex login` in a terminal";

    impl Known for Table {
        fn api(&self, _: &str) -> Result<(), String> {
            self.api.clone()
        }
        fn sign_in(&self, client: Client) -> Option<Result<SignIn, String>> {
            match client {
                Client::ClaudeCode => self.claude_code.clone(),
                Client::Codex => self.codex.clone(),
            }
        }
    }

    fn signed(yes: bool) -> Option<Result<SignIn, String>> {
        Some(Ok(if yes { SignIn::In { with: None } } else { SignIn::Out }))
    }

    /// The API's answer, then each client's: `Some(true)` signed in, `Some(false)` out, `None` not said yet.
    fn table(api: bool, claude_code: Option<bool>, codex: Option<bool>) -> Table {
        Table { api: if api { Ok(()) } else { Err(NO_KEY.to_owned()) }, claude_code: claude_code.and_then(signed), codex: codex.and_then(signed) }
    }

    fn chosen(engine: JudgeEngine, model: &str) -> Walked {
        Walked::Chosen { engine, model: model.to_owned() }
    }

    fn refused(why: &str) -> Walked {
        Walked::Refused(why.to_owned())
    }

    fn subject(with: JudgeWith, model: &str) -> Choosing<'_> {
        Choosing::Subject { with, model }
    }

    #[test]
    fn the_api_comes_first_while_it_can() {
        let automatic = JudgeChoice { with: JudgeWith::Automatic, ..JudgeChoice::default() };
        let haiku = subject(JudgeWith::Automatic, "haiku-5-5");
        for clients in [None, Some(false), Some(true)] {
            let known = table(true, clients, clients);
            assert_eq!(walk(&Choosing::Judge(&automatic), &known), chosen(JudgeEngine::Api, "sonnet-5-5"));
            assert_eq!(walk(&haiku, &known), chosen(JudgeEngine::Api, "haiku-5-5"));
            assert_eq!(turns_on(&Choosing::Judge(&automatic), &known), [], "nobody is asked again");
        }
        let gpt = JudgeChoice { api: "gpt-6-luna".into(), with: JudgeWith::Automatic, ..JudgeChoice::default() };
        assert_eq!(walk(&Choosing::Judge(&gpt), &table(true, None, None)), chosen(JudgeEngine::Api, "gpt-6-luna"), "the API runs either provider's");
    }

    #[test]
    fn a_client_is_waited_on_only_once_the_ones_before_it_cant() {
        let judge = JudgeChoice { with: JudgeWith::Automatic, ..JudgeChoice::default() };
        let judge = Choosing::Judge(&judge);
        assert_eq!(walk(&judge, &table(false, None, None)), Walked::Waiting(Client::ClaudeCode));
        assert_eq!(walk(&judge, &table(false, None, Some(true))), Walked::Waiting(Client::ClaudeCode), "Codex's answer waits on Claude Code's");
        assert_eq!(walk(&judge, &table(false, Some(true), None)), chosen(JudgeEngine::ClaudeCode, "sonnet-5-5"));
        assert_eq!(walk(&judge, &table(false, Some(false), None)), Walked::Waiting(Client::Codex));
        assert_eq!(walk(&judge, &table(false, Some(false), Some(true))), chosen(JudgeEngine::Codex, "gpt-6.1-terra"));
        assert_eq!(walk(&judge, &table(false, Some(false), Some(false))), refused(&format!("nothing can judge: {NO_KEY}; {CLAUDE_OUT}; {CODEX_OUT}")));

        assert_eq!(walk(&subject(JudgeWith::Automatic, "haiku-5-5"), &table(false, None, Some(true))), Walked::Waiting(Client::ClaudeCode));
        assert_eq!(walk(&subject(JudgeWith::Automatic, "gpt-6-luna"), &table(false, Some(true), None)), Walked::Waiting(Client::Codex));
        assert_eq!(walk(&subject(JudgeWith::Automatic, "gpt-6-luna"), &table(false, Some(true), Some(true))), chosen(JudgeEngine::Codex, "gpt-6-luna"));
        assert_eq!(walk(&subject(JudgeWith::Automatic, "haiku-5-5"), &table(false, Some(false), Some(true))), refused(&format!("nothing can run haiku-5-5: {NO_KEY}; {CLAUDE_OUT}")));
    }

    #[test]
    fn the_clients_to_ask_again_are_the_ones_the_choice_turns_on() {
        let judge = JudgeChoice { with: JudgeWith::Automatic, ..JudgeChoice::default() };
        let judge = Choosing::Judge(&judge);
        assert_eq!(turns_on(&judge, &table(false, None, None)), [Client::ClaudeCode, Client::Codex]);
        assert_eq!(turns_on(&judge, &table(false, Some(false), Some(true))), [Client::ClaudeCode]);
        assert_eq!(turns_on(&judge, &table(false, Some(true), Some(false))), []);
        assert_eq!(turns_on(&subject(JudgeWith::Automatic, "gpt-6-luna"), &table(false, Some(false), Some(false))), [Client::Codex]);
        assert_eq!(turns_on(&subject(JudgeWith::Codex, "gpt-6-luna"), &table(true, None, None)), [Client::Codex], "an engine named is asked, key or no key");
    }

    #[test]
    fn an_engine_named_is_never_swapped_for_another() {
        let codex = JudgeChoice { with: JudgeWith::Codex, ..JudgeChoice::default() };
        assert_eq!(walk(&Choosing::Judge(&codex), &table(true, Some(true), None)), Walked::Waiting(Client::Codex));
        assert_eq!(walk(&Choosing::Judge(&codex), &table(true, Some(true), Some(false))), refused(CODEX_OUT));
        let api = JudgeChoice { with: JudgeWith::Api, ..JudgeChoice::default() };
        assert_eq!(walk(&Choosing::Judge(&api), &table(false, Some(true), Some(true))), refused(NO_KEY));

        assert_eq!(walk(&subject(JudgeWith::ClaudeCode, "haiku-5-5"), &table(true, Some(false), Some(true))), refused(CLAUDE_OUT));
        assert_eq!(walk(&subject(JudgeWith::Api, "haiku-5-5"), &table(false, Some(true), Some(true))), refused(NO_KEY));
        assert_eq!(walk(&subject(JudgeWith::Codex, "haiku-5-5"), &table(true, None, None)), refused("Codex runs OpenAI models only, not 'haiku-5-5'"), "refused before anything is asked");
        assert!(matches!(walk(&subject(JudgeWith::Automatic, "mystery/model"), &table(true, None, None)), Walked::Refused(_)));
    }

    #[test]
    fn a_model_named_for_the_judge_is_judged_only_by_an_engine_that_runs_it() {
        let opus = JudgeChoice::naming(JudgeWith::Automatic, Some("opus-5-5")).unwrap();
        let opus = Choosing::Judge(&opus);
        assert_eq!(walk(&opus, &table(false, Some(true), Some(true))), chosen(JudgeEngine::ClaudeCode, "opus-5-5"));
        assert_eq!(walk(&opus, &table(false, Some(false), None)), refused(&format!("nothing can judge: {NO_KEY}; {CLAUDE_OUT}")), "Codex is never waited on for a Claude judge");
        assert_eq!(turns_on(&opus, &table(false, Some(false), None)), [Client::ClaudeCode]);

        let wrong = JudgeChoice { claude_code: "gpt-6-luna".into(), with: JudgeWith::Automatic, ..JudgeChoice::default() };
        assert_eq!(walk(&Choosing::Judge(&wrong), &table(false, None, Some(true))), chosen(JudgeEngine::Codex, "gpt-6.1-terra"), "Claude Code isn't waited on");
        let named = JudgeChoice { with: JudgeWith::ClaudeCode, ..wrong };
        assert_eq!(walk(&Choosing::Judge(&named), &table(true, Some(true), Some(true))), refused("Claude Code judges with Anthropic models only, not 'gpt-6-luna'"));
        let none = JudgeChoice { api: String::new(), claude_code: String::new(), codex: String::new(), with: JudgeWith::Automatic };
        assert_eq!(walk(&Choosing::Judge(&none), &table(true, None, None)), refused("no judge is set: name a model for an engine to judge with"));
    }

    #[test]
    fn a_refusal_says_what_the_client_couldnt_do() {
        let failed = Some(Err("no `codex` on PATH".to_owned()));
        let judge = JudgeChoice { with: JudgeWith::Codex, ..JudgeChoice::default() };
        let known = Table { api: Ok(()), claude_code: None, codex: failed };
        assert_eq!(walk(&Choosing::Judge(&judge), &known), refused("Codex can't judge: no `codex` on PATH"));
        assert_eq!(walk(&subject(JudgeWith::Codex, "gpt-6-luna"), &known), refused("Codex can't run it: no `codex` on PATH"));
    }
}
