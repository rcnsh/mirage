//! A custom endpoint's client: the Messages or the Responses client pointed at its URL, answering for its
//! provenance with the endpoint and the API it was spoken to in.

use async_trait::async_trait;
use reqwest::header::{HeaderMap, HeaderValue};
use serde::{Deserialize, Serialize};

use crate::client::{Auth, Client, ClientConfig, LIST_TIMEOUT};
use crate::error::Error;
use crate::models::{ModelInfo, ModelList};
use crate::openai;
use crate::provenance::{ModelProvenance, Origin, sanitized};
use crate::reasoning::Levels;
use crate::route::Route;
use crate::tool_loop::Model;
use crate::types::{Request, Response};

/// The API mirage speaks to an endpoint. A run records it, since the same model read through another API is
/// another measurement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Api {
    Messages,
    Responses,
}

impl Api {
    pub fn as_str(self) -> &'static str {
        match self {
            Api::Messages => "messages",
            Api::Responses => "responses",
        }
    }
}

enum Inner {
    Messages(Client),
    Responses(openai::Client),
}

pub struct Endpoint {
    host: String,
    url: String,
    api: Api,
    auth: Auth,
    inner: Inner,
    http: reqwest::Client,
    body: serde_json::Map<String, serde_json::Value>,
}

/// Adds an endpoint's own `fields` to a request's `body`. One the request already carries, in any case, is
/// refused, so an endpoint's table adds to what mirage sends and never changes it; the keys file refuses the
/// API's own fields before that (`mirage_core::keys::Api::request_fields`).
pub(crate) fn add_fields(body: &mut serde_json::Value, fields: &serde_json::Map<String, serde_json::Value>) -> Result<(), Error> {
    let Some(sent) = body.as_object_mut() else { return Ok(()) };
    if let Some(name) = sent.keys().find(|sent| fields.keys().any(|name| name.eq_ignore_ascii_case(sent))) {
        return Err(Error::Config(format!("the endpoint's body sets {name}, which mirage's request already carries: body adds fields and changes none")));
    }
    sent.extend(fields.clone());
    Ok(())
}

impl Endpoint {
    /// A client for the endpoint at `host`, whose requests go to `url` in `api`. `auth` is the key as the
    /// endpoint takes it; a bearer token sent to the Messages API goes without the OAuth beta, which only
    /// Anthropic's sign-in needs.
    pub fn new(host: &str, url: &str, api: Api, auth: Auth) -> Result<Endpoint, Error> {
        Endpoint::adding(host, url, api, auth, serde_json::Map::new())
    }

    /// [`Endpoint::new`] for an endpoint whose table adds `body`'s fields to every request (a gateway's own
    /// routing options, such as the providers it may send a model to).
    pub fn adding(host: &str, url: &str, api: Api, auth: Auth, body: serde_json::Map<String, serde_json::Value>) -> Result<Endpoint, Error> {
        let inner = match api {
            Api::Messages => {
                // The Messages client adds `/v1` itself, and one `url` serves both APIs.
                let trimmed = url.trim().trim_end_matches('/');
                let mut config = ClientConfig::new(trimmed.strip_suffix("/v1").unwrap_or(trimmed), auth.clone());
                config.betas.clear();
                config.body = body.clone();
                Inner::Messages(Client::new(config)?)
            }
            Api::Responses => Inner::Responses(openai::Client::new(openai::ClientConfig { body: body.clone(), ..openai::ClientConfig::new(url, auth.clone()) })?),
        };
        let url = match &inner {
            Inner::Messages(client) => client.config().base_url.clone(),
            Inner::Responses(client) => client.config().base_url.clone(),
        };
        let http = reqwest::Client::builder().redirect(crate::client::same_host_redirects()).build().map_err(|e| Error::Config(e.to_string()))?;
        Ok(Endpoint { host: host.to_ascii_lowercase(), url, api, auth, inner, http, body })
    }

