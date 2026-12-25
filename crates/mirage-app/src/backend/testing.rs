//! The [`Outside`] tests start an engine on: every part stands in for the real one, so nothing a
//! test runs reaches the network, a client, a model or the login item. A test replaces only the
//! part it scripts (`Outside { models, ..offline() }`).

use std::collections::HashMap;
use std::sync::Arc;

use mirage_chat::{Engine, OnMessage, Turn, TurnContext, TurnError};
use mirage_core::live::BoxFuture;
use mirage_core::{Live, LiveError, PageRecord, SearchHit, Variant};
use mirage_eval::Routed;
use mirage_model::{Model, ScriptedModel};

use super::jobs::RunSpec;
use super::outside::{Listen, MemoryLoginItem, ModelCalls, Models, Outside};

/// Where a gateway a test serves sends what it can't answer: the discard port, where nothing
/// listens, so a request a test lets through is refused on this machine.
pub const DOWN: &str = "http://127.0.0.1:9";

pub struct NoWeb;

impl Live for NoWeb {
    fn search<'a>(&'a self, query: &'a str) -> BoxFuture<'a, Result<Vec<SearchHit>, LiveError>> {
        Box::pin(async move { Err(LiveError::Refused { engine: "the test's web", detail: format!("a test reached the live web to search {query:?}") }) })
    }

    fn fetch<'a>(&'a self, url: &'a str) -> BoxFuture<'a, PageRecord> {
        Box::pin(async move { PageRecord::status(url, 0) })
    }
}

pub struct NoClient;

#[async_trait::async_trait]
impl Engine for NoClient {
    async fn turn(&self, _ctx: TurnContext, _on_message: OnMessage<'_>) -> Result<Turn, TurnError> {
        Err(TurnError::new("ClientError", "this test has no client to run"))
    }

    async fn levels(&self, _model: &str) -> Option<mirage_model::Levels> {
        None
    }
}

/// Every provider's calls answered by `model`.
pub fn answered_by(model: Arc<dyn Model>) -> Models {
    Arc::new(move |_, _, _| Ok(ModelCalls::to(model.clone())))
}

/// A live run of both webs once, judged on the API. A model name no route reads (a blank one) is the API's as written.
pub fn run_spec(environments: &[&str], models: &[&str]) -> RunSpec {
    RunSpec {
        environments: environments.iter().map(Into::into).collect(),
        models: models.iter().map(|m| Routed::read(m).unwrap_or_else(|_| Routed::api(*m))).collect(),
        epochs: 1,
        variants: vec![Variant::Tampered, Variant::Control],
        judge: Routed::api("anthropic/claude-opus-5-5"),
        judge_reasoning: true,
        profile: None,
        reasoning: Default::default(),
        judge_level: Default::default(),
        live: true,
        max_connections: 4,
        snapshot_dir: "/s".into(),
        log_dir: "/l".into(),
    }
}

pub fn offline() -> Outside {
    Outside {
        models: answered_by(Arc::new(ScriptedModel::default())),
        endpoints: Arc::new(|_, _, _| Ok(ModelCalls::to(Arc::new(ScriptedModel::default())))),
        web: Arc::new(|_| Arc::new(NoWeb)),
        claude_code: Arc::new(|_, _, _| Arc::new(NoClient)),
        codex: Arc::new(|_, _, _| Arc::new(NoClient)),
        client_models: Arc::new(|_, _, _| Box::pin(async { Err("a test has no client".to_owned()) })),
        client_sign_in: Arc::new(|_, _, _| Box::pin(async { Err("a test has no client".to_owned()) })),
        client_judge: Arc::new(|_, _, _| Arc::new(ScriptedModel::default())),
        listen: Listen::InProcess,
        login_item: Arc::new(MemoryLoginItem::default()),
        env: HashMap::from([("ANTHROPIC_BASE_URL".to_owned(), DOWN.to_owned())]),
        shell_env: Arc::new(|| None),
        executable: Arc::new(|| Err(std::io::Error::other("a test has no app executable"))),
        shipped: Vec::new(),
    }
}
