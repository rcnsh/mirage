//! Where a request goes: each API's upstream, and the check every request passes before it is
//! sent there.

use http::HeaderMap;
use mirage_core::urls::urlsplit;

use crate::clientenv::{OPENAI_BASE_PATH, OPENAI_PREFIX};

/// A request's path after [`OPENAI_PREFIX`] is added.
pub const OPENAI_API_URL: &str = "https://api.openai.com";
/// Stands where `api.openai.com/v1` does: a request's path after [`OPENAI_BASE_PATH`] is added.
pub const CHATGPT_CODEX_URL: &str = "https://chatgpt.com/backend-api/codex";
const CHATGPT_ACCOUNT_HEADER: &str = "chatgpt-account-id";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{path} isn't under {OPENAI_BASE_PATH}, the base URL an OpenAI client is given")]
pub struct OutsideBase {
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    Chosen,
    Shell,
}

/// A base URL as OpenAI clients are given it (`https://api.openai.com/v1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenAiUpstream {
    url: String,
    origin: Origin,
}

impl OpenAiUpstream {
    fn new(url: &str, origin: Origin) -> OpenAiUpstream {
        OpenAiUpstream { url: url.trim().trim_end_matches('/').to_owned(), origin }
    }

    pub fn chosen(url: &str) -> OpenAiUpstream {
        OpenAiUpstream::new(url, Origin::Chosen)
    }

    pub fn shell(url: &str) -> OpenAiUpstream {
        OpenAiUpstream::new(url, Origin::Shell)
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn origin(&self) -> Origin {
        self.origin
    }

    /// `None` for a ChatGPT sign-in, whose token works only at chatgpt.com.
    pub fn takes(&self, headers: &HeaderMap) -> Option<&str> {
        (!headers.contains_key(CHATGPT_ACCOUNT_HEADER)).then_some(self.url.as_str())
    }
}

/// `path` is the gateway's normal form ([`crate::path::normal`], [`OPENAI_PREFIX`] included),
/// added as given so the upstream is sent the path the gateway decided by. `chatgpt` is
/// [`CHATGPT_CODEX_URL`] except in a test.
pub fn openai_url(configured: Option<&OpenAiUpstream>, chatgpt: &str, headers: &HeaderMap, path: &str, query: Option<&str>) -> Result<String, OutsideBase> {
    let query = query.map(|q| format!("?{q}")).unwrap_or_default();
    let under_base = path.strip_prefix(OPENAI_BASE_PATH).filter(|rest| rest.is_empty() || rest.starts_with('/'));
    let base = match configured.and_then(|upstream| upstream.takes(headers)) {
        Some(base) => base,
        None if headers.contains_key(CHATGPT_ACCOUNT_HEADER) => chatgpt,
        None => return Ok(format!("{OPENAI_API_URL}{}{query}", path.strip_prefix(OPENAI_PREFIX).unwrap_or(path))),
    };
    let rest = under_base.ok_or_else(|| OutsideBase { path: path.to_string() })?;
    Ok(format!("{}{rest}{query}", base.trim_end_matches('/')))
}

pub fn chatgpt_sign_in(headers: &HeaderMap) -> bool {
    headers.contains_key(CHATGPT_ACCOUNT_HEADER)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Anthropic,
    OpenAi,
}

impl Provider {
    pub fn name(self) -> &'static str {
        match self {
            Provider::Anthropic => "Anthropic",
            Provider::OpenAi => "OpenAI",
        }
    }
}

/// An Anthropic key or token (`sk-ant-…`, in `x-api-key` or `Authorization`), an OpenAI key (any
/// other `sk-…` bearer) or a ChatGPT sign-in. A local proxy's own token says nothing.
pub fn credentials(headers: &HeaderMap) -> Option<Provider> {
    if headers.contains_key(CHATGPT_ACCOUNT_HEADER) {
        return Some(Provider::OpenAi);
    }
    let value = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::trim);
    let bearer = value("authorization").and_then(|v| v.split_once(' ')).filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer")).map(|(_, token)| token.trim());
    if [value("x-api-key"), bearer].into_iter().flatten().any(|key| key.starts_with("sk-ant-")) {
        return Some(Provider::Anthropic);
    }
    bearer.filter(|key| key.starts_with("sk-")).map(|_| Provider::OpenAi)
}

