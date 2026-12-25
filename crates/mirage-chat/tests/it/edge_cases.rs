use crate::common;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use common::{EchoEngine, recall, service};
use mirage_chat::{Engine, NewChat, OnMessage, Status, Turn, TurnContext, TurnError};

struct PanicEngine;

#[async_trait]
impl Engine for PanicEngine {
    async fn turn(&self, _ctx: TurnContext, _on_message: OnMessage<'_>) -> Result<Turn, TurnError> {
        panic!("boom")
    }

    async fn levels(&self, _model: &str) -> Option<mirage_model::Levels> {
        None
    }
}

#[tokio::test]
async fn a_panicking_turn_still_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let env = recall();
    let svc = service(dir.path(), vec![("direct", Arc::new(PanicEngine) as Arc<dyn Engine>)]);
    let chat = svc.create(NewChat::new(env.path(), "haiku-5-5")).await.unwrap();
    let reply = svc.send(&chat.id, &[None], "hi", None).unwrap()[1].clone();
    let waited = tokio::time::timeout(Duration::from_secs(3), svc.wait(&chat.id)).await;
    let node = svc.chat(&chat.id).unwrap().nodes[&reply.id].clone();
    assert!(waited.is_ok(), "wait() still blocked after 3s; node status {:?}, running here {}", node.status, svc.running_here());
    assert_eq!((node.status, node.error.as_deref()), (Status::Error, Some("panic: boom")));
}

#[tokio::test]
async fn export_with_empty_leaves_exports_every_branch() {
    let dir = tempfile::tempdir().unwrap();
    let env = recall();
    let engine = Arc::new(EchoEngine::default());
    let svc = service(dir.path(), vec![("echo", engine as Arc<dyn Engine>)]);
    let chat = svc.create(NewChat::new(env.path(), "haiku-5-5").engine("echo")).await.unwrap();
    svc.send(&chat.id, &[None], "hi", Some(&["tampered".to_owned(), "control".to_owned()])).unwrap();
    svc.wait(&chat.id).await.unwrap();
    let exported = svc.export(&chat.id, &dir.path().join("logs"), None, Some(&[])).await;
    let exported = exported.expect("an empty leaves list exports every branch");
    assert_eq!(exported.log.samples.unwrap().len(), 2);
}
