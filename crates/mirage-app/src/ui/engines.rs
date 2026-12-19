//! Which engine runs a model or judges, as far as the app knows now: `mirage_chat::choice`'s walk,
//! read from the app's caches, since a form can't wait on the engine's asking. Where it turns on a
//! client that hasn't said, it waits on it ([`Walked::Waiting`]).

use mirage_chat::choice::{self, Choosing, Known, Walked};

use crate::backend::{Client, SignIn};
use crate::state::State;

/// What the app knows of each engine: the one place the walk reads the app's caches.
struct Cached<'a>(&'a State);

impl Known for Cached<'_> {
    fn api(&self, model: &str) -> Result<(), String> {
        self.0.models.callable(model)
    }

    fn sign_in(&self, client: Client) -> Option<Result<SignIn, String>> {
        self.0.clients.usable(client).cloned()
    }
}

pub fn walk(s: &State, choosing: &Choosing) -> Walked {
    choice::walk(choosing, &Cached(s))
}

/// What a client said a while ago doesn't stand in for what it would say now: a sign-in is made in
/// a terminal, where the app hears nothing of it.
pub fn ask(s: &mut State, choosing: &Choosing) {
    for client in choice::turns_on(choosing, &Cached(s)) {
        crate::clients::ask_sign_in(s, client);
    }
}
