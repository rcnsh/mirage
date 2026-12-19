//! The judge as a form holds it. A form can't wait for the engine to settle the judge at Start, so
//! it walks what the app already knows ([`engines::walk`]) and asks a client for its sign-in only once
//! the engines before it can't judge, as the engine does.

use mirage_chat::choice::{Choosing, Walked};
use mirage_eval::judges::{JudgeChoice, JudgeEngine, JudgeWith, Judging};
use mirage_model::Api;
use rune::{El, col, row, text};
use rune_kit::{Kit, MenuState};

use crate::backend::Client;
use crate::state::State;
use crate::theme::space;
use crate::ui;
use crate::ui::engines;
use crate::ui::model_picker::{self, ModelChoice};
use crate::ui::route_pick::{self, Route};

#[derive(Default)]
pub struct JudgePick {
    pub with: JudgeWith,
    pub api: ModelChoice,
    pub claude_code: ModelChoice,
    pub codex: ModelChoice,
    /// The API an endpoint judge is spoken to in, where it serves more than one.
    pub speak: Option<Api>,
    /// The API route picked while its model is still to be typed, since a blank slug names no route.
    pub picked: Option<Route>,
    pub menu: MenuState,
}

impl JudgePick {
    pub fn engine(&self) -> JudgeEngine {
        self.with.engine().unwrap_or(JudgeEngine::Api)
    }

    /// As Settings saved it.
    pub fn saved(evals: &crate::settings::EvalSettings) -> JudgePick {
        JudgePick { speak: evals.judge_api, ..JudgePick::of(&evals.judge_choice()) }
    }

    /// The API to save with the judge: one is picked only for an endpoint.
    pub fn saved_api(&self) -> Option<Api> {
        self.speak.filter(|_| matches!(self.route(), Route::Endpoint(_)))
    }

    pub fn route(&self) -> Route {
        let slug = self.model(self.engine()).slug();
        match &self.picked {
            Some(route) if self.engine() == JudgeEngine::Api && slug.trim().is_empty() => route.clone(),
            _ => Route::of(self.engine(), slug),
        }
    }

