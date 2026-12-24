//! The judge as a form holds it. A form can't wait for the engine to settle the judge at Start, so
//! it walks what the app already knows ([`engines::walk`]) and asks a client for its sign-in only once
//! the engines before it can't judge, as the engine does.

use mirage_chat::choice::{Choosing, Walked};
use mirage_eval::Routed;
use mirage_eval::judges::{JudgeChoice, JudgeEngine, JudgeWith, Judging};
use mirage_model::{Api, Reasoning};
use rune::{El, col, row};
use rune_kit::Kit;

use crate::backend::Client;
use crate::state::State;
use crate::theme::space;
use crate::ui;
use crate::ui::engines;
use crate::ui::model_picker::{self, ModelChoice};
use crate::ui::route_pick::RouteRow;
use crate::ui::route_pick::{self, Route};

/// The judge's model for each engine, as Settings keeps one per engine for Automatic to walk. The API's
/// is a [`RouteRow`]: a provider's API or an endpoint, and the API an endpoint is spoken to in.
pub struct JudgePick {
    pub with: JudgeWith,
    pub api: RouteRow,
    pub claude_code: ModelChoice,
    pub codex: ModelChoice,
}

impl Default for JudgePick {
    fn default() -> Self {
        JudgePick::of(&JudgeChoice::default())
    }
}

impl JudgePick {
    pub fn engine(&self) -> JudgeEngine {
        self.with.engine().unwrap_or(JudgeEngine::Api)
    }

    /// As Settings saved it.
    pub fn saved(evals: &crate::settings::EvalSettings) -> JudgePick {
        let mut pick = JudgePick::of(&evals.judge_choice());
        pick.api.api = evals.judge_api;
        pick
    }

    /// The API to save with the judge: one is picked only for an endpoint, and only while the API judges.
    pub fn saved_api(&self) -> Option<Api> {
        self.api.api.filter(|_| matches!(self.route(), Route::Endpoint(_)))
    }

    pub fn route(&self) -> Route {
        match Client::of(self.engine()) {
            Some(client) => Route::Client(client),
            None => self.api.route(),
        }
    }

    pub fn of(choice: &JudgeChoice) -> JudgePick {
        let model = |engine: JudgeEngine| ModelChoice::new(choice.model(engine));
        JudgePick {
            with: choice.with.engine().unwrap_or(JudgeEngine::Api).into(),
            api: RouteRow::of(&Routed::api(choice.model(JudgeEngine::Api))),
            claude_code: model(JudgeEngine::ClaudeCode),
            codex: model(JudgeEngine::Codex),
        }
    }

    /// Judged by `judge` at `level`, as a run named it; the other engines keep their models.
    pub fn name(&mut self, judge: &Routed, level: Reasoning) {
        self.with = judge.engine.into();
        match judge.engine {
            JudgeEngine::Api => self.api = RouteRow::of(judge),
            engine => *self.model_mut(engine) = ModelChoice::new(judge.model.trim()),
        }
        self.model_mut(judge.engine).reasoning = level;
    }

    pub fn model(&self, engine: JudgeEngine) -> &ModelChoice {
        match engine {
            JudgeEngine::Api => &self.api.model,
            JudgeEngine::ClaudeCode => &self.claude_code,
            JudgeEngine::Codex => &self.codex,
        }
    }

    pub fn model_mut(&mut self, engine: JudgeEngine) -> &mut ModelChoice {
        match engine {
            JudgeEngine::Api => &mut self.api.model,
            JudgeEngine::ClaudeCode => &mut self.claude_code,
            JudgeEngine::Codex => &mut self.codex,
        }
    }

    /// An engine whose model is left blank judges with its default.
    pub fn choice(&self) -> JudgeChoice {
        let named = |engine: JudgeEngine| Some(self.model(engine).slug().trim()).filter(|m| !m.is_empty()).unwrap_or(engine.default_model()).to_owned();
        JudgeChoice { with: self.engine().into(), api: named(JudgeEngine::Api), claude_code: named(JudgeEngine::ClaudeCode), codex: named(JudgeEngine::Codex) }
    }

    /// The judge's levels on the route it judges on: an endpoint's, whose id names its maker's model, as a run's
    /// probe merges them ([`crate::ui::reasoning::subject_levels`]).
    pub fn levels(&self, s: &State) -> Option<mirage_model::Levels> {
        let engine = self.engine();
        crate::ui::reasoning::subject_levels(s, &Routed { model: self.choice().model(engine).to_owned(), engine, api: self.speaking(s) })
    }

    /// The API spoken to the judge's endpoint, where it is one that serves the API picked.
    pub fn speaking(&self, s: &State) -> Option<Api> {
        self.api.speaking(s).filter(|_| self.engine() == JudgeEngine::Api)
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

/// What the judge comes to, in faint words under its row; a judge nothing can reach is a warning line.
pub fn line_el(s: &State, k: &Kit, choice: &JudgeChoice, verdicts: Option<usize>, key: &str) -> El {
    let (line, problem) = line(s, choice, verdicts);
    if problem { ui::warning(k, &line) } else { ui::faint(k, line).wrap() }.key(key.to_owned())
}

/// The judge's route, then its model from that route's list, then `trailing` (the Run sheet's reasoning level);
/// `speak` adds the endpoint API toggle.
#[allow(clippy::too_many_arguments)]
pub fn route_field<L>(s: &State, k: &Kit, layer: &mut Vec<El>, key: &str, pick: &JudgePick, lens: L, changed: fn(&mut State), submit: fn(&mut State), speak: bool, trailing: Option<El>) -> El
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
        &pick.api.menu,
        move |s: &mut State| &mut on_menu(s).api.menu,
        move |s: &mut State, route: Route| {
            let mut api = on_pick(s).api.clone();
            if route.engine() == JudgeEngine::Api {
                api.switch(s.lists(), route.clone());
            }
            let p = on_pick(s);
            (p.with, p.api) = (route.engine().into(), api);
            changed(s);
        },
    );
    let on_model = lens.clone();
    let picker = model_picker::picker(s, k, layer, key, "Judge model", pick.model(engine), &route.offer(), move |s| Some(on_model(s).model_mut(engine)), changed, submit);
    let mut line = row().w_full().gap(route_pick::GAP).items_center().child(col().w(route_pick::ROUTE_WIDTH).shrink().min_w(0.0).child(menu)).child(col().grow(1.0).shrink().w(0.0).child(picker));
    if let Some(trailing) = trailing {
        line = line.child(trailing);
    }
    let mut field = col().w_full().gap(space::S).child(line);
    if let Some(typed) = &pick.model(engine).custom {
        field = field.child(model_picker::note(s, k, &route.offer(), &[typed.text.as_str()]));
    }
    if speak {
        let on_api = lens.clone();
        if let Some(control) = route_pick::api_control(s, k, format!("{key}-api"), &route, pick.api.api, move |s: &mut State, api| {
            on_api(s).api.api = Some(api);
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
            list: Err(NoList::NoCredentials("no Anthropic credentials: save an Anthropic API key in Settings › Accounts".into())),
        };
        let gpt = ProviderModels { provider: Provider::OpenAi, source: "your OpenAI API key".into(), list: Err(NoList::NotListed) };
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
