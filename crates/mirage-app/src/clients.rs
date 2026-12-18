//! What the app knows of each client a chat can run on and a run or a judge can go through (`mirage_chat::Client`:
//! Claude Code, Codex): the models it offers, and what it said of its sign-in. This is the one place either is
//! kept, asked and read: Settings › Accounts, the Chat screen and its New chat dialog, the model pickers, the
//! judge picker and the Run sheet all ask it, and none reaches into another screen's state for it.
//!
//! A client is asked by the engine (`Backend::client_models`, `Backend::client_sign_in`), each asking a run of
//! the client's program, which one that hangs holds for its whole wait. So each is asked one asking at a time
//! (`Asking`): asked while it is being asked, it is asked once more when that answer lands, since that answer
//! may be from before the reason for asking again (the login shell's environment arriving after the window, a
//! sign-in just made in a terminal). What it said before stands until it answers again.
//!
//! A sign-in is kept two ways ([`SignInAnswer`]): what the client said, which Accounts shows, and what that comes
//! to for a run or a judge on it (`Client::usable`), which the engine walk reads ([`crate::ui::engines`]), so the
//! Run sheet and the judge picker say what Start would.
//!
//! When an answer lands the state is told ([`State::landed`]), and it tells the screens that follow one: this
//! module calls no screen.
//!
//! Who asks, and when, stays with each caller: the Chat screen asks each client for its models and its sign-in
//! as it opens, the New chat dialog the client it is on, Accounts each client as the tab comes into view and on
//! Check again, Settings › Models each client's models for its judge picker, and a form showing a judge only the
//! clients its choice turns on (`engines::ask`).

use crate::backend::{Client, NoList, ProviderModels, SignIn, SignInAnswer};
use crate::state::{Landed, State};

/// One thing asked of a client: its last answer, and whether it is being asked.
#[derive(Debug)]
struct Asking<T> {
    /// `None` until it has answered once.
    answer: Option<T>,
    /// It is being asked now.
    asking: bool,
    /// It was asked again while being asked, so it is asked once more when that answer lands.
    again: bool,
}

impl<T> Default for Asking<T> {
    fn default() -> Self {
        Asking { answer: None, asking: false, again: false }
    }
}

impl<T> Asking<T> {
    /// Whether to start an asking now: not while one is on its way, which is then asked once more when it lands.
    fn start(&mut self) -> bool {
        if self.asking {
            self.again = true;
            return false;
        }
        self.asking = true;
        true
    }

    /// `answer` landed: whether to ask once more.
    fn land(&mut self, answer: T) -> bool {
        self.answer = Some(answer);
        self.asking = false;
        std::mem::take(&mut self.again)
    }
}

/// What the app knows of one client.
#[derive(Debug, Default)]
struct Heard {
    models: Asking<ProviderModels>,
    sign_in: Asking<SignInAnswer>,
}

/// A client's answer, as it lands ([`Clients::answer`]).
#[derive(Clone, Debug)]
pub enum Answer {
    /// The models it offers, or why it listed none.
    Models(ProviderModels),
    /// What it said of its sign-in.
    SignIn(SignInAnswer),
}

/// What the app knows of every client, in [`Client::ALL`]'s order.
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

    /// `client`'s own list of the models it offers, or why it gave none; `None` until it has answered once.
    pub fn models(&self, client: Client) -> Option<&ProviderModels> {
        self.of(client).models.answer.as_ref()
    }

    /// `client` is being asked for its models.
    pub fn listing(&self, client: Client) -> bool {
        self.of(client).models.asking
    }

    /// `client` was asked for its models and listed nothing (it isn't installed, or it failed).
    pub fn listed_nothing(&self, client: Client) -> bool {
        self.models(client).is_some_and(|p| p.list.is_err())
    }

    /// What `client` said of its sign-in, as Accounts shows it; `None` until it has answered once, and `Err` is
    /// why it couldn't say (not installed, too old to be asked).
    pub fn said(&self, client: Client) -> Option<&Result<SignIn, String>> {
        self.of(client).sign_in.answer.as_ref().map(|a| &a.said)
    }

    /// What `client`'s sign-in comes to for a run or a judge on it (`Client::usable`), as the engine reads it at
    /// Start; `None` until it has answered once.
    pub fn usable(&self, client: Client) -> Option<&Result<SignIn, String>> {
        self.of(client).sign_in.answer.as_ref().map(|a| &a.usable)
    }

    /// `client` is being asked whether it is signed in.
    pub fn checking(&self, client: Client) -> bool {
        self.of(client).sign_in.asking
    }

    /// `client` said it is signed in.
    pub fn signed_in(&self, client: Client) -> bool {
        matches!(self.said(client), Some(Ok(SignIn::In { .. })))
    }

    /// `client` said it isn't signed in: a chat on it would fail.
    pub fn signed_out(&self, client: Client) -> bool {
        matches!(self.said(client), Some(Ok(SignIn::Out)))
    }

    /// Whose sign-in a run or a judge on `client` would run on, as it said it ("a Claude Max subscription"),
    /// where it can run one and said.
    pub fn signed_in_with(&self, client: Client) -> Option<&str> {
        match self.usable(client) {
            Some(Ok(SignIn::In { with: Some(with) })) => Some(with.as_str()),
            _ => None,
        }
    }

    /// Takes `answer` as `client`'s, as if it had just answered: for scenes and tests, which have no engine to ask.
    /// It tells nobody; the state's [`landed`](State::landed) is the event a screen follows.
    pub fn answer(&mut self, client: Client, answer: Answer) {
        self.land(client, answer);
    }

    /// `answer` landed for `client`: whether to ask once more.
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

/// Asks `client` for the models it offers, one asking at a time.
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

/// Asks `client` whether it is signed in, one asking at a time.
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

/// Asks every client whether it is signed in.
pub fn ask_sign_ins(s: &mut State) {
    for client in Client::ALL {
        ask_sign_in(s, client);
    }
}

/// `answer` landed for `client`: kept, the state told, and the client asked once more where it was asked again
/// meanwhile.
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

    /// One asking at a time: asked again while asking, it is asked once more when the answer lands, once however
    /// often it was asked meanwhile.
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

    /// Accounts reads what the client said; a run or a judge reads what that comes to.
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
