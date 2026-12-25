//! The Messages API client: streamed calls, retried with backoff, and the model list.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use rand::RngExt;
use reqwest::header::{HeaderMap, HeaderValue};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::Error;
use crate::models::{ModelInfo, ModelList};
use crate::names::{API_URL, Provider};
use crate::provenance::sanitized;
use crate::stream::{Accumulator, SseDecoder, SseFrame};
use crate::tool_loop::Model;
use crate::types::{Request, Response};

/// The `anthropic-version` header: what Anthropic's SDK (anthropic 2.21) sent in mirage's runs under
/// Inspect.
pub const API_VERSION: &str = "2026-10-21";

pub(crate) const LIST_TIMEOUT: Duration = Duration::from_secs(15);
/// The deadline for one attempt, the whole streamed reply included. Inspect's was 30 minutes.
pub(crate) const CALL_TIMEOUT: Duration = Duration::from_secs(30 * 60);
pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// The beta the API wants alongside an OAuth bearer token; the SDK adds it whenever it sends `ANTHROPIC_AUTH_TOKEN`.
pub const OAUTH_BETA: &str = "oauth-2025-04-20";

#[derive(Clone, PartialEq, Eq)]
pub enum Auth {
    ApiKey(String),
    Bearer(String),
    None,
}

impl std::fmt::Debug for Auth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Auth::ApiKey(_) => "ApiKey(..)",
            Auth::Bearer(_) => "Bearer(..)",
            Auth::None => "None",
        })
    }
}

#[derive(Clone, Debug)]
pub struct Backoff {
    /// The wait before the first retry; it doubles each time.
    pub initial: Duration,
    pub max: Duration,
    /// Up to this much random time is added to each computed wait, so parallel callers spread out.
    pub jitter: Duration,
    pub max_retry_after: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Backoff { initial: Duration::from_secs(3), max: Duration::from_secs(120), jitter: Duration::from_secs(3), max_retry_after: Duration::from_secs(600) }
    }
}

impl Backoff {
    /// The wait before retry number `retry` (0 for the first): the server's `retry-after` if it sent one,
    /// else exponential with jitter.
    pub fn delay(&self, retry: u32, retry_after: Option<Duration>) -> Duration {
        if let Some(wait) = retry_after {
            return wait.min(self.max_retry_after);
        }
        let exp = self.initial.saturating_mul(2u32.saturating_pow(retry)).min(self.max);
        let jitter = if self.jitter.is_zero() { Duration::ZERO } else { rand::rng().random_range(Duration::ZERO..=self.jitter) };
        exp + jitter
    }
}

/// Makes one call, again while it fails in a way another try could mend ([`Error::is_retryable`]) and fewer than
/// `max_retries` retries were made, waiting between tries as `backoff` and the API say.
pub(crate) async fn with_retries<T, Fut: Future<Output = Result<T, Error>>>(max_retries: u32, backoff: &Backoff, mut attempt: impl FnMut() -> Fut) -> Result<T, Error> {
    let mut retries = 0;
    loop {
        match attempt().await {
            Err(e) if e.is_retryable() && retries < max_retries => {
                tokio::time::sleep(backoff.delay(retries, e.retry_after())).await;
                retries += 1;
            }
            result => return result,
        }
    }
}

/// The response, or the error `error` reads from a failure's status, headers and body.
pub(crate) async fn error_for_status(response: reqwest::Response, error: impl FnOnce(u16, &HeaderMap, String) -> Error) -> Result<reqwest::Response, Error> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let headers = response.headers().clone();
    Err(error(status.as_u16(), &headers, response.text().await.unwrap_or_default()))
}

/// Gives each of a streamed response's events to `each` as it arrives.
pub(crate) async fn read_frames(response: reqwest::Response, mut each: impl FnMut(&SseFrame) -> Result<(), Error>) -> Result<(), Error> {
    let mut body = response.bytes_stream();
    let mut decoder = SseDecoder::new();
    while let Some(chunk) = body.next().await {
        for frame in decoder.push(&chunk?) {
            each(&frame)?;
        }
    }
    decoder.finish().map_or(Ok(()), |frame| each(&frame))
}

/// The header value that carries a credential to `base_url`, marked so that a client's `Debug` hides it.
pub(crate) fn credential(value: &str, base_url: &str) -> Result<HeaderValue, Error> {
    let mut value = HeaderValue::from_str(value)
        .map_err(|_| Error::Config(format!("the key for {} holds a line break or another character a key can't have: copy it again, whole and on one line", sanitized(base_url))))?;
    value.set_sensitive(true);
    Ok(value)
}

