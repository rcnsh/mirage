//! A custom endpoint's client, made from its table in the keys file, the one way the command and the app make
//! one.

use mirage_core::keys::{self, KeyHeader, Saved};
use mirage_model::{Api, Auth, Endpoint};

/// The client for `endpoint`, sending `key` (none for an endpoint with no keys) in `api`, else the endpoint's
/// first API. An API the endpoint doesn't list is refused.
pub fn client(endpoint: &keys::Endpoint, key: Option<&Saved>, api: Option<Api>) -> Result<Endpoint, String> {
    let served: Vec<Api> = endpoint.apis.iter().copied().map(of).collect();
    let chosen = match api {
        Some(wanted) if !served.contains(&wanted) => {
            let names: Vec<&str> = served.iter().map(|a| a.as_str()).collect();
            return Err(format!("{} serves the {} API, not {}: name no API, or add it to the endpoint's api", endpoint.host, names.join(" and "), wanted.as_str()));
        }
        Some(wanted) => wanted,
        None => served[0],
    };
    let auth = match key {
        None => Auth::None,
        Some(saved) => match endpoint.header(in_file(chosen)) {
            KeyHeader::XApiKey => Auth::ApiKey(saved.key.clone()),
            KeyHeader::Bearer => Auth::Bearer(saved.key.clone()),
        },
    };
    let body = match serde_json::to_value(endpoint.body()) {
        Ok(serde_json::Value::Object(body)) => body,
        _ => return Err(format!("{}'s body can't be written as JSON", endpoint.host)),
    };
    Endpoint::adding(&endpoint.host, &endpoint.url(), chosen, auth, body).map_err(|e| e.to_string())
}

/// The keys file's name for `api`.
pub fn in_file(api: Api) -> keys::Api {
    match api {
        Api::Messages => keys::Api::Messages,
        Api::Responses => keys::Api::Responses,
    }
}

/// `api` as the model crate names it.
pub fn of(api: keys::Api) -> Api {
    match api {
        keys::Api::Messages => Api::Messages,
        keys::Api::Responses => Api::Responses,
    }
}
