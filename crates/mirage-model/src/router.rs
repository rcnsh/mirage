//! One [`Model`] over a client per provider: each request goes to the client of the provider its model belongs
//! to ([`Request::provider`]), so a run, a chat and a judge can name any model mirage calls and hold one model.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;

use crate::error::Error;
use crate::names::{Provider, resolve};
use crate::provenance::ModelProvenance;
use crate::tool_loop::Model;
use crate::types::{Request, Response};

/// Makes a provider's client, or says why there is none (which key or variable is missing).
type Make = Box<dyn Fn() -> Result<Arc<dyn Model>, String> + Send + Sync>;

#[derive(Clone)]
enum Slot {
    Ready(Arc<dyn Model>),
    Lazy(Arc<Lazy>),
}

/// A client made the first time it is asked for, and the same one (or the same reason there is none) ever after.
struct Lazy {
    made: OnceLock<Result<Arc<dyn Model>, String>>,
    make: Make,
}

#[derive(Clone, Default)]
pub struct Router {
    clients: HashMap<Provider, Slot>,
}

impl Router {
    /// A router with no clients: every call fails until one is given.
    pub fn new() -> Router {
        Router::default()
    }

    /// Sends `provider`'s models to `model`.
    pub fn with(mut self, provider: Provider, model: Arc<dyn Model>) -> Router {
        self.clients.insert(provider, Slot::Ready(model));
        self
    }

    /// Sends `provider`'s models to the client `make` gives, asked the first time one is needed: a command that
    /// names only Claude models never reads OpenAI's key, and the reverse. `make`'s error says why there is no
    /// client (which key or variable is missing), and is what a call for that provider fails with. The client
    /// made is kept, so it must be one whose calls go to one place.
    pub fn lazy(mut self, provider: Provider, make: impl Fn() -> Result<Arc<dyn Model>, String> + Send + Sync + 'static) -> Router {
        self.clients.insert(provider, Slot::Lazy(Arc::new(Lazy { made: OnceLock::new(), make: Box::new(make) })));
        self
    }

    /// `provider`'s client, made now if it wasn't yet, or why there is none.
    pub fn client(&self, provider: Provider) -> Result<Arc<dyn Model>, String> {
        match self.clients.get(&provider) {
            Some(Slot::Ready(model)) => Ok(model.clone()),
            Some(Slot::Lazy(lazy)) => lazy.made.get_or_init(|| (lazy.make)()).clone(),
            None => Err(provider.no_credentials().to_owned()),
        }
    }

    /// Why `model` (a name in any form [`crate::names`] takes) can't be called: its provider is one mirage has
    /// no client for, or this router has none for it. For refusing a run before it starts.
    pub fn check(&self, model: &str) -> Result<(), String> {
        let (provider, _) = resolve(model).map_err(|e| e.to_string())?;
        self.client(provider).map(|_| ())
    }
}

#[async_trait]
impl Model for Router {
    async fn generate(&self, request: &Request) -> Result<Response, Error> {
        self.client(request.provider).map_err(Error::Config)?.generate(request).await
    }

    /// This router with every client it holds pinned. A lazy client not made yet stays shared: whichever is made
    /// first is the one both use.
    fn pinned(&self) -> Option<Arc<dyn Model>> {
        let pin = |model: &Arc<dyn Model>| model.pinned().unwrap_or_else(|| model.clone());
        let clients = self
            .clients
            .iter()
            .map(|(provider, slot)| {
                let pinned = match slot {
                    Slot::Ready(model) => Slot::Ready(pin(model)),
                    Slot::Lazy(lazy) => match lazy.made.get() {
                        Some(Ok(model)) => Slot::Ready(pin(model)),
                        _ => slot.clone(),
                    },
                };
                (*provider, pinned)
            })
            .collect();
        Some(Arc::new(Router { clients }))
    }

    /// Where the client `model` goes to sends its calls; unknown for a model no client here takes.
    fn provenance_for(&self, model: &str) -> ModelProvenance {
        let client = resolve(model).ok().and_then(|(provider, _)| self.client(provider).ok());
        client.map_or_else(ModelProvenance::unknown, |client| client.provenance_for(model))
    }
}
