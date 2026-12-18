//! The judge as a form holds it: what its verdicts go through, and the model each engine judges with. Settings
//! and the Run sheet both show one, with the line that says what it comes to on this machine now.
//!
//! The setting and its defaults are `mirage_eval::judges`' ([`JudgeChoice`]); the engine settles the judge
//! when a run or an export starts (`Backend::judge`). A form can't wait on that, so it walks what the app
//! already knows ([`engines::walk`]), and asks a client for its sign-in only once the engines before it can't
//! judge ([`follow`], [`engines::ask`]), as the engine does, so a machine with a key starts no client to say
//! what judges. (Settings also lists each client's models, for that client's picker.)

use mirage_chat::choice::{Choosing, Walked};
use mirage_eval::judges::{JudgeChoice, JudgeEngine, JudgeWith, Judging};
use rune::{El, Tx, text};
use rune_kit::Kit;

use crate::backend::Client;
use crate::state::State;
use crate::ui;
use crate::ui::choice::{self, Choice};
use crate::ui::engines;
use crate::ui::model_picker::{self, ModelChoice, Offer};

/// The judge a form holds.
#[derive(Default)]
pub struct JudgePick {
    pub with: JudgeWith,
    pub api: ModelChoice,
    pub claude_code: ModelChoice,
    pub codex: ModelChoice,
}

impl JudgePick {
    pub fn of(choice: &JudgeChoice) -> JudgePick {
        let model = |engine: JudgeEngine| ModelChoice::new(choice.model(engine));
        JudgePick { with: choice.with, api: model(JudgeEngine::Api), claude_code: model(JudgeEngine::ClaudeCode), codex: model(JudgeEngine::Codex) }
    }

    pub fn model(&self, engine: JudgeEngine) -> &ModelChoice {
        match engine {
            JudgeEngine::Api => &self.api,
            JudgeEngine::ClaudeCode => &self.claude_code,
            JudgeEngine::Codex => &self.codex,
        }
    }

    pub fn model_mut(&mut self, engine: JudgeEngine) -> &mut ModelChoice {
        match engine {
            JudgeEngine::Api => &mut self.api,
            JudgeEngine::ClaudeCode => &mut self.claude_code,
            JudgeEngine::Codex => &mut self.codex,
        }
    }

    /// The choice the form says. An engine whose model is left blank judges with its default.
    pub fn choice(&self) -> JudgeChoice {
        let named = |engine: JudgeEngine| Some(self.model(engine).slug().trim()).filter(|m| !m.is_empty()).unwrap_or(engine.default_model()).to_owned();
        JudgeChoice { with: self.with, api: named(JudgeEngine::Api), claude_code: named(JudgeEngine::ClaudeCode), codex: named(JudgeEngine::Codex) }
    }

    /// The slugs being typed, for the note under a form's pickers.
    pub fn typing(&self) -> impl Iterator<Item = &str> {
        JudgeEngine::ALL.into_iter().filter_map(|engine| self.model(engine).custom.as_ref().map(|edit| edit.text.as_str()))
    }
}

/// "Judge with", as a segmented control offers it.
impl Choice for JudgeWith {
    const ALL: &'static [JudgeWith] = &JudgeWith::ALL;

    fn label(self) -> &'static str {
        JudgeWith::label(self)
    }
}

/// Whose models an engine's judge is picked from: every API's for the API, a client's own for a client.
pub fn offer(engine: JudgeEngine) -> Offer {
    Client::of(engine).map_or(Offer::Apis, Offer::Client)
}

/// What `choice` comes to on what the app knows now ([`engines::walk`]).
pub fn walk(s: &State, choice: &JudgeChoice) -> Walked {
    engines::walk(s, &Choosing::Judge(choice))
}

/// How often a form with nothing to judge with asks its clients again, in ticks.
const ASK_AGAIN_TICKS: u64 = 10;

/// Follows `choice` on a tick, while a form that shows a judge is open: it asks the client the choice is
/// waiting on, so each answer moves on to the next client it turns on, and while nothing can judge it asks
/// again now and then ([`engines::ask`]), since the fix is a sign-in made in a terminal, where the app hears
/// nothing.
pub fn follow(s: &mut State, choice: &JudgeChoice) {
    match walk(s, choice) {
        Walked::Waiting(client) if !s.clients.checking(client) => crate::clients::ask_sign_in(s, client),
        Walked::Refused(_) if s.tick.is_multiple_of(ASK_AGAIN_TICKS) => engines::ask(s, &Choosing::Judge(choice)),
        _ => {}
    }
}

