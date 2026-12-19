//! One [`Model`] over a client per provider: each request goes to the client of the provider its model belongs
//! to ([`Request::provider`]), and an endpoint's to the client for its host ([`Request::endpoint`]), so a run, a
//! chat and a judge can name any model mirage calls and hold one model.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;

use crate::error::Error;
use crate::names::{Provider, endpoint, resolve};
use crate::provenance::ModelProvenance;
use crate::tool_loop::Model;
use crate::types::{Request, Response};

type Make = Box<dyn Fn() -> Result<Arc<dyn Model>, String> + Send + Sync>;
type Made = Result<Arc<dyn Model>, String>;
type MakeEndpoint = Box<dyn Fn(&str) -> Made + Send + Sync>;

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

/// Each endpoint's client, made the first time its host is asked for, and kept as [`Lazy`] keeps one.
struct Endpoints {
    made: Mutex<HashMap<String, Made>>,
    make: MakeEndpoint,
}

impl Endpoints {
    fn client(&self, host: &str) -> Result<Arc<dyn Model>, String> {
        let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
        made.entry(host.to_owned()).or_insert_with(|| (self.make)(host)).clone()
    }
}

#[derive(Clone, Default)]
pub struct Router {
    clients: HashMap<Provider, Slot>,
    endpoints: Option<Arc<Endpoints>>,
}

impl Router {
    pub fn new() -> Router {
        Router::default()
    }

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

    /// Sends each endpoint's models to the client `make` gives for its host (in lowercase), asked the first time
    /// that host is needed and kept from then on. `make`'s error is what a call to that host fails with.
    pub fn endpoints(mut self, make: impl Fn(&str) -> Result<Arc<dyn Model>, String> + Send + Sync + 'static) -> Router {
        self.endpoints = Some(Arc::new(Endpoints { made: Mutex::default(), make: Box::new(make) }));
        self
    }

    /// The client for the endpoint at `host`.
    pub fn endpoint(&self, host: &str) -> Result<Arc<dyn Model>, String> {
        match &self.endpoints {
            Some(endpoints) => endpoints.client(&host.to_ascii_lowercase()),
            None => Err(format!("{host}: {}", Provider::Endpoint.no_credentials())),
        }
    }

    /// The client `model` (a name in any form [`crate::names`] takes) goes to.
    pub fn client_for(&self, model: &str) -> Result<Arc<dyn Model>, String> {
        if let Some((host, _)) = endpoint(model) {
            return self.endpoint(&host);
        }
        let (provider, _) = resolve(model).map_err(|e| e.to_string())?;
        self.client(provider)
    }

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
        self.client_for(model).map(|_| ())
    }
}

#[async_trait]
impl Model for Router {
    async fn levels(&self, model: &str) -> Option<crate::Levels> {
        self.client_for(model).ok()?.levels(model).await
    }

    async fn route(&self, model: &str) -> Option<crate::Route> {
        endpoint(model)?;
        self.client_for(model).ok()?.route(model).await
    }

    async fn generate(&self, request: &Request) -> Result<Response, Error> {
        let client = match (request.provider, &request.endpoint) {
            (Provider::Endpoint, Some(host)) => self.endpoint(host),
            (Provider::Endpoint, None) => Err("a request for an endpoint's model names no host".to_owned()),
            (provider, _) => self.client(provider),
        };
        client.map_err(Error::Config)?.generate(request).await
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
        Some(Arc::new(Router { clients, endpoints: self.endpoints.clone() }))
    }

    fn provenance_for(&self, model: &str) -> ModelProvenance {
        self.client_for(model).map_or_else(|_| ModelProvenance::unknown(), |client| client.provenance_for(model))
    }
}