#[derive(Clone, Debug)]
pub struct ClientConfig {
    /// The API's base URL, without `/v1/messages`.
    pub base_url: String,
    pub auth: Auth,
    /// Betas sent with every request, merged with each request's own.
    pub betas: Vec<String>,
    /// How many times a failed call is retried (so up to `max_retries + 1` attempts).
    pub max_retries: u32,
    pub backoff: Backoff,
    /// Fields an endpoint's table adds to every request's body ([`crate::endpoint::add_fields`]).
    pub body: serde_json::Map<String, Value>,
}

impl ClientConfig {
    pub fn new(base_url: impl Into<String>, auth: Auth) -> Self {
        let betas = if matches!(auth, Auth::Bearer(_)) { vec![OAUTH_BETA.to_owned()] } else { vec![] };
        ClientConfig { base_url: base_url.into().trim().trim_end_matches('/').to_owned(), auth, betas, max_retries: 10, backoff: Backoff::default(), body: serde_json::Map::new() }
    }

    pub fn from_env() -> Result<Self, Error> {
        Self::from_vars(|name| std::env::var(name).ok())
    }

    /// The config the variables `var` looks up describe, in this precedence:
    /// `ANTHROPIC_BASE_URL` (default the API); `ANTHROPIC_API_KEY` as `x-api-key` when set, else
    /// `ANTHROPIC_AUTH_TOKEN` as a bearer token (with the OAuth beta, as the SDK sends it).
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, Error> {
        let set = |name: &str| var(name).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        let base_url = set("ANTHROPIC_BASE_URL").unwrap_or_else(|| API_URL.to_owned());
        let auth = match (set("ANTHROPIC_API_KEY"), set("ANTHROPIC_AUTH_TOKEN")) {
            (Some(key), _) => Auth::ApiKey(key),
            (None, Some(token)) => Auth::Bearer(token),
            (None, None) => return Err(Error::Config(Provider::Anthropic.no_credentials().into())),
        };
        Ok(Self::new(base_url, auth))
    }
}

/// A Messages API client. Cheap to clone; clones share one connection pool.
#[derive(Clone, Debug)]
pub struct Client {
    http: reqwest::Client,
    config: Arc<ClientConfig>,
    /// What every request carries: the content type, the API's version and the credential.
    headers: HeaderMap,
}

impl Client {
    pub fn from_env() -> Result<Client, Error> {
        Client::new(ClientConfig::from_env()?)
    }

    pub fn new(config: ClientConfig) -> Result<Client, Error> {
        url::Url::parse(&config.base_url).map_err(|e| Error::Config(format!("bad base URL {:?}: {e}", config.base_url)))?;
        let http = reqwest::Client::builder().connect_timeout(CONNECT_TIMEOUT).redirect(same_host_redirects()).build()?;
        let mut headers = HeaderMap::new();
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        headers.insert("anthropic-version", HeaderValue::from_static(API_VERSION));
        match &config.auth {
            Auth::ApiKey(key) => headers.insert("x-api-key", credential(key, &config.base_url)?),
            Auth::Bearer(token) => headers.insert("authorization", credential(&format!("Bearer {token}"), &config.base_url)?),
            Auth::None => None,
        };
        Ok(Client { http, config: Arc::new(config), headers })
    }

    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    fn headers_with(&self, request_betas: &[String]) -> Result<HeaderMap, Error> {
        let mut headers = self.headers.clone();
        let mut betas: Vec<&str> = Vec::new();
        for beta in self.config.betas.iter().chain(request_betas) {
            if !betas.contains(&beta.as_str()) {
                betas.push(beta);
            }
        }
        if !betas.is_empty() {
            let betas = betas.join(",");
            headers.insert("anthropic-beta", HeaderValue::from_str(&betas).map_err(|_| Error::Config(format!("a header can't carry the betas {betas:?}")))?);
        }
        Ok(headers)
    }

    async fn send(&self, request: &Request) -> Result<reqwest::Response, Error> {
        let mut body = serde_json::to_value(request)?;
        body["stream"] = true.into();
        crate::endpoint::add_fields(&mut body, &self.config.body)?;
        let mut headers = self.headers_with(&request.betas)?;
        headers.insert("accept", HeaderValue::from_static("text/event-stream"));
        let response = self.http.post(format!("{}/v1/messages", self.config.base_url)).headers(headers).timeout(CALL_TIMEOUT).json(&body).send().await?;
        error_for_status(response, Error::from_response).await
    }

