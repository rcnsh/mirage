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

#[cfg(test)]
mod tests {
    use mirage_model::{Message, Request, Tool};
    use serde_json::json;

    use super::*;

    /// Requests as runs, chats and judges build them, with every setting a builder can give one.
    fn requests(model: &str) -> Vec<Request> {
        let mut full = Request::for_model(model).with_reasoning(Some("high")).with_tools(vec![Tool::custom("lookup", "Looks a word up.", json!({"type": "object"}))]);
        full.system = Some("Be brief.".into());
        full.temperature = Some(0.5);
        full.metadata = Some(json!({"user_id": "u"}));
        let full = full.with_message(Message::user("hi")).with_cache_breakpoints();
        vec![Request::for_model(model).with_message(Message::user("hi")), full]
    }

    /// An endpoint's `body` is refused for an API's own fields by name, so every field mirage sends must be on
    /// that API's list.
    #[test]
    fn every_field_mirages_requests_carry_is_one_a_body_may_not_set() {
        // Each model's requests in the API they are written for, and an endpoint's plain ones in both.
        let spoken = [("sonnet-5-5", &[keys::Api::Messages][..]), ("gpt-6-luna", &[keys::Api::Responses][..]), ("gw.example/zai/glm-5.3", &keys::Api::ALL[..])];
        for (model, apis) in spoken {
            for (request, api) in requests(model).into_iter().flat_map(|request| apis.iter().map(move |api| (request.clone(), *api))) {
                let body = match api {
                    keys::Api::Messages => serde_json::to_value(Request { stream: Some(true), ..request }).unwrap(),
                    keys::Api::Responses => {
                        let mut body = mirage_model::openai::body(&request);
                        body["stream"] = true.into();
                        body
                    }
                };
                let sent: Vec<&String> = body.as_object().map(|fields| fields.keys().collect()).unwrap_or_default();
                let unlisted: Vec<&&String> = sent.iter().filter(|name| !api.request_fields().contains(&name.as_str())).collect();
                assert!(sent.len() > 2 && unlisted.is_empty(), "{model} on the {} API sends {unlisted:?}, which Api::request_fields lacks", api.as_str());
            }
        }
    }
}
