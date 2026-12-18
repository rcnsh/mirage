//! Which engine runs a model or judges, as far as the app knows now: `mirage_chat::choice`'s walk, the one the
//! engine settles a run and a judge with at Start, read from what the app has cached. A form can't wait on the
//! engine's asking, so it walks what it holds: whether the API can call a model (the model picker's lists) and
//! what each client's last answer on its sign-in comes to for a run or a judge ([`crate::clients`]). Where that turns on a client that hasn't
//! said, the walk waits on it ([`Walked::Waiting`]), and [`ask`] asks the clients a choice turns on, so a
//! machine whose keys can call the model asks nobody.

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

/// Where `choosing` comes to on what the app knows now.
pub fn walk(s: &State, choosing: &Choosing) -> Walked {
    choice::walk(choosing, &Cached(s))
}

/// Asks again the clients `choosing` turns on that haven't said they are signed in ([`choice::turns_on`]): a
/// form calls it as it opens and when its choice changes, so what a client said a while ago doesn't stand in for
/// what it would say now (a sign-in is made in a terminal, where the app hears nothing of it).
pub fn ask(s: &mut State, choosing: &Choosing) {
    for client in choice::turns_on(choosing, &Cached(s)) {
        crate::clients::ask_sign_in(s, client);
    }
}