    /// Every model these credentials can use. Tried once, with a short deadline: a picker waits on it, and its
    /// caller decides when to ask again.
    pub async fn list_models(&self) -> Result<ModelList, Error> {
        Ok(ModelList::new(self.listed().await?.into_iter().map(ModelInfo::with_listed_levels).collect()))
    }

    /// The model list's items (`GET /v1/models`), following the pages.
    pub(crate) async fn listed<T: DeserializeOwned>(&self) -> Result<Vec<T>, Error> {
        #[derive(Deserialize)]
        struct Page {
            data: Vec<Value>,
            #[serde(default)]
            has_more: bool,
            last_id: Option<String>,
        }
        let mut items = Vec::new();
        let mut after: Option<String> = None;
        // A guard against a server whose `has_more` never ends; the API lists a few dozen.
        for _ in 0..20 {
            let mut url = url::Url::parse(&format!("{}/v1/models", self.config.base_url)).map_err(|e| Error::Config(e.to_string()))?;
            url.query_pairs_mut().append_pair("limit", "1000");
            if let Some(after) = &after {
                url.query_pairs_mut().append_pair("after_id", after);
            }
            let response = self.http.get(url).headers(self.headers_with(&[])?).timeout(LIST_TIMEOUT).send().await?;
            let page: Page = serde_json::from_slice(&error_for_status(response, Error::from_response).await?.bytes().await?)?;
            let next = page.last_id.or_else(|| Some(page.data.last()?["id"].as_str()?.to_owned()));
            items.extend(page.data);
            match next {
                Some(next) if page.has_more && after.as_deref() != Some(next.as_str()) => after = Some(next),
                _ => break,
            }
        }
        Ok(serde_json::from_value(Value::Array(items))?)
    }

    /// One reply, streamed and put back together. Inspect streamed every mirage call (it streams from
    /// `max_tokens` 8192), so this is what the `Model` impl uses. A stream that fails partway is retried whole.
    pub async fn create_streamed(&self, request: &Request) -> Result<Response, Error> {
        with_retries(self.config.max_retries, &self.config.backoff, || async {
            let response = self.send(request).await?;
            let mut acc = Accumulator::new();
            read_frames(response, |frame| acc.push(&frame.parse()?)).await?;
            acc.finish()
        })
        .await
    }
}

/// Follows a redirect only on the host and port it came from, or up to https on that host. reqwest drops
/// `Authorization` on a redirect to another host but keeps `x-api-key`, so following one would send a key to a
/// host it was never saved for.
pub(crate) fn same_host_redirects() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        let same = attempt.previous().first().is_some_and(|first| may_follow(first, attempt.url()));
        if !same || attempt.previous().len() > 10 { attempt.stop() } else { attempt.follow() }
    })
}

fn may_follow(from: &url::Url, to: &url::Url) -> bool {
    let host = |u: &url::Url| u.host_str().map(str::to_ascii_lowercase);
    let upgrade = from.scheme() == "http" && to.scheme() == "https";
    host(from) == host(to) && (upgrade || (from.scheme() == to.scheme() && from.port_or_known_default() == to.port_or_known_default()))
}

/// Refuses a request for another provider's model: a client speaks one API, and a model sent to the wrong one
/// would be answered by whatever that API makes of the name.
pub(crate) fn only(provider: Provider, request: &Request) -> Result<(), Error> {
    if request.provider == provider {
        return Ok(());
    }
    Err(Error::Config(format!("{} is one of {}'s models, and this client calls {}'s", request.model, request.provider.label(), provider.label())))
}

#[async_trait::async_trait]
impl Model for Client {
    async fn generate(&self, request: &Request) -> Result<Response, Error> {
        only(Provider::Anthropic, request)?;
        self.create_streamed(request).await
    }

    fn provenance(&self) -> crate::ModelProvenance {
        crate::ModelProvenance::for_base_url(&self.config.base_url)
    }