pub fn host(url: &str) -> Option<Provider> {
    let host = urlsplit(url, "").ok()?.hostname()?.to_lowercase();
    let on = |domain: &str| host == domain || host.ends_with(&format!(".{domain}"));
    if on("anthropic.com") {
        Some(Provider::Anthropic)
    } else if on("openai.com") || on("chatgpt.com") {
        Some(Provider::OpenAi)
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Misdirected {
    pub credentials: Provider,
    pub host: Provider,
}

pub fn misdirected(url: &str, headers: &HeaderMap) -> Option<Misdirected> {
    let (credentials, host) = (credentials(headers)?, host(url)?);
    (credentials != host).then_some(Misdirected { credentials, host })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        pairs.iter().map(|(k, v)| (http::HeaderName::from_static(k), http::HeaderValue::from_static(v))).collect()
    }

    #[test]
    fn an_openai_request_goes_to_the_host_its_sign_in_is_for() {
        let (key, chatgpt) = (headers(&[("authorization", "Bearer sk-proj-1")]), headers(&[("authorization", "Bearer eyJ"), ("chatgpt-account-id", "a")]));
        assert_eq!(openai_url(None, CHATGPT_CODEX_URL, &key, "/openai/v1/responses", None).unwrap(), "https://api.openai.com/v1/responses");
        assert_eq!(openai_url(None, CHATGPT_CODEX_URL, &key, "/openai/v1/models", Some("client_version=0.177.4")).unwrap(), "https://api.openai.com/v1/models?client_version=0.177.4");
        assert_eq!(openai_url(None, CHATGPT_CODEX_URL, &chatgpt, "/openai/v1/responses", None).unwrap(), "https://chatgpt.com/backend-api/codex/responses");
        assert_eq!(openai_url(None, CHATGPT_CODEX_URL, &chatgpt, "/openai/v1/alpha/search", None).unwrap(), "https://chatgpt.com/backend-api/codex/alpha/search");
        assert_eq!(openai_url(None, CHATGPT_CODEX_URL, &chatgpt, "/openai/v1/models", Some("client_version=0.177.4")).unwrap(), "https://chatgpt.com/backend-api/codex/models?client_version=0.177.4");
        // A path outside the base URL has a place only where the whole API is.
        assert_eq!(openai_url(None, CHATGPT_CODEX_URL, &key, "/openai/v2/x", None).unwrap(), "https://api.openai.com/v2/x");
        assert_eq!(openai_url(None, CHATGPT_CODEX_URL, &chatgpt, "/openai/v2/x", None), Err(OutsideBase { path: "/openai/v2/x".into() }));
        assert_eq!(openai_url(None, CHATGPT_CODEX_URL, &chatgpt, "/openai/v1x", None), Err(OutsideBase { path: "/openai/v1x".into() }));
    }

    #[test]
    fn a_chosen_upstream_takes_every_request_but_a_chatgpt_sign_ins() {
        let chosen = OpenAiUpstream::chosen(" http://127.0.0.1:9/v1/ ");
        assert_eq!((chosen.url(), chosen.origin()), ("http://127.0.0.1:9/v1", Origin::Chosen));
        for headers in [headers(&[]), headers(&[("authorization", "Bearer sk-proj-1")])] {
            assert_eq!(openai_url(Some(&chosen), CHATGPT_CODEX_URL, &headers, "/openai/v1/responses/compact", Some("a=b")).unwrap(), "http://127.0.0.1:9/v1/responses/compact?a=b");
            assert_eq!(openai_url(Some(&chosen), CHATGPT_CODEX_URL, &headers, "/openai/v1", None).unwrap(), "http://127.0.0.1:9/v1");
            assert!(openai_url(Some(&chosen), CHATGPT_CODEX_URL, &headers, "/openai/other", None).is_err());
        }
        let chatgpt = headers(&[("chatgpt-account-id", "a")]);
        assert_eq!(chosen.takes(&chatgpt), None);
        assert_eq!(openai_url(Some(&chosen), CHATGPT_CODEX_URL, &chatgpt, "/openai/v1/responses", None).unwrap(), "https://chatgpt.com/backend-api/codex/responses");
        // A test's recorder stands in for chatgpt.com, and takes the sign-in's requests alone.
        let recorder = "http://127.0.0.1:7";
        assert_eq!(openai_url(Some(&chosen), recorder, &chatgpt, "/openai/v1/alpha/search", None).unwrap(), "http://127.0.0.1:7/alpha/search");
        assert_eq!(openai_url(None, recorder, &headers(&[("authorization", "Bearer sk-proj-1")]), "/openai/v1/responses", None).unwrap(), "https://api.openai.com/v1/responses");
    }

    #[test]
    fn the_shells_upstream_takes_api_keys_and_never_a_chatgpt_sign_in() {
        let shell = OpenAiUpstream::shell("https://llm-router.example/api/v1/");
        assert_eq!((shell.url(), shell.origin()), ("https://llm-router.example/api/v1", Origin::Shell));
        let chatgpt = headers(&[("authorization", "Bearer eyJ-chatgpt-token"), ("chatgpt-account-id", "acct")]);
        assert_eq!(shell.takes(&chatgpt), None);
        assert_eq!(openai_url(Some(&shell), CHATGPT_CODEX_URL, &chatgpt, "/openai/v1/responses", None).unwrap(), "https://chatgpt.com/backend-api/codex/responses");
        assert_eq!(openai_url(Some(&shell), CHATGPT_CODEX_URL, &chatgpt, "/openai/v1/alpha/search", Some("a=b")).unwrap(), "https://chatgpt.com/backend-api/codex/alpha/search?a=b");
        assert_eq!(openai_url(Some(&shell), CHATGPT_CODEX_URL, &chatgpt, "/openai/v2/x", None), Err(OutsideBase { path: "/openai/v2/x".into() }), "as with no upstream at all");
        for headers in [headers(&[("authorization", "Bearer sk-proj-1")]), headers(&[("authorization", "Bearer router-token")]), headers(&[])] {
            assert_eq!(shell.takes(&headers), Some("https://llm-router.example/api/v1"));
            assert_eq!(openai_url(Some(&shell), CHATGPT_CODEX_URL, &headers, "/openai/v1/responses", None).unwrap(), "https://llm-router.example/api/v1/responses");
        }
        // The same URL, chosen, takes the same requests: the sign-in still goes to chatgpt.com.
        let chosen = OpenAiUpstream::chosen(shell.url());
        assert_eq!(openai_url(Some(&chosen), CHATGPT_CODEX_URL, &chatgpt, "/openai/v1/responses", None).unwrap(), "https://chatgpt.com/backend-api/codex/responses");
    }

    #[test]
    fn credentials_and_hosts_say_whose_they_are_only_when_they_are_certain() {
        use Provider::{Anthropic, OpenAi};
        assert_eq!(credentials(&headers(&[("x-api-key", "sk-ant-api03-x")])), Some(Anthropic));
        assert_eq!(credentials(&headers(&[("authorization", "Bearer sk-ant-oat01-x")])), Some(Anthropic));
        assert_eq!(credentials(&headers(&[("authorization", "bearer sk-proj-x")])), Some(OpenAi));
        assert_eq!(credentials(&headers(&[("authorization", "Bearer eyJhbGciOi"), ("chatgpt-account-id", "a")])), Some(OpenAi));
        for unknown in [headers(&[]), headers(&[("x-api-key", "local-proxy-token")]), headers(&[("authorization", "Bearer secret")]), headers(&[("authorization", "Basic sk-x")])] {
            assert_eq!(credentials(&unknown), None, "{unknown:?}");
        }
        assert_eq!(host("https://api.anthropic.com/v1/messages"), Some(Anthropic));
        assert_eq!(host("https://API.OpenAI.com/v1/responses"), Some(OpenAi));
        assert_eq!(host("https://chatgpt.com/backend-api/codex/responses"), Some(OpenAi));
        for other in ["http://127.0.0.1:8317/v1/messages", "https://notanthropic.com/x", "https://openai.com.example.org/x", "not a url"] {
            assert_eq!(host(other), None, "{other}");
        }
    }

    #[test]
    fn only_a_known_credential_bound_for_the_other_providers_host_is_misdirected() {
        use Provider::{Anthropic, OpenAi};
        let (openai, anthropic, proxy) = (headers(&[("authorization", "Bearer sk-proj-x")]), headers(&[("x-api-key", "sk-ant-api03-x")]), headers(&[("authorization", "Bearer secret")]));
        assert_eq!(misdirected("https://api.anthropic.com/v1/responses", &openai), Some(Misdirected { credentials: OpenAi, host: Anthropic }));
        assert_eq!(misdirected("https://api.openai.com/v1/messages", &anthropic), Some(Misdirected { credentials: Anthropic, host: OpenAi }));
        assert_eq!(misdirected("https://chatgpt.com/backend-api/codex/messages", &anthropic), Some(Misdirected { credentials: Anthropic, host: OpenAi }));
        for (url, headers) in [
            ("https://api.anthropic.com/v1/messages", &anthropic),
            ("https://api.openai.com/v1/responses", &openai),
            ("https://api.anthropic.com/v1/messages", &proxy),
            ("http://127.0.0.1:8317/v1/responses", &openai),
            ("http://127.0.0.1:8317/v1/messages", &anthropic),
        ] {
            assert_eq!(misdirected(url, headers), None, "{url}");
        }
    }
}