    pub fn of(choice: &JudgeChoice) -> JudgePick {
        let model = |engine: JudgeEngine| ModelChoice::new(choice.model(engine));
        JudgePick {
            with: choice.with.engine().unwrap_or(JudgeEngine::Api).into(),
            api: model(JudgeEngine::Api),
            claude_code: model(JudgeEngine::ClaudeCode),
            codex: model(JudgeEngine::Codex),
            ..JudgePick::default()
        }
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

    /// An engine whose model is left blank judges with its default.
    pub fn choice(&self) -> JudgeChoice {
        let named = |engine: JudgeEngine| Some(self.model(engine).slug().trim()).filter(|m| !m.is_empty()).unwrap_or(engine.default_model()).to_owned();
        JudgeChoice { with: self.engine().into(), api: named(JudgeEngine::Api), claude_code: named(JudgeEngine::ClaudeCode), codex: named(JudgeEngine::Codex) }
    }
}

pub fn walk(s: &State, choice: &JudgeChoice) -> Walked {
    engines::walk(s, &Choosing::Judge(choice))
}

const ASK_AGAIN_TICKS: u64 = 10;

/// While nothing can judge it asks again now and then, since the fix is a sign-in made in a
/// terminal, where the app hears nothing.
pub fn follow(s: &mut State, choice: &JudgeChoice) {
    match walk(s, choice) {
        Walked::Waiting(client) if !s.clients.checking(client) => crate::clients::ask_sign_in(s, client),
        Walked::Refused(_) if s.tick.is_multiple_of(ASK_AGAIN_TICKS) => engines::ask(s, &Choosing::Judge(choice)),
        _ => {}
    }
}

fn named(judging: &Judging) -> String {
    match judging.engine {
        JudgeEngine::Api => format!("{} on the API", judging.model),
        _ => judging.label(),
    }
}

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

pub fn line_el(s: &State, k: &Kit, choice: &JudgeChoice, verdicts: Option<usize>, key: &str) -> El {
    let (line, problem) = line(s, choice, verdicts);
    if problem { text(line).font(k.ty.text_small).color(k.c.text_base).wrap() } else { ui::faint(k, line).wrap() }.key(key.to_owned())
}

/// The API spoken to the judge's endpoint, where it serves more than one and one was picked.
pub fn speaking(s: &State, pick: &JudgePick) -> Option<Api> {
    let Route::Endpoint(host) = pick.route() else { return None };
    pick.speak.filter(|api| route_pick::apis(s, &host).contains(api))
}

/// The judge's route, then its model from that route's list; `speak` adds the endpoint API toggle.
#[allow(clippy::too_many_arguments)]
pub fn route_field<L>(s: &State, k: &Kit, layer: &mut Vec<El>, key: &str, pick: &JudgePick, lens: L, changed: fn(&mut State), submit: fn(&mut State), speak: bool) -> El
where
    L: for<'a> Fn(&'a mut State) -> &'a mut JudgePick + Clone + 'static,
{
    let route = pick.route();
    let engine = route.engine();
    let (on_menu, on_pick) = (lens.clone(), lens.clone());
    let menu = route_pick::menu(
        s,
        k,
        layer,
        &format!("{key}-route"),
        &route,
        &pick.menu,
        move |s: &mut State| &mut on_menu(s).menu,
        move |s: &mut State, route: Route| {
            let mut api = on_pick(s).api.clone();
            if route.engine() == JudgeEngine::Api && Route::of(JudgeEngine::Api, api.slug()) != route {
                api.custom = None;
                model_picker::fit(s.lists(), &route.offer(), &mut api);
                // A route with no list to fit onto leaves a slug to type, never a model it doesn't run.
                if Route::of(JudgeEngine::Api, api.slug()) != route {
                    api = ModelChoice { custom: Some(rune::TextEdit::new("")), ..ModelChoice::default() };
                }
            }
            let p = on_pick(s);
            (p.with, p.speak, p.api, p.picked) = (route.engine().into(), None, api, Some(route));
            changed(s);
        },
    );
    let on_model = lens.clone();
    let picker = model_picker::picker(s, k, layer, key, "Judge model", pick.model(engine), &route.offer(), move |s| Some(on_model(s).model_mut(engine)), changed, submit);
    let mut field =
        col().w_full().gap(space::S).child(row().w_full().gap(space::S).items_center().child(col().w(150.0).shrink().min_w(0.0).child(menu)).child(col().grow(1.0).shrink().w(0.0).child(picker)));
    if let Some(typed) = &pick.model(engine).custom {
        field = field.child(model_picker::note(s, k, &route.offer(), &[typed.text.as_str()]));
    }
    if speak {
        let on_api = lens.clone();
        if let Some(control) = route_pick::api_control(s, k, format!("{key}-api"), &route, pick.speak, move |s: &mut State, api| {
            on_api(s).speak = Some(api);
            changed(s);
        }) {
            field = field.child(control);
        }
    }
    field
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

    fn no_claude_key() -> State {
        let mut s = State::new(None);
        let none = ProviderModels {
            provider: Provider::Anthropic,
            source: String::new(),
            endpoint: None,
            list: Err(NoList::NoCredentials("no Anthropic credentials: save an Anthropic API key in Settings › Accounts".into())),
        };
        let gpt = ProviderModels { provider: Provider::OpenAi, source: "your OpenAI API key".into(), endpoint: None, list: Err(NoList::NotListed) };
        s.models.list = Some(Ok(vec![none, gpt]));
        s
    }

    #[test]
    fn a_form_says_what_its_judge_comes_to_now() {
        let automatic = JudgeChoice { with: JudgeWith::Automatic, ..JudgeChoice::default() };
        let keyed = State::new(None);
        assert_eq!(line(&keyed, &automatic, None), ("Judges with sonnet-5-5 on the API".to_owned(), false));
        assert_eq!(line(&keyed, &automatic, Some(8)), ("8 verdicts by sonnet-5-5 on the API".to_owned(), false));

        let mut s = no_claude_key();
        assert_eq!(walk(&s, &automatic), Walked::Waiting(Client::ClaudeCode));
        assert_eq!(line(&s, &automatic, None), ("Asking Claude Code whether it is signed in…".to_owned(), false));
        signed_in(&mut s, Client::ClaudeCode, "a Claude Max subscription");
        assert_eq!(line(&s, &automatic, None), ("Judges with sonnet-5-5 via Claude Code".to_owned(), false));
        assert_eq!(line(&s, &automatic, Some(1)), ("1 verdict by sonnet-5-5 via Claude Code, one run of it each, on a Claude Max subscription".to_owned(), false));

        said(&mut s, Client::ClaudeCode, Ok(SignIn::Out));
        assert_eq!(walk(&s, &automatic), Walked::Waiting(Client::Codex));
        said(&mut s, Client::Codex, Ok(SignIn::In { with: None }));
        assert_eq!(line(&s, &automatic, Some(4)), ("4 verdicts by gpt-6.1-terra via Codex, one run of it each, on its own sign-in".to_owned(), false));
        said(&mut s, Client::Codex, Err("no `codex` on PATH".into()));
        let (nothing, problem) = line(&s, &automatic, None);
        assert!(problem && nothing.starts_with("Nothing can judge: sonnet-5-5 can't be called: no Anthropic credentials"), "{nothing}");
        assert!(nothing.ends_with("Claude Code isn't signed in: run `claude auth login` in a terminal; Codex can't judge: no `codex` on PATH."), "{nothing}");

        let api = JudgeChoice { with: JudgeWith::Api, api: "gpt-6-luna".into(), ..JudgeChoice::default() };
        assert_eq!(line(&s, &api, None), ("Judges with gpt-6-luna on the API".to_owned(), false));
        let codex = JudgeChoice { with: JudgeWith::Codex, ..JudgeChoice::default() };
        assert_eq!(line(&s, &codex, None), ("Codex can't judge: no `codex` on PATH.".to_owned(), true));

        let why = "it would read the AGENTS.md in your Codex home";
        let refused = SignInAnswer { said: Ok(SignIn::In { with: Some("ChatGPT".into()) }), usable: Err(why.into()) };
        s.clients.answer(Client::Codex, Answer::SignIn(refused));
        assert!(s.clients.signed_in(Client::Codex));
        assert_eq!(line(&s, &codex, None), (format!("Codex can't judge: {why}."), true));
    }

    #[test]
    fn a_pick_is_the_choice_it_holds() {
        let choice = JudgeChoice { with: JudgeWith::Codex, api: "opus-5-5".into(), claude_code: "haiku-5-5".into(), codex: "gpt-6-luna".into() };
        let mut pick = JudgePick::of(&choice);
        assert_eq!(pick.choice(), choice);
        pick.codex = ModelChoice::new(" ");
        assert_eq!(pick.choice().codex, "gpt-6.1-terra");
    }
}