    /// From the model's entry in the list (`GET /v1/models/{id}`), whose levels are what the API takes; its
    /// default is the table's, since the list doesn't say. A proxy may give no capabilities: then None.
    async fn levels(&self, model: &str) -> Option<crate::Levels> {
        let (_, id) = crate::names::resolve(model).ok()?;
        let url = format!("{}/v1/models/{id}", self.config.base_url);
        let response = self.http.get(url).headers(self.headers_with(&[]).ok()?).timeout(LIST_TIMEOUT).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let entry: ModelInfo = serde_json::from_slice(&response.bytes().await.ok()?).ok()?;
        entry.with_listed_levels().levels
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn a_redirect_is_followed_on_its_own_host_and_up_to_https_there_alone() {
        let u = |s: &str| url::Url::parse(s).unwrap();
        let from = u("http://gw.example.com/v1/messages");
        for (to, follows) in [
            ("http://GW.example.com/v2/messages", true),
            ("https://gw.example.com/v1/messages", true),
            ("http://gw.example.com:8080/v1/messages", false),
            ("https://other.example.com/v1/messages", false),
        ] {
            assert_eq!(may_follow(&from, &u(to)), follows, "{to}");
        }
        assert!(!may_follow(&u("https://gw.example.com/"), &u("http://gw.example.com/")), "never down to http");
    }

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn an_api_key_wins_over_an_auth_token_and_a_blank_one_is_unset() {
        let c = ClientConfig::from_vars(vars(&[("ANTHROPIC_API_KEY", "key"), ("ANTHROPIC_AUTH_TOKEN", "tok")])).unwrap();
        assert_eq!((c.auth, c.base_url.as_str()), (Auth::ApiKey("key".into()), API_URL));
        assert!(c.betas.is_empty());

        let c = ClientConfig::from_vars(vars(&[("ANTHROPIC_AUTH_TOKEN", "tok"), ("ANTHROPIC_BASE_URL", "http://127.0.0.1:8317/")])).unwrap();
        assert_eq!((c.auth, c.base_url.as_str()), (Auth::Bearer("tok".into()), "http://127.0.0.1:8317"));
        assert_eq!(c.betas, [OAUTH_BETA]);

        let c = ClientConfig::from_vars(vars(&[("ANTHROPIC_API_KEY", " "), ("ANTHROPIC_AUTH_TOKEN", "tok")])).unwrap();
        assert_eq!(c.auth, Auth::Bearer("tok".into()), "an empty key is no key");

        assert!(matches!(ClientConfig::from_vars(vars(&[])), Err(Error::Config(_))));
    }

    #[test]
    fn headers_carry_auth_and_merged_betas() {
        let client = Client::new(ClientConfig::new(API_URL, Auth::ApiKey("key".into()))).unwrap();
        let mut req = Request::for_model("haiku-5-5");
        let h = client.headers_with(&req.betas).unwrap();
        assert_eq!(h["x-api-key"], "key");
        assert!(h.get("authorization").is_none());
        assert_eq!(h["anthropic-version"], API_VERSION);
        assert_eq!(h["anthropic-beta"], "thinking-binding-controls-2026-08-01");

        let client = Client::new(ClientConfig::new(API_URL, Auth::Bearer("tok".into()))).unwrap();
        req.betas.push(OAUTH_BETA.into());
        let h = client.headers_with(&req.betas).unwrap();
        assert_eq!(h["authorization"], "Bearer tok");
        assert!(h.get("x-api-key").is_none());
        assert_eq!(h["anthropic-beta"], "oauth-2025-04-20,thinking-binding-controls-2026-08-01");

        let client = Client::new(ClientConfig::new(API_URL, Auth::None)).unwrap();
        let h = client.headers_with(&Request::for_model("claude-sonnet-4-5").betas).unwrap();
        assert!(h.get("authorization").is_none() && h.get("x-api-key").is_none() && h.get("anthropic-beta").is_none());
    }

    #[test]
    fn backoff_doubles_up_to_its_cap_and_honours_retry_after() {
        let b = Backoff { initial: Duration::from_secs(1), max: Duration::from_secs(5), jitter: Duration::ZERO, max_retry_after: Duration::from_secs(60) };
        let waits: Vec<u64> = (0..5).map(|n| b.delay(n, None).as_secs()).collect();
        assert_eq!(waits, [1, 2, 4, 5, 5]);
        assert_eq!(b.delay(0, Some(Duration::from_secs(30))), Duration::from_secs(30));
        assert_eq!(b.delay(0, Some(Duration::from_secs(600))), Duration::from_secs(60));
        let j = Backoff { jitter: Duration::from_millis(500), ..b };
        assert!((0..50).map(|_| j.delay(0, None)).all(|d| d >= Duration::from_secs(1) && d <= Duration::from_millis(1500)));
    }

    #[test]
    fn auth_debug_hides_secrets() {
        assert_eq!(format!("{:?}", Auth::ApiKey("sk-secret".into())), "ApiKey(..)");
    }
}
