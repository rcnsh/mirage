//! The router over scripted models: each request reaches its provider's client, and a provider without one says
//! what is missing.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use mirage_model::{Error, Message, Model, ModelProvenance, Origin, Provider, Request, Response, Router, ScriptedModel};

fn request(model: &str) -> Request {
    Request::for_model(model).with_message(Message::user("hi"))
}

fn scripted(reply: &str) -> Arc<ScriptedModel> {
    Arc::new(ScriptedModel::new([Response::text_reply(reply), Response::text_reply(reply)]))
}

#[tokio::test]
async fn each_request_goes_to_its_providers_client() {
    let (claude, gpt) = (scripted("from Claude"), scripted("from GPT"));
    let router = Router::new().with(Provider::Anthropic, claude.clone()).with(Provider::OpenAi, gpt.clone());
    assert_eq!(router.generate(&request("haiku-5-5")).await.unwrap().text(), "from Claude");
    assert_eq!(router.generate(&request("gpt-6-luna")).await.unwrap().text(), "from GPT");
    // The provider a name gives decides, not what its id looks like.
    assert_eq!(router.generate(&request("openai/llama-3")).await.unwrap().text(), "from GPT");
    assert_eq!(claude.requests().iter().map(|r| r.model.as_str()).collect::<Vec<_>>(), ["claude-haiku-5-5"]);
    assert_eq!(gpt.requests().iter().map(|r| r.model.as_str()).collect::<Vec<_>>(), ["gpt-6-luna", "llama-3"]);
}

#[tokio::test]
async fn a_provider_without_a_client_says_which_variable_is_missing() {
    let claude_only = Router::new().with(Provider::Anthropic, scripted("ok"));
    assert_eq!(claude_only.generate(&request("sonnet-5-5")).await.unwrap().text(), "ok", "a run on Claude alone needs no OpenAI key");
    match claude_only.generate(&request("gpt-6-luna")).await {
        Err(Error::Config(why)) => assert_eq!(why, "no OpenAI credentials: set OPENAI_API_KEY"),
        other => panic!("{other:?}"),
    }
    assert_eq!(claude_only.client_for("gpt-6-luna").err().as_deref(), Some("no OpenAI credentials: set OPENAI_API_KEY"));
    assert!(claude_only.client_for("opus-5-5").is_ok());

    // And the reverse; a client that couldn't be made says why in its maker's words.
    let gpt_only = Router::new().with(Provider::OpenAi, scripted("ok")).lazy(Provider::Anthropic, || Err("no Anthropic credentials: set ANTHROPIC_API_KEY, or sign in".into()));
    assert_eq!(gpt_only.generate(&request("gpt-6-luna")).await.unwrap().text(), "ok");
    assert!(matches!(gpt_only.generate(&request("haiku-5-5")).await, Err(Error::Config(why)) if why.ends_with("or sign in")));
    assert_eq!(Router::new().client_for("haiku-5-5").err().as_deref(), Some("no Anthropic credentials: set ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN"));
    assert_eq!(gpt_only.client_for("google/gemini-3").err().as_deref(), Some("google/gemini-3: mirage calls Anthropic and OpenAI models, and models on a custom endpoint named by its host"));
}

#[tokio::test]
async fn a_lazy_client_is_made_once_and_only_when_its_provider_is_called() {
    let made = Arc::new(AtomicUsize::new(0));
    let count = made.clone();
    let router = Router::new().with(Provider::Anthropic, scripted("from Claude")).lazy(Provider::OpenAi, move || {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(scripted("from GPT") as Arc<dyn Model>)
    });
    router.generate(&request("haiku-5-5")).await.unwrap();
    assert!(router.client_for("sonnet-5-5").is_ok());
    assert_eq!(made.load(Ordering::SeqCst), 0, "a command that names only Claude models never looks for OpenAI's key");
    for _ in 0..2 {
        assert_eq!(router.generate(&request("gpt-6-luna")).await.unwrap().text(), "from GPT");
    }
    assert!(router.client_for("gpt-6-luna").is_ok());
    assert_eq!(made.load(Ordering::SeqCst), 1);
}

/// A model whose client can change: it answers "now", and pinned it answers "pinned".
struct Changing;

#[async_trait]
impl Model for Changing {
    async fn generate(&self, _request: &Request) -> Result<Response, Error> {
        Ok(Response::text_reply("now"))
    }

    fn pinned(&self) -> Option<Arc<dyn Model>> {
        Some(Arc::new(ScriptedModel::new((0..4).map(|_| Response::text_reply("pinned")))))
    }
}

#[tokio::test]
async fn pinning_pins_every_client_it_holds() {
    let made = Arc::new(AtomicUsize::new(0));
    let count = made.clone();
    let router = Router::new().with(Provider::Anthropic, Arc::new(Changing)).lazy(Provider::OpenAi, move || {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(Arc::new(Changing) as Arc<dyn Model>)
    });
    let pinned = router.pinned().expect("a router can always be pinned");
    assert_eq!(made.load(Ordering::SeqCst), 0, "pinning makes no client");
    assert_eq!(pinned.generate(&request("haiku-5-5")).await.unwrap().text(), "pinned");
    assert_eq!(router.generate(&request("haiku-5-5")).await.unwrap().text(), "now");
    // A lazy client made after the pin is the one both hold; once made, a later pin pins it like any other.
    pinned.generate(&request("gpt-6-luna")).await.unwrap();
    router.generate(&request("gpt-6-luna")).await.unwrap();
    assert_eq!(made.load(Ordering::SeqCst), 1);
    assert_eq!(router.pinned().unwrap().generate(&request("gpt-6-luna")).await.unwrap().text(), "pinned");
}

struct From(&'static str);

#[async_trait]
impl Model for From {
    async fn generate(&self, _request: &Request) -> Result<Response, Error> {
        Ok(Response::text_reply(self.0))
    }

    fn provenance(&self) -> ModelProvenance {
        ModelProvenance::for_base_url(self.0)
    }
}

#[test]
fn provenance_is_the_called_clients() {
    let router = Router::new().with(Provider::Anthropic, Arc::new(From("http://127.0.0.1:8317"))).with(Provider::OpenAi, Arc::new(From("http://127.0.0.1:4000/v1")));
    let base_url = |model: &str| router.provenance_for(model).base_url;
    assert_eq!(base_url("haiku-5-5").as_deref(), Some("http://127.0.0.1:8317"));
    assert_eq!(base_url("openai/gpt-6-luna").as_deref(), Some("http://127.0.0.1:4000/v1"), "a GPT subject or judge records OpenAI's client");
    // A router as a whole goes to no one place, and neither does a model it has no client for.
    assert_eq!(router.provenance(), ModelProvenance::of(Origin::Unknown));
    assert_eq!(router.provenance_for("google/gemini-3"), ModelProvenance::of(Origin::Unknown));
    assert_eq!(Router::new().provenance_for("gpt-6-luna"), ModelProvenance::of(Origin::Unknown));
    // Pinned, the answer is the same client's; any other model has one answer for every name.
    assert_eq!(router.pinned().unwrap().provenance_for("gpt-6-luna").base_url.as_deref(), Some("http://127.0.0.1:4000/v1"));
    assert_eq!(ScriptedModel::default().provenance_for("gpt-6-luna"), ModelProvenance::of(Origin::Scripted));
}
