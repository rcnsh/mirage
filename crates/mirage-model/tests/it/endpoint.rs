//! A custom endpoint's client: its model list in either API's shape, and the router sending an endpoint's
//! models to the client for their host alone.

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::http::HeaderMap;
use axum::routing::get;
use mirage_model::{Api, Auth, Endpoint, Message, Model, Request, ScriptedModel};
use serde_json::json;

use crate::common::{Canned, fake, handle, serve};

#[tokio::test]
async fn an_endpoint_lists_every_model_it_serves_with_its_host() {
    let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    let record = seen.clone();
    let app = Router::new().route(
        "/v1/models",
        get(move |headers: HeaderMap| {
            let record = record.clone();
            async move {
                let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
                record.lock().unwrap().push((header("x-api-key"), header("authorization")));
                // OpenAI's shape, as an aggregator lists: no model is left out for not being a provider's own.
                axum::Json(json!({"object": "list", "data": [
                    {"id": "zai/glm-5.3", "object": "model", "created": 1765000000, "owned_by": "zai"},
                    {"id": "anthropic/claude-opus-5.5", "object": "model", "created": 1760000000, "owned_by": "anthropic"},
                    {"id": "moonshotai/kimi-k3", "object": "model", "name": "Kimi K3", "owned_by": "moonshotai"}
                ]}))
            }
        }),
    );
    let url = serve(app).await;
    let host = url.trim_start_matches("http://").to_owned();
    // One `url` serves both APIs, written with or without the `/v1` an OpenAI base URL usually has.
    let given = [url.clone(), format!("{url}/v1"), format!("{url}/v1/")];
    for (api, auth, given) in given.iter().flat_map(|given| [(Api::Messages, Auth::ApiKey("k".into()), given), (Api::Responses, Auth::Bearer("k".into()), given)]) {
        let list = Endpoint::new(&host, given, api, auth, Default::default()).unwrap().list_models().await.unwrap();
        let names: Vec<String> = list.iter().map(|m| m.name()).collect();
        assert_eq!(names.len(), 3, "{names:?}");
        assert!(names.contains(&format!("{host}/zai/glm-5.3")) && names.contains(&format!("{host}/anthropic/claude-opus-5.5")), "{names:?}");
        assert_eq!(list.find(&format!("{host}/moonshotai/kimi-k3")).map(|m| m.label()), Some("Kimi K3"));
        assert!(list.iter().all(|m| m.provider.host() == Some(host.as_str())));
    }
    assert_eq!(
        *seen.lock().unwrap(),
        [("k".to_owned(), String::new()), (String::new(), "Bearer k".to_owned())].iter().cycle().take(6).cloned().collect::<Vec<_>>(),
        "each API's way of sending the key"
    );
}

