//! What the app knows of each client (`mirage_chat::Client`): the models it offers and what it said
//! of its sign-in. Every screen asks this module; none reaches into another's state for it.
//!
//! Asking runs the client's program, which one that hangs holds for its whole wait, so each is asked
//! one asking at a time: asked while it is being asked, it is asked once more when that answer lands,
//! since that answer may predate the reason for asking (the login shell's environment arriving, a
//! sign-in made in a terminal). What it said before stands until it answers again.
//!
//! A sign-in is kept as the client said it (Accounts) and as `Client::usable` reads it (the engine
//! walk), so the Run sheet and the judge picker say what Start would. This module calls no screen:
//! an answer lands through [`State::landed`].

use crate::backend::{Client, NoList, ProviderModels, SignIn, SignInAnswer};
use crate::state::{Landed, State};

#[derive(Debug)]
struct Asking<T> {
    answer: Option<T>,
    asking: bool,
    again: bool,
}

impl<T> Default for Asking<T> {
    fn default() -> Self {
        Asking { answer: None, asking: false, again: false }
    }
}

impl<T> Asking<T> {
    fn start(&mut self) -> bool {
        if self.asking {
            self.again = true;
            return false;
        }
        self.asking = true;
        true
    }

    fn land(&mut self, answer: T) -> bool {
        self.answer = Some(answer);
        self.asking = false;
        std::mem::take(&mut self.again)
    }
}

#[derive(Debug, Default)]
struct Heard {
    models: Asking<ProviderModels>,
    sign_in: Asking<SignInAnswer>,
}

#[derive(Clone, Debug)]
pub enum Answer {
    Models(ProviderModels),
    SignIn(SignInAnswer),
}

#[derive(Debug, Default)]
pub struct Clients {
    each: [Heard; Client::ALL.len()],
}

impl Clients {
    fn of(&self, client: Client) -> &Heard {
        &self.each[index(client)]
    }

    fn of_mut(&mut self, client: Client) -> &mut Heard {
        &mut self.each[index(client)]
    }

    pub fn models(&self, client: Client) -> Option<&ProviderModels> {
        self.of(client).models.answer.as_ref()
    }

    pub fn listing(&self, client: Client) -> bool {
        self.of(client).models.asking
    }

    pub fn listed_nothing(&self, client: Client) -> bool {
        self.models(client).is_some_and(|p| p.list.is_err())
    }

    /// `Err` is why it couldn't say (not installed, too old to be asked).
    pub fn said(&self, client: Client) -> Option<&Result<SignIn, String>> {
        self.of(client).sign_in.answer.as_ref().map(|a| &a.said)
    }

    pub fn usable(&self, client: Client) -> Option<&Result<SignIn, String>> {
        self.of(client).sign_in.answer.as_ref().map(|a| &a.usable)
    }

    pub fn checking(&self, client: Client) -> bool {
        self.of(client).sign_in.asking
    }

    pub fn signed_in(&self, client: Client) -> bool {
        matches!(self.said(client), Some(Ok(SignIn::In { .. })))
    }

    pub fn signed_out(&self, client: Client) -> bool {
        matches!(self.said(client), Some(Ok(SignIn::Out)))
    }

    pub fn signed_in_with(&self, client: Client) -> Option<&str> {
        match self.usable(client) {
            Some(Ok(SignIn::In { with: Some(with) })) => Some(with.as_str()),
            _ => None,
        }
    }

    /// For scenes and tests, which have no engine to ask. It tells nobody.
    pub fn answer(&mut self, client: Client, answer: Answer) {
        self.land(client, answer);
    }

    fn land(&mut self, client: Client, answer: Answer) -> bool {
        let heard = self.of_mut(client);
        match answer {
            Answer::Models(models) => heard.models.land(models),
            Answer::SignIn(sign_in) => heard.sign_in.land(sign_in),
        }
    }
}

fn index(client: Client) -> usize {
    Client::ALL.iter().position(|c| *c == client).unwrap_or_default()
}

pub fn ask_models(s: &mut State, client: Client) {
    if s.bridge.is_none() || !s.clients.of_mut(client).models.start() {
        return;
    }
    s.net(
        move |b| b.client_models(client),
        move |s, _, r| {
            let landed = r.unwrap_or_else(|e| ProviderModels::of(client, Err(NoList::Failed(e))));
            answered(s, client, Answer::Models(landed));
        },
    );
}

pub fn ask_sign_in(s: &mut State, client: Client) {
    if s.bridge.is_none() || !s.clients.of_mut(client).sign_in.start() {
        return;
    }
    s.net(
        move |b| b.client_sign_in(client),
        move |s, _, r| {
            let landed = r.unwrap_or_else(|e| SignInAnswer::as_said(Err(e)));
            answered(s, client, Answer::SignIn(landed));
        },
    );
}

pub fn ask_sign_ins(s: &mut State) {
    for client in Client::ALL {
        ask_sign_in(s, client);
    }
}

fn answered(s: &mut State, client: Client, answer: Answer) {
    let (landed, ask): (Landed, fn(&mut State, Client)) = match answer {
        Answer::Models(_) => (Landed::ClientModels(client), ask_models),
        Answer::SignIn(_) => (Landed::SignIn(client), ask_sign_in),
    };
    let again = s.clients.land(client, answer);
    s.landed(landed);
    if again {
        ask(s, client);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_asked_while_asked_is_asked_once_more() {
        let mut asking = Asking::<u8>::default();
        assert!(asking.start());
        assert!(!asking.start() && !asking.start());
        assert!(asking.land(1), "asked again meanwhile");
        assert!(asking.start());
        assert!(!asking.land(2), "not asked meanwhile");
        assert_eq!(asking.answer, Some(2));
    }

    #[test]
    fn a_sign_in_is_what_it_said_and_what_a_run_reads() {
        let mut clients = Clients::default();
        assert!(clients.said(Client::Codex).is_none() && !clients.signed_in(Client::Codex) && !clients.signed_out(Client::Codex));
        let refused = SignInAnswer { said: Ok(SignIn::In { with: Some("ChatGPT".into()) }), usable: Err("it would read this machine's AGENTS.md".into()) };
        clients.answer(Client::Codex, Answer::SignIn(refused));
        assert!(clients.signed_in(Client::Codex) && !clients.signed_out(Client::Codex));
        assert_eq!(clients.signed_in_with(Client::Codex), None, "no run goes on that sign-in");
        assert!(clients.usable(Client::Codex).is_some_and(Result::is_err));
        clients.answer(Client::ClaudeCode, Answer::SignIn(SignInAnswer::as_said(Ok(SignIn::Out))));
        assert!(clients.signed_out(Client::ClaudeCode) && clients.said(Client::Codex).is_some());
    }
}
