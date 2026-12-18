//! The Responses API client: streamed calls, retried with backoff, and the model list.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::Value;

use super::models::{Page, model_list};
use super::{Accumulator, body, reply};
use crate::client::{Auth, Backoff, LIST_TIMEOUT, only, with_retries};
use crate::error::Error;
use crate::models::ModelList;
use crate::names::Provider;
use crate::provenance::ModelProvenance;
use crate::stream::SseDecoder;
use crate::tool_loop::Model;
use crate::types::{Request, Response};

/// OpenAI's own API, as a base URL: what `OPENAI_BASE_URL` stands in for.
pub const API_URL: &str = "https://api.openai.com/v1";

#[derive(Clone, Debug)]
pub struct ClientConfig {
    /// The API's base URL with its `/v1`, without `/responses`.
    pub base_url: String,
    /// The key, sent as `Authorization: Bearer` whichever kind it is; `Auth::None` for a local endpoint that
    /// needs none.
    pub auth: Auth,
    /// How many times a failed call is retried (so up to `max_retries + 1` attempts).
    pub max_retries: u32,
    /// The deadline for one attempt, the whole streamed reply included.
    pub timeout: Duration,
    pub connect_timeout: Duration,
    pub backoff: Backoff,
}

impl ClientConfig {
    /// A config for `base_url`, given with or without its `/v1` (`https://api.openai.com` is the API too), with
    /// the Anthropic client's retries and deadlines.
    pub fn new(base_url: impl Into<String>, auth: Auth) -> Self {
        let base_url = base_url.into();
        let base_url = base_url.trim().trim_end_matches('/');
        let base_url = if base_url.ends_with("/v1") { base_url.to_owned() } else { format!("{base_url}/v1") };
        ClientConfig { base_url, auth, max_retries: 10, timeout: Duration::from_secs(30 * 60), connect_timeout: Duration::from_secs(30), backoff: Backoff::default() }
    }

    /// The config the process environment describes; see `from_vars`.
    pub fn from_env() -> Result<Self, Error> {
        Self::from_vars(|name| std::env::var(name).ok())
    }

    /// The config the variables `var` looks up describe: `OPENAI_API_KEY`, and `OPENAI_BASE_URL` (default the
    /// API). No key is an error that names the variable.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, Error> {
        let set = |name: &str| var(name).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        let key = set("OPENAI_API_KEY").ok_or_else(|| Error::Config(Provider::OpenAi.no_credentials().into()))?;
        Ok(Self::new(set("OPENAI_BASE_URL").unwrap_or_else(|| API_URL.to_owned()), Auth::Bearer(key)))
    }
}

/// A Responses API client. Cheap to clone; clones share one connection pool.
#[derive(Clone, Debug)]
pub struct Client {
    http: reqwest::Client,
    config: Arc<ClientConfig>,
}

impl Client {
    pub fn from_env() -> Result<Client, Error> {
        Client::new(ClientConfig::from_env()?)
    }

    pub fn new(config: ClientConfig) -> Result<Client, Error> {
        url::Url::parse(&config.base_url).map_err(|e| Error::Config(format!("bad base URL {:?}: {e}", config.base_url)))?;
        let http = reqwest::Client::builder().connect_timeout(config.connect_timeout).build()?;
        Ok(Client { http, config: Arc::new(config) })
    }

    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    fn headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        if let Auth::ApiKey(key) | Auth::Bearer(key) = &self.config.auth
            && let Ok(value) = HeaderValue::from_str(&format!("Bearer {key}"))
        {
            headers.insert("authorization", value);
        }
        headers
    }

    /// Sends `request` once, asking for a stream; an error status becomes an `Error`.
    async fn send(&self, request: &Request) -> Result<reqwest::Response, Error> {
        let mut body = body(request);
        body["stream"] = true.into();
        let mut headers = self.headers();
        headers.insert("accept", HeaderValue::from_static("text/event-stream"));
        let response = self.http.post(format!("{}/responses", self.config.base_url)).headers(headers).timeout(self.config.timeout).json(&body).send().await?;
        error_for_status(response).await
    }

    /// One reply, streamed and put back together, as the Anthropic client streams every call. A stream that
    /// fails partway is retried whole.
    pub async fn create_streamed(&self, request: &Request) -> Result<Response, Error> {
        with_retries(self.config.max_retries, &self.config.backoff, || async {
            let response = self.send(request).await?;
            let mut body = response.bytes_stream();
            let mut decoder = SseDecoder::new();
            let mut events = Accumulator::new();
            while let Some(chunk) = body.next().await {
                for frame in decoder.push(&chunk?) {
                    events.push(&frame)?;
                }
            }
            if let Some(frame) = decoder.finish() {
                events.push(&frame)?;
            }
            reply(&events.finish()?, &request.model)
        })
        .await
    }

    /// The models this key can use that a picker offers (`GET /models`; the module `models` says which). Tried
    /// once, with a short deadline: a picker waits on it, and its caller decides when to ask again.
    pub async fn list_models(&self) -> Result<ModelList, Error> {
        let response = self.http.get(format!("{}/models", self.config.base_url)).headers(self.headers()).timeout(LIST_TIMEOUT).send().await?;
        let page: Page = serde_json::from_slice(&error_for_status(response).await?.bytes().await?)?;
        Ok(model_list(page.data))
    }
}