    pub fn api(&self) -> Api {
        self.api
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    /// Every model the endpoint lists (`GET /v1/models`, read in either API's shape), as its ids, which a
    /// model's name puts after the host. Nothing is left out by name, since an endpoint may serve any model.
    pub async fn list_models(&self) -> Result<ModelList, Error> {
        #[derive(Deserialize)]
        struct Listed {
            id: String,
            #[serde(default)]
            display_name: Option<String>,
            #[serde(default)]
            name: Option<String>,
            #[serde(default)]
            created_at: Option<String>,
            /// Unix seconds, as OpenAI's list has it.
            #[serde(default)]
            created: Option<i64>,
            #[serde(default)]
            owned_by: Option<String>,
            /// An aggregator's word on the levels the model takes (Vercel's `{"type": "effort", "values": [...]}`).
            #[serde(default)]
            reasoning_options: Vec<serde_json::Value>,
        }
        #[derive(Deserialize)]
        struct Page {
            data: Vec<Listed>,
            /// The Messages API's paging; an OpenAI-shaped list has neither.
            #[serde(default)]
            has_more: bool,
            #[serde(default)]
            last_id: Option<String>,
        }
        let mut headers = HeaderMap::new();
        let mut put = |name: &'static str, value: String| {
            if let Ok(value) = HeaderValue::from_str(&value) {
                headers.insert(name, value);
            }
        };
        match &self.auth {
            Auth::ApiKey(key) => put("x-api-key", key.clone()),
            Auth::Bearer(token) => put("authorization", format!("Bearer {token}")),
            Auth::None => {}
        }
        if self.api == Api::Messages {
            put("anthropic-version", crate::API_VERSION.to_owned());
        }
        let mut listed = Vec::new();
        let mut after: Option<String> = None;
        // As the Anthropic client pages, with the same guard against a `has_more` that never ends.
        for _ in 0..20 {
            let mut url = match self.api {
                Api::Messages => url::Url::parse(&format!("{}/v1/models", self.url)),
                Api::Responses => url::Url::parse(&format!("{}/models", self.url)),
            }
            .map_err(|e| Error::Config(e.to_string()))?;
            if self.api == Api::Messages {
                url.query_pairs_mut().append_pair("limit", "1000");
                if let Some(after) = &after {
                    url.query_pairs_mut().append_pair("after_id", after);
                }
            }
            let response = self.http.get(url).headers(headers.clone()).timeout(LIST_TIMEOUT).send().await?;
            let status = response.status();
            if !status.is_success() {
                let headers = response.headers().clone();
                return Err(Error::from_response(status.as_u16(), &headers, response.text().await.unwrap_or_default()));
            }
            let page: Page = serde_json::from_slice(&response.bytes().await?)?;
            let next = page.last_id.clone().or_else(|| page.data.last().map(|m| m.id.clone()));
            listed.extend(page.data);
            match next {
                Some(next) if self.api == Api::Messages && page.has_more && after.as_deref() != Some(next.as_str()) => after = Some(next),
                _ => break,
            }
        }
        let models = listed
            .into_iter()
            .map(|m| {
                let created = m.created_at.or_else(|| m.created.and_then(|s| chrono::DateTime::from_timestamp(s, 0)).map(|at| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)));
                let label = m.display_name.or(m.name).unwrap_or_default();
                let levels = m.reasoning_options.iter().find(|option| option["type"] == "effort").and_then(|option| option["values"].as_array()).map(|values| {
                    let levels = values.iter().filter_map(serde_json::Value::as_str).map(str::to_ascii_lowercase).collect();
                    Levels { levels, default: None, source: format!("{}'s model list", self.host) }
                });
                let mut info = ModelInfo::new(&m.id, &label, created.as_deref()).on(&self.host);
                info.owned_by = m.owned_by;
                info.levels = levels.filter(|l| !l.levels.is_empty());
                info
            })
            .collect();
        Ok(ModelList::new(models))
    }
}

#[async_trait]
impl Model for Endpoint {
    /// Sent straight to the API's client, which would refuse a request that isn't its own provider's.
    async fn generate(&self, request: &Request) -> Result<Response, Error> {
        if request.provider.host() != Some(self.host.as_str()) {
            return Err(Error::Config(format!("{} isn't a model on {}, which this client calls", request.model, self.host)));
        }
        match &self.inner {
            Inner::Messages(client) => client.create_streamed(request).await,
            Inner::Responses(client) => client.create_streamed(request).await,
        }
    }

    fn provenance(&self) -> ModelProvenance {
        ModelProvenance { origin: Origin::Endpoint, base_url: Some(sanitized(&self.url)), api: Some(self.api), body: (!self.body.is_empty()).then(|| self.body.clone().into()) }
    }

    async fn levels(&self, model: &str) -> Option<Levels> {
        self.route(model).await?.levels
    }

    /// From the endpoint's list, which says whose model it is and its levels where the endpoint knows them. A list
    /// that can't be read leaves the identity to the id alone.
    async fn route(&self, model: &str) -> Option<Route> {
        let (host, slug) = crate::names::endpoint(model)?;
        if host != self.host {
            return None;
        }
        let (listed, unlisted) = match self.list_models().await {
            Ok(list) => (list.iter().find(|m| m.id == slug).cloned(), None),
            Err(e) => (None, Some(e.to_string())),
        };
        let identity = crate::route::identify(slug, listed.as_ref().and_then(|m| m.owned_by.as_deref()));
        Some(Route { host, slug: slug.to_owned(), api: self.api, identity, levels: listed.and_then(|m| m.levels), unlisted })
    }
}
