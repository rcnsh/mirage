//! Which engine (the API, Claude Code, Codex) runs a model under test, or judges: one walk, for both.
//!
//! [`walk`] is the decision itself, pure and synchronous. It goes through the engines in the order
//! [`Choosing`] gives (`mirage_eval::judges`' [`subject_engines`] for a run's model, [`JudgeChoice`]'s
//! candidates for the judge), passes over one that can't take the model whatever it can reach, and asks each other
//! one, in turn, whether it can now ([`Known`]): the API whether its provider has credentials, a client what it
//! said of its sign-in. It stops at the first that can ([`Walked::Chosen`]), at a client that hasn't said yet
//! ([`Walked::Waiting`]: the engines after it only matter once it can't), or once none can
//! ([`Walked::Refused`], with the reason in words that say what to do about it). A subject and a judge differ only
//! in their engines and in what a refusal says ("can't run it", "can't judge"), which is [`Choosing`]'s.
//!
//! The walk has two adapters. [`decide`] is the engine's and the command line's: it asks a [`Machine`] for exactly
//! what the walk waits on, one client at a time, so a machine with a key for the model's provider starts no
//! client. The app's is its own `Known`, read from what it has cached, which can say [`Walked::Waiting`] where
//! [`decide`] would ask; [`turns_on`] says which clients to ask again.

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use mirage_eval::judges::{JudgeChoice, JudgeEngine, JudgeWith, subject_engines};
use mirage_model::ModelList;

use crate::client::Client;
use crate::harness::SignIn;

/// What an engine is being chosen for.
#[derive(Clone, Copy, Debug)]
pub enum Choosing<'a> {
    /// A run's model under test, `model` (any form `mirage_model::names` takes), under `with`.
    Subject { with: JudgeWith, model: &'a str },
    /// The judge of a run or an export.
    Judge(&'a JudgeChoice),
}

/// One engine the walk may come to: its model, and why it can't take that model whatever it can reach.
struct Step {
    engine: JudgeEngine,
    model: String,
    fits: Result<(), String>,
}

impl Choosing<'_> {
    /// The engines, in the order they are tried. `Err` when the choice is refused before any is asked (a model
    /// no provider answers to; an engine named that can't run the model under test).
    fn steps(&self) -> Result<Vec<Step>, String> {
        match self {
            Choosing::Subject { with, model } => Ok(subject_engines(*with, model)?.into_iter().map(|engine| Step { engine, model: (*model).to_owned(), fits: Ok(()) }).collect()),
            Choosing::Judge(choice) => Ok(choice.candidates().into_iter().map(|engine| Step { engine, model: choice.model(engine).trim().to_owned(), fits: choice.fits(engine) }).collect()),
        }
    }

    /// Whether `client` can take the model now, given what it said of its sign-in (`said`, as a run or a judge
    /// reads it: [`Client::usable`]). `Err` is a clause that says what to do ("Claude Code isn't signed in: run
    /// `claude auth login` in a terminal", "Codex can't judge: no `codex` on PATH").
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

    /// Why nothing could, from why each engine tried couldn't: the one engine named's own reason, else all of them.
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

/// What is known of each engine now.
pub trait Known {
    /// Whether the API can call `model` now: `Err` says which credentials are missing.
    fn api(&self, model: &str) -> Result<(), String>;

    /// What `client` said of its sign-in, as a run or a judge reads it ([`Client::usable`]); `None` while it
    /// hasn't been asked, or hasn't answered.
    fn sign_in(&self, client: Client) -> Option<Result<SignIn, String>>;
}

/// Where a walk ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Walked {
    /// `engine` takes it, with `model`: the model under test, or the model the choice gives that engine's judge.
    Chosen { engine: JudgeEngine, model: String },
    /// It turns on what `client` says of its sign-in, which isn't known yet.
    Waiting(Client),
    /// Nothing can, and why.
    Refused(String),
}

/// Where `choosing` comes to on what is `known` (the module's doc says how).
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

/// The clients `choosing` turns on that aren't known to be signed in, in the order they are tried: each one the
/// walk reaches before an engine that can, were every client that hasn't said it is signed in unable. For asking
/// again: a client that was signed out when last asked may have been signed in since, in a terminal, and one
/// after it matters only while it can't. Empty where the API can take the model, so nobody is asked.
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

/// What a machine says of its engines, for [`decide`]: the app's engine and the command line each answer from
/// what they hold (keys, clients), and a test from a table.
#[async_trait]
pub trait Machine: Sync {
    /// Whether the API can run `model` now: `Err` says which credentials are missing.
    fn api(&self, model: &str) -> Result<(), String>;

    /// What `client` says of its sign-in, as a judge or a run reads it ([`Client::usable`]).
    async fn sign_in(&self, client: Client) -> Result<SignIn, String>;

    /// The models `client` offers.
    async fn models(&self, client: Client) -> Result<ModelList, String>;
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

/// The engine `choosing` comes to on `machine`, and its model ([`Walked::Chosen`]), or why nothing can. The
/// machine is asked exactly what the walk waits on, in order, so a client is asked only once every engine before
/// it can't, and a machine with a key starts none.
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

