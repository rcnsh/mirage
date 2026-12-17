//! The models `mirage run` and `mirage chat` call: one router over a client per provider, each made from this
//! process's environment the first time a command needs it. A run that names only Claude models never looks
//! for an OpenAI key, and the reverse; a command that calls no model (listing chats, showing one) needs no
//! credentials at all.
//!
//! Anthropic's client is the environment's (`ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`).
//! OpenAI's key is `OPENAI_API_KEY`, else the item the platform's credential store holds for it, read as the
//! search keys are (`mirage_core::live::api_key`); its base URL is `OPENAI_BASE_URL`, else the API.

use std::sync::Arc;

use mirage_core::live::{SearchKey, api_key};
use mirage_core::os::{KEY_SERVICE, KEY_STORE};
use mirage_model::{Client, Model, Provider, Router, openai};

/// Where OpenAI's key comes from: its variable, else this account of service `mirage` in the credential store.
/// (`SearchKey` is core's name for a key's two sources, whatever the key opens.)
const OPENAI_KEY: SearchKey = SearchKey { env: "OPENAI_API_KEY", account: "openai-api-key", name: "OpenAI API key" };

/// The router over both providers' clients, neither made yet.
pub fn router() -> Router {
    fn made<M: Model + 'static, E: std::fmt::Display>(client: Result<M, E>) -> Result<Arc<dyn Model>, String> {
        client.map(|client| Arc::new(client) as Arc<dyn Model>).map_err(|e| e.to_string())
    }
    Router::new().lazy(Provider::Anthropic, || made(Client::from_env())).lazy(Provider::OpenAi, || made(openai_client(api_key(OPENAI_KEY), |name| std::env::var(name).ok())))
}

/// The OpenAI client for `key` (from the environment or the credential store) and the rest of the environment,
/// or why there is none: no key anywhere, said with both places it is looked for.
fn openai_client(key: Option<String>, var: impl Fn(&str) -> Option<String>) -> Result<openai::Client, String> {
    let config = openai::ClientConfig::from_vars(|name| if name == OPENAI_KEY.env { key.clone() } else { var(name) })
        .map_err(|e| format!("{e}, or keep the key in {KEY_STORE} (service {KEY_SERVICE}, account {})", OPENAI_KEY.account))?;
    openai::Client::new(config).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_from_either_place_makes_the_client_on_the_environments_base_url() {
        let stored = openai_client(Some("sk-stored".into()), |_| None).unwrap();
        assert_eq!(stored.config().base_url, openai::API_URL);
        let elsewhere = openai_client(Some("sk-test".into()), |name| (name == "OPENAI_BASE_URL").then(|| "http://127.0.0.1:9/v1".to_owned())).unwrap();
        assert_eq!(elsewhere.config().base_url, "http://127.0.0.1:9/v1");
    }

    #[test]
    fn no_key_says_where_one_is_looked_for() {
        let missing = openai_client(None, |_| None).unwrap_err();
        assert!(missing.starts_with("no OpenAI credentials: set OPENAI_API_KEY, or keep the key in "), "{missing}");
        assert!(missing.ends_with("(service mirage, account openai-api-key)"), "{missing}");
    }
}
