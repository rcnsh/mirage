//! Where a model's calls go, as a run records it: the Anthropic API, another endpoint (a local proxy, a gateway),
//! a scripted model, or unknown. It never carries credentials: a base URL loses its user, password, query and
//! fragment.

use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// `https://api.anthropic.com`.
    Api,
    /// Any other base URL: a local subscription proxy, mirage's gateway, a compatible endpoint.
    Custom,
    /// Canned replies (`ScriptedModel`), for tests.
    Scripted,
    /// A model that doesn't say.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ModelProvenance {
    pub origin: Origin,
    /// A custom endpoint's base URL, without credentials, query or fragment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
}

impl ModelProvenance {
    pub fn api() -> Self {
        ModelProvenance { origin: Origin::Api, base_url: None }
    }

    pub fn scripted() -> Self {
        ModelProvenance { origin: Origin::Scripted, base_url: None }
    }

    pub fn unknown() -> Self {
        ModelProvenance { origin: Origin::Unknown, base_url: None }
    }

    /// The provenance of a client on `base_url`: the API, or a custom endpoint named without its credentials.
    pub fn for_base_url(base_url: &str) -> Self {
        let trimmed = base_url.trim().trim_end_matches('/');
        if trimmed == crate::names::API_URL {
            return Self::api();
        }
        ModelProvenance { origin: Origin::Custom, base_url: Some(sanitized(trimmed)) }
    }
}

/// `url` without its user, password, query and fragment; a URL that doesn't parse is reduced to its scheme.
fn sanitized(url: &str) -> String {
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
}