/// `response`, or the error its status and body describe.
async fn error_for_status(response: reqwest::Response) -> Result<reqwest::Response, Error> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let headers = response.headers().clone();
    Err(error(status.as_u16(), &headers, response.text().await.unwrap_or_default()))
}

/// An error status as an [`Error::Api`], from OpenAI's envelope `{"error": {"message", "type", "code", "param"}}`.
/// A 400 here is the API refusing the request, never its filter stopping a reply (the module's rustdoc), so no
/// message makes it [`Error::ContentFiltered`]. A 429 for a spent quota says not to retry: waiting doesn't
/// refill it.
fn error(status: u16, headers: &HeaderMap, body: String) -> Error {
    let parsed = serde_json::from_str::<Value>(&body).unwrap_or_default();
    let field = |key: &str| parsed["error"][key].as_str().filter(|s| !s.is_empty());
    let kind = field("code").or(field("type")).unwrap_or_default().to_owned();
    let message = field("message").map_or_else(|| body.clone(), str::to_owned);
    match Error::api(status, headers, kind, message, body) {
        Error::Api { status, kind, message, body, retry_after, .. } if kind == "insufficient_quota" => Error::Api { status, kind, message, body, retry_after, should_retry: Some(false) },
        other => other,
    }
}

#[async_trait::async_trait]
impl Model for Client {
    async fn generate(&self, request: &Request) -> Result<Response, Error> {
        only(Provider::OpenAi, request)?;
        self.create_streamed(request).await
    }

    fn provenance(&self) -> ModelProvenance {
        ModelProvenance::for_openai_base_url(&self.config.base_url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn the_key_and_base_url_come_from_the_environment() {
        let c = ClientConfig::from_vars(vars(&[("OPENAI_API_KEY", " sk-test ")])).unwrap();
        assert_eq!((c.auth, c.base_url.as_str()), (Auth::Bearer("sk-test".into()), API_URL));
        let missing = ClientConfig::from_vars(vars(&[("OPENAI_API_KEY", " "), ("OPENAI_BASE_URL", "http://127.0.0.1:1")])).unwrap_err();
        assert!(matches!(&missing, Error::Config(m) if m.contains("OPENAI_API_KEY")), "{missing}");
    }

    #[test]
    fn a_base_url_is_taken_with_or_without_its_v1() {
        for given in ["https://api.openai.com", "https://api.openai.com/", "https://api.openai.com/v1", " https://api.openai.com/v1/ "] {
            assert_eq!(ClientConfig::new(given, Auth::None).base_url, API_URL, "{given:?}");
        }
        let gateway = ClientConfig::from_vars(vars(&[("OPENAI_API_KEY", "k"), ("OPENAI_BASE_URL", "http://127.0.0.1:8790/c/run/openai/v1")])).unwrap();
        assert_eq!(gateway.base_url, "http://127.0.0.1:8790/c/run/openai/v1");
        assert_eq!(ClientConfig::new("http://localhost:4000/openai", Auth::None).base_url, "http://localhost:4000/openai/v1");
    }

    #[test]
    fn the_key_is_a_bearer_token_and_never_in_debug_output() {
        let client = Client::new(ClientConfig::new(API_URL, Auth::Bearer("sk-secret".into()))).unwrap();
        assert_eq!(client.headers()["authorization"], "Bearer sk-secret");
        assert!(!format!("{client:?}").contains("sk-secret"));
        assert!(Client::new(ClientConfig::new(API_URL, Auth::None)).unwrap().headers().get("authorization").is_none());
    }

    #[test]
    fn an_error_status_reads_openais_envelope() {
        let body = r#"{"error": {"message": "Invalid prompt: flagged.", "type": "invalid_request_error", "param": null, "code": "invalid_prompt"}}"#;
        match error(400, &HeaderMap::new(), body.into()) {
            e @ Error::Api { .. } => {
                assert_eq!(e.to_string(), "API error 400 (invalid_prompt): Invalid prompt: flagged.");
                assert!(!e.is_retryable());
            }
            other => panic!("{other:?}"),
        }
        // A message that would read as Anthropic's output filter is still the request being refused.
        let filtered = r#"{"error": {"message": "Blocked by content filtering policy", "type": "invalid_request_error", "code": null}}"#;
        assert!(matches!(error(400, &HeaderMap::new(), filtered.into()), Error::Api { kind, .. } if kind == "invalid_request_error"));
        let limited = r#"{"error": {"message": "Rate limit reached", "type": "requests", "code": "rate_limit_exceeded"}}"#;
        assert!(error(429, &HeaderMap::new(), limited.into()).is_retryable());
        let spent = r#"{"error": {"message": "You exceeded your current quota", "type": "insufficient_quota", "code": "insufficient_quota"}}"#;
        assert!(!error(429, &HeaderMap::new(), spent.into()).is_retryable(), "waiting doesn't refill a quota");
        assert!(matches!(error(502, &HeaderMap::new(), "<html>bad gateway</html>".into()), Error::Api { status: 502, message, .. } if message.contains("bad gateway")));
    }
}