/// How a judge reads in a line: its model alone on the API, `<model> via <client>` through a client.
fn named(judging: &Judging) -> String {
    match judging.engine {
        JudgeEngine::Api => format!("{} on the API", judging.model),
        _ => judging.label(),
    }
}

/// The line under a judge: what it comes to now, and whether that is a problem to act on. With `verdicts`, the
/// number a run would ask for, it says how many and on whose sign-in or key they run.
pub fn line(s: &State, choice: &JudgeChoice, verdicts: Option<usize>) -> (String, bool) {
    match walk(s, choice) {
        Walked::Waiting(client) => (format!("Asking {} whether it is signed in…", client.label()), false),
        Walked::Refused(why) => (format!("{}.", ui::sentence(&why)), true),
        Walked::Chosen { engine, model } => {
            let judging = Judging { engine, model };
            let Some(n) = verdicts else { return (format!("Judges with {}", named(&judging)), false) };
            let count = format!("{n} verdict{}", if n == 1 { "" } else { "s" });
            let line = match Client::of(judging.engine) {
                None => format!("{count} by {}", named(&judging)),
                Some(client) => match s.clients.signed_in_with(client) {
                    Some(with) => format!("{count} by {}, one run of it each, on {with}", named(&judging)),
                    None => format!("{count} by {}, one run of it each, on its own sign-in", named(&judging)),
                },
            };
            (line, false)
        }
    }
}

/// The line as a form shows it.
pub fn line_el(s: &State, k: &Kit, choice: &JudgeChoice, verdicts: Option<usize>, key: &str) -> El {
    let (line, problem) = line(s, choice, verdicts);
    if problem { text(line).font(k.ty.text_small).color(k.c.text_base).wrap() } else { ui::faint(k, line).wrap() }.key(key.to_owned())
}

/// The "Judge with" control over `pick`, keyed `key`: picking sets the form's choice and runs `changed`.
pub fn with_control<L>(k: &Kit, pick: &JudgePick, key: &str, lens: L, changed: fn(&mut State)) -> El
where
    L: for<'a> Fn(&'a mut State) -> &'a mut JudgePick + Clone + 'static,
{
    choice::segmented(pick.with)
        .label("Judge with")
        .width(None)
        .on_pick(move |s: &mut State, i, _: &mut Tx| {
            lens(s).with = JudgeWith::at(i);
            changed(s);
        })
        .build(k)
        .key(key.to_owned())
}

/// The engine whose model a compact form shows a picker for: the one named, or under Automatic the one that
/// would judge now (the API's while nothing can, since a key is what Automatic looks for first).
pub fn shown_engine(s: &State, choice: &JudgeChoice) -> JudgeEngine {
    choice.with.engine().unwrap_or_else(|| match walk(s, choice) {
        Walked::Chosen { engine, .. } => engine,
        Walked::Waiting(client) => client.engine(),
        Walked::Refused(_) => JudgeEngine::Api,
    })
}