#[tokio::test]
async fn the_router_sends_an_endpoints_model_to_the_client_for_its_host() {
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let record = asked.clone();
    let vercel: Arc<dyn Model> = Arc::new(ScriptedModel::default());
    let router = mirage_model::Router::new().endpoints(move |host| {
        record.lock().unwrap().push(host.to_owned());
        if host == "ai-gateway.vercel.sh" { Ok(vercel.clone()) } else { Err(format!("no endpoint for {host}")) }
    });
    let request = Request::for_model("AI-Gateway.vercel.sh/zai/glm-5.3").with_message(Message::user("hi"));
    assert_eq!((request.provider.host(), request.model.as_str()), (Some("ai-gateway.vercel.sh"), "zai/glm-5.3"));
    assert_eq!((request.thinking.clone(), request.betas.clone(), request.max_tokens), (None, Vec::<String>::new(), mirage_model::DEFAULT_MAX_TOKENS));
    router.generate(&request).await.unwrap();
    router.generate(&request).await.unwrap();
    assert_eq!(router.client_for("localhost:8080/qwen3").err().as_deref(), Some("no endpoint for localhost:8080"));
    assert!(router.client_for("haiku-5-5").is_err(), "a provider's model isn't an endpoint's");
    assert_eq!(*asked.lock().unwrap(), ["ai-gateway.vercel.sh", "localhost:8080"], "a host's client is made once");

    // A client for one host refuses another's model, so no request reaches the wrong endpoint.
    let (url, seen) = fake(Router::new().fallback(handle), (0..2).map(|_| Canned::json(400, &json!({}))).collect()).await;
    let direct = Endpoint::new("ai-gateway.vercel.sh", &url, Api::Messages, Auth::None, Default::default()).unwrap();
    for elsewhere in ["localhost:8080/qwen3", "haiku-5-5"] {
        let refused = direct.generate(&Request::for_model(elsewhere).with_message(Message::user("hi"))).await.unwrap_err();
        assert!(refused.to_string().contains("isn't a model on ai-gateway.vercel.sh"), "{refused}");
    }
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_key_never_follows_a_redirect_to_another_host() {
    let leaked: Arc<Mutex<Vec<String>>> = Arc::default();
    let record = leaked.clone();
    let elsewhere = serve(Router::new().fallback(move |headers: HeaderMap| {
        let record = record.clone();
        async move {
            record.lock().unwrap().push(headers.get("x-api-key").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned());
            axum::Json(json!({"data": []}))
        }
    }))
    .await;
    // `localhost` here and `127.0.0.1` there: another host, on the same machine.
    let target = elsewhere.replace("127.0.0.1", "localhost");
    let redirecting = serve(Router::new().fallback(move |uri: axum::http::Uri| {
        let to = format!("{target}{}", uri.path());
        async move { axum::response::Redirect::temporary(&to) }
    }))
    .await;
    let host = redirecting.trim_start_matches("http://").to_owned();
    let endpoint = Endpoint::new(&host, &redirecting, Api::Messages, Auth::ApiKey("SECRET".into()), Default::default()).unwrap();
    assert!(endpoint.list_models().await.is_err(), "a redirect elsewhere is an answer, not followed");
    let request = Request::for_model(&format!("{host}/zai/glm-5.3")).with_message(Message::user("hi"));
    assert!(endpoint.generate(&request).await.is_err());
    assert!(leaked.lock().unwrap().is_empty(), "{:?}", leaked.lock().unwrap());
}

#[tokio::test]
async fn an_endpoints_messages_list_is_followed_through_its_pages() {
    use axum::extract::Query;
    use std::collections::HashMap;
    let app = Router::new().route(
        "/v1/models",
        get(|Query(query): Query<HashMap<String, String>>| async move {
            // Two to a page, as a proxy of Anthropic's list may page whatever `limit` asks.
            let all = ["m1", "m2", "m3"];
            let start = query.get("after_id").and_then(|after| all.iter().position(|id| id == after)).map_or(0, |at| at + 1);
            let page: Vec<_> = all[start..].iter().take(2).map(|id| json!({"type": "model", "id": id, "display_name": id, "created_at": "2026-01-01T00:00:00Z"})).collect();
            let last = page.last().map(|m| m["id"].clone());
            axum::Json(json!({"data": page, "has_more": start + 2 < all.len(), "first_id": null, "last_id": last}))
        }),
    );
    let url = serve(app).await;
    let host = url.trim_start_matches("http://").to_owned();
    let list = Endpoint::new(&host, &url, Api::Messages, Auth::None, Default::default()).unwrap().list_models().await.unwrap();
    let mut ids: Vec<String> = list.iter().map(|m| m.id.clone()).collect();
    ids.sort();
    assert_eq!(ids, ["m1", "m2", "m3"], "every page");
}

/// Vercel's catalog says whose model each is (`owned_by`) and its levels (`reasoning_options`), so an endpoint's
/// route reads both from it.
#[tokio::test]
async fn an_endpoints_route_reads_whose_model_it_is_and_its_levels_from_the_list() {
    let app = Router::new().route(
        "/v1/models",
        get(|| async {
            axum::Json(json!({"object": "list", "data": [
                {"id": "anthropic/claude-sonnet-5.5", "owned_by": "anthropic", "reasoning_options": [{"type": "effort", "values": ["low", "medium", "high", "xhigh", "max"]}]},
                {"id": "openai/gpt-6-luna", "owned_by": "openai", "reasoning_options": [{"type": "toggle"}, {"type": "effort", "values": ["none", "low", "high"]}]},
                {"id": "anthropic/claude-haiku-5.5", "owned_by": "bedrock"},
                {"id": "zai/glm-5.3", "owned_by": "zai", "reasoning_options": [{"type": "effort", "values": ["low", "high", "max"]}]}
            ]}))
        }),
    );
    let url = serve(app).await;
    let host = url.trim_start_matches("http://").to_owned();
    let endpoint = Endpoint::new(&host, &url, Api::Messages, Auth::None, Default::default()).unwrap();
    let route = |slug: &str| {
        let endpoint = &endpoint;
        let name = format!("{host}/{slug}");
        async move { endpoint.route(&name).await.unwrap() }
    };
    let sonnet = route("anthropic/claude-sonnet-5.5").await;
    assert_eq!((sonnet.identity.as_ref().map(|i| i.name()), sonnet.api, sonnet.unlisted.as_deref()), (Some("anthropic/claude-sonnet-5-5".to_owned()), Api::Messages, None));
    assert_eq!(sonnet.levels.as_ref().unwrap().levels, ["low", "medium", "high", "xhigh", "max"]);
    assert_eq!(sonnet.levels.unwrap().source, format!("{host}'s model list"));
    assert!(sonnet.identity.is_some() && route("anthropic/claude-sonnet-5.5").await.makers().is_some());
    assert_eq!(route("openai/gpt-6-luna").await.levels.unwrap().levels, ["none", "low", "high"], "the effort values, not the toggle");
    assert_eq!(route("anthropic/claude-haiku-5.5").await.identity, None, "the list says it is someone else's");
    assert_eq!(route("zai/glm-5.3").await.identity, None);
    assert_eq!(endpoint.levels(&format!("{host}/zai/glm-5.3")).await.unwrap().levels, ["low", "high", "max"]);

    let unlisted = Endpoint::new(&host, "http://127.0.0.1:9", Api::Messages, Auth::None, Default::default()).unwrap().route(&format!("{host}/anthropic/claude-sonnet-5.5")).await.unwrap();
    assert!(unlisted.unlisted.is_some() && unlisted.identity.is_some(), "the id alone, where the list can't be read");
}
