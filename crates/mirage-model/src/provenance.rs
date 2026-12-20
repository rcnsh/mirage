//! Where a model's calls go, as a run records it: a provider's own API, another endpoint (a local proxy, a
//! gateway), a custom endpoint from the keys file and the API it was spoken to in, a client run for the call
//! (Claude Code, Codex), a scripted model, or unknown. It never carries credentials: a base URL loses its user,
//! password, query and fragment.

use serde::Serialize;

use crate::endpoint::Api;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// `https://api.anthropic.com`. Logs wrote `api` when Anthropic's was the only one, so it keeps the name.
    Api,
    #[serde(rename = "openai_api")]
    OpenAiApi,
    /// A provider's client pointed elsewhere by its base URL variable.
    Custom,
    /// A custom endpoint from the keys file.
    Endpoint,
    /// Claude Code, run on its own sign-in: a call carries what Claude Code adds to every one of its own.
    ClaudeCode,
    Codex,
    Scripted,
    Unknown,
}

impl Origin {
    /// Whether a client made the calls, on its own sign-in and with its own generation settings, where every
    /// other origin is sent the request as mirage built it.
    pub fn is_client(self) -> bool {
        matches!(self, Origin::ClaudeCode | Origin::Codex)
    }

    /// Whether the origin's model list names the level a model runs at when none is sent. Codex's does, and Codex
    /// sends that level (`tests/fixtures/codex_default_effort.json`); Claude Code's names none.
    pub fn lists_default(self) -> bool {
        self == Origin::Codex
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ModelProvenance {
    pub origin: Origin,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// The API an endpoint was spoken to in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api: Option<Api>,
    /// The fields an endpoint's table added to every request's body.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<serde_json::Value>,
}

impl ModelProvenance {
    pub fn api() -> Self {
        ModelProvenance { origin: Origin::Api, base_url: None, api: None, body: None }
    }

    pub fn openai_api() -> Self {
        ModelProvenance { origin: Origin::OpenAiApi, base_url: None, api: None, body: None }
    }

    pub fn client(origin: Origin) -> Self {
        ModelProvenance { origin, base_url: None, api: None, body: None }
    }

    pub fn scripted() -> Self {
        ModelProvenance { origin: Origin::Scripted, base_url: None, api: None, body: None }
    }

    pub fn unknown() -> Self {
        ModelProvenance { origin: Origin::Unknown, base_url: None, api: None, body: None }
    }

    pub fn for_base_url(base_url: &str) -> Self {
        Self::on(base_url, crate::names::API_URL, Self::api())
    }

    pub fn for_openai_base_url(base_url: &str) -> Self {
        Self::on(base_url, crate::openai::API_URL, Self::openai_api())
    }

    fn on(base_url: &str, api_url: &str, api: Self) -> Self {
        let trimmed = base_url.trim().trim_end_matches('/');
        if trimmed == api_url {
            return api;
        }
        ModelProvenance { origin: Origin::Custom, base_url: Some(sanitized(trimmed)), api: None, body: None }
    }
}

/// `url` without its user, password, query and fragment; a URL that doesn't parse is reduced to its scheme.
pub(crate) fn sanitized(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut u) => {
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.set_query(None);
            u.set_fragment(None);
            u.as_str().trim_end_matches('/').to_owned()
        }
        Err(_) => url.split_once("://").map_or_else(|| "unparsed".to_owned(), |(scheme, _)| format!("{scheme}://unparsed")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_base_url_loses_its_credentials() {
        assert_eq!(ModelProvenance::for_base_url("https://api.anthropic.com/"), ModelProvenance::api());
        let custom = ModelProvenance::for_base_url("http://me:secret@127.0.0.1:8790/c/run?token=t#x");
        assert_eq!(custom.base_url.as_deref(), Some("http://127.0.0.1:8790/c/run"));
        assert_eq!(ModelProvenance::for_base_url("not a url with a secret").base_url.as_deref(), Some("unparsed"));
    }

    #[test]
    fn each_providers_api_is_a_named_origin() {
        assert_eq!(serde_json::to_value(ModelProvenance::for_base_url("https://api.anthropic.com")).unwrap(), serde_json::json!({"origin": "api"}));
        assert_eq!(serde_json::to_value(ModelProvenance::for_openai_base_url("https://api.openai.com/v1/")).unwrap(), serde_json::json!({"origin": "openai_api"}));
        let gateway = ModelProvenance::for_openai_base_url("http://key:secret@127.0.0.1:8790/c/run/openai/v1");
        assert_eq!(serde_json::to_value(gateway).unwrap(), serde_json::json!({"origin": "custom", "base_url": "http://127.0.0.1:8790/c/run/openai/v1"}));
        // Each API is its own provider's only: an Anthropic client pointed at OpenAI's host is a custom endpoint.
        assert_eq!(ModelProvenance::for_base_url("https://api.openai.com/v1").origin, Origin::Custom);
        assert_eq!(serde_json::to_value(ModelProvenance::client(Origin::ClaudeCode)).unwrap(), serde_json::json!({"origin": "claude_code"}));
        assert_eq!(serde_json::to_value(ModelProvenance::client(Origin::Codex)).unwrap(), serde_json::json!({"origin": "codex"}));
    }
}