/// The picker for `engine`'s judge model in `pick`, keyed `key`.
#[allow(clippy::too_many_arguments)]
pub fn model<L>(s: &State, k: &Kit, layer: &mut Vec<El>, key: &str, pick: &JudgePick, engine: JudgeEngine, lens: L, changed: fn(&mut State), submit: fn(&mut State)) -> El
where
    L: for<'a> Fn(&'a mut State) -> &'a mut JudgePick + Clone + 'static,
{
    let label = match engine {
        JudgeEngine::Api => "Judge model".to_owned(),
        client => format!("Judge model through {}", client.label()),
    };
    model_picker::picker(s, k, layer, key, &label, pick.model(engine), offer(engine), move |s| Some(lens(s).model_mut(engine)), changed, submit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{NoList, ProviderModels, SignIn, SignInAnswer};
    use crate::clients::Answer;
    use mirage_model::Provider;

    fn said(s: &mut State, client: Client, status: Result<SignIn, String>) {
        s.clients.answer(client, Answer::SignIn(SignInAnswer::as_said(status)));
    }

    fn signed_in(s: &mut State, client: Client, with: &str) {
        said(s, client, Ok(SignIn::In { with: Some(with.to_owned()) }));
    }

    /// A state whose Anthropic models can't be called (no key) and whose OpenAI ones can.
    fn no_claude_key() -> State {
        let mut s = State::new(None);
        let none = ProviderModels {
            provider: Provider::Anthropic,
            source: String::new(),
            list: Err(NoList::NoCredentials("no Anthropic credentials: save an Anthropic API key in Settings › Accounts".into())),
        };
        let gpt = ProviderModels { provider: Provider::OpenAi, source: "your OpenAI API key".into(), list: Err(NoList::NotListed) };
        s.models.list = Some(Ok(vec![none, gpt]));
        s
    }

    /// The form's line follows the order the engine picks in: the API while its provider has credentials, then
    /// each client by what it said of its sign-in, waiting on one that hasn't said.
    #[test]
    fn a_form_says_what_its_judge_comes_to_now() {
        let automatic = JudgeChoice::default();
        let keyed = State::new(None);
        assert_eq!(line(&keyed, &automatic, None), ("Judges with sonnet-5-5 on the API".to_owned(), false));
        assert_eq!(line(&keyed, &automatic, Some(8)), ("8 verdicts by sonnet-5-5 on the API".to_owned(), false));

        let mut s = no_claude_key();
        assert_eq!(walk(&s, &automatic), Walked::Waiting(Client::ClaudeCode));
        assert_eq!(line(&s, &automatic, None), ("Asking Claude Code whether it is signed in…".to_owned(), false));
        signed_in(&mut s, Client::ClaudeCode, "a Claude Max subscription");
        assert_eq!(line(&s, &automatic, None), ("Judges with sonnet-5-5 via Claude Code".to_owned(), false));
        assert_eq!(line(&s, &automatic, Some(1)), ("1 verdict by sonnet-5-5 via Claude Code, one run of it each, on a Claude Max subscription".to_owned(), false));
        assert_eq!(shown_engine(&s, &automatic), JudgeEngine::ClaudeCode);

        // Signed out: on to Codex, which hasn't said; then it has.
        said(&mut s, Client::ClaudeCode, Ok(SignIn::Out));
        assert_eq!(walk(&s, &automatic), Walked::Waiting(Client::Codex));
        said(&mut s, Client::Codex, Ok(SignIn::In { with: None }));
        assert_eq!(line(&s, &automatic, Some(4)), ("4 verdicts by gpt-6.1-terra via Codex, one run of it each, on its own sign-in".to_owned(), false));
        said(&mut s, Client::Codex, Err("no `codex` on PATH".into()));
        let (nothing, problem) = line(&s, &automatic, None);
        assert!(problem && nothing.starts_with("Nothing can judge: sonnet-5-5 can't be called: no Anthropic credentials"), "{nothing}");
        assert!(nothing.ends_with("Claude Code isn't signed in: run `claude auth login` in a terminal; Codex can't judge: no `codex` on PATH."), "{nothing}");
        assert_eq!(shown_engine(&s, &automatic), JudgeEngine::Api);

        // An engine named is the only one read.
        let api = JudgeChoice { with: JudgeWith::Api, api: "gpt-6-luna".into(), ..JudgeChoice::default() };
        assert_eq!(line(&s, &api, None), ("Judges with gpt-6-luna on the API".to_owned(), false));
        let codex = JudgeChoice { with: JudgeWith::Codex, ..JudgeChoice::default() };
        assert_eq!(line(&s, &codex, None), ("Codex can't judge: no `codex` on PATH.".to_owned(), true));

        // Signed in, but where a verdict would read this machine's own instructions: the form says what Start
        // would, though Accounts shows the sign-in.
        let why = "it would read the AGENTS.md in your Codex home";
        let refused = SignInAnswer { said: Ok(SignIn::In { with: Some("ChatGPT".into()) }), usable: Err(why.into()) };
        s.clients.answer(Client::Codex, Answer::SignIn(refused));
        assert!(s.clients.signed_in(Client::Codex));
        assert_eq!(line(&s, &codex, None), (format!("Codex can't judge: {why}."), true));
    }

    /// A form's choice is what it holds, with an engine's default for a model left blank.
    #[test]
    fn a_pick_is_the_choice_it_holds() {
        let choice = JudgeChoice { with: JudgeWith::Codex, api: "opus-5-5".into(), claude_code: "haiku-5-5".into(), codex: "gpt-6-luna".into() };
        let mut pick = JudgePick::of(&choice);
        assert_eq!(pick.choice(), choice);
        pick.codex = ModelChoice::new(" ");
        assert_eq!(pick.choice().codex, "gpt-6.1-terra");
        assert_eq!(JudgeWith::ALL.map(<JudgeWith as Choice>::label), ["Automatic", "API", "Claude Code", "Codex"]);
        assert_eq!([JudgeEngine::Api, JudgeEngine::ClaudeCode, JudgeEngine::Codex].map(offer), [Offer::Apis, Offer::CLAUDE_CODE, Offer::CODEX]);
    }
}