    /// What a machine knows, as a table: the API's answer, and each client's sign-in where it has said.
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

    /// The API takes it whenever it can, whatever is signed in beside it, and nothing after it is read.
    #[test]
    fn the_api_comes_first_while_it_can() {
        let automatic = JudgeChoice::default();
        let haiku = subject(JudgeWith::Automatic, "haiku-5-5");
        for clients in [None, Some(false), Some(true)] {
            let known = table(true, clients, clients);
            assert_eq!(walk(&Choosing::Judge(&automatic), &known), chosen(JudgeEngine::Api, "sonnet-5-5"));
            assert_eq!(walk(&haiku, &known), chosen(JudgeEngine::Api, "haiku-5-5"));
            assert_eq!(turns_on(&Choosing::Judge(&automatic), &known), [], "nobody is asked again");
        }
        let gpt = JudgeChoice { api: "gpt-6-luna".into(), ..JudgeChoice::default() };
        assert_eq!(walk(&Choosing::Judge(&gpt), &table(true, None, None)), chosen(JudgeEngine::Api, "gpt-6-luna"), "the API runs either provider's");
    }

    /// Each client is waited on only once every engine before it can't, and the walk goes no further than one that
    /// hasn't said. A model under test waits only on its own provider's client.
    #[test]
    fn a_client_is_waited_on_only_once_the_ones_before_it_cant() {
        let judge = JudgeChoice::default();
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

    /// The clients to ask again are the ones the walk reaches before an engine that can, not signed in or not yet
    /// asked; a client signed in ends the list, and so does the API.
    #[test]
    fn the_clients_to_ask_again_are_the_ones_the_choice_turns_on() {
        let judge = JudgeChoice::default();
        let judge = Choosing::Judge(&judge);
        assert_eq!(turns_on(&judge, &table(false, None, None)), [Client::ClaudeCode, Client::Codex]);
        assert_eq!(turns_on(&judge, &table(false, Some(false), Some(true))), [Client::ClaudeCode]);
        assert_eq!(turns_on(&judge, &table(false, Some(true), Some(false))), []);
        assert_eq!(turns_on(&subject(JudgeWith::Automatic, "gpt-6-luna"), &table(false, Some(false), Some(false))), [Client::Codex]);
        assert_eq!(turns_on(&subject(JudgeWith::Codex, "gpt-6-luna"), &table(true, None, None)), [Client::Codex], "an engine named is asked, key or no key");
    }

    /// An engine named takes it or nothing does, in its own words: no other engine stands in for it.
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

    /// A model named for the judge is only ever judged by an engine that runs it: an engine given another
    /// provider's model is passed over unasked, with its reason kept.
    #[test]
    fn a_model_named_for_the_judge_is_judged_only_by_an_engine_that_runs_it() {
        let opus = JudgeChoice::naming(JudgeWith::Automatic, Some("opus-5-5")).unwrap();
        let opus = Choosing::Judge(&opus);
        assert_eq!(walk(&opus, &table(false, Some(true), Some(true))), chosen(JudgeEngine::ClaudeCode, "opus-5-5"));
        assert_eq!(walk(&opus, &table(false, Some(false), None)), refused(&format!("nothing can judge: {NO_KEY}; {CLAUDE_OUT}")), "Codex is never waited on for a Claude judge");
        assert_eq!(turns_on(&opus, &table(false, Some(false), None)), [Client::ClaudeCode]);

        let wrong = JudgeChoice { claude_code: "gpt-6-luna".into(), ..JudgeChoice::default() };
        assert_eq!(walk(&Choosing::Judge(&wrong), &table(false, None, Some(true))), chosen(JudgeEngine::Codex, "gpt-6.1-terra"), "Claude Code isn't waited on");
        let named = JudgeChoice { with: JudgeWith::ClaudeCode, ..wrong };
        assert_eq!(walk(&Choosing::Judge(&named), &table(true, Some(true), Some(true))), refused("Claude Code judges with Anthropic models only, not 'gpt-6-luna'"));
        let none = JudgeChoice { api: String::new(), claude_code: String::new(), codex: String::new(), ..JudgeChoice::default() };
        assert_eq!(walk(&Choosing::Judge(&none), &table(true, None, None)), refused("no judge is set: name a model for an engine to judge with"));
    }

    /// A client's failure to answer reads in the words of what it was asked for.
    #[test]
    fn a_refusal_says_what_the_client_couldnt_do() {
        let failed = Some(Err("no `codex` on PATH".to_owned()));
        let judge = JudgeChoice { with: JudgeWith::Codex, ..JudgeChoice::default() };
        let known = Table { api: Ok(()), claude_code: None, codex: failed };
        assert_eq!(walk(&Choosing::Judge(&judge), &known), refused("Codex can't judge: no `codex` on PATH"));
        assert_eq!(walk(&subject(JudgeWith::Codex, "gpt-6-luna"), &known), refused("Codex can't run it: no `codex` on PATH"));
    }
}
