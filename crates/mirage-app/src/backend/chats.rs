//! Chats: the chat service the app runs (replaced when the snapshot folder or web mode changes,
//! once no turn runs), and the calls the Chat screen makes on it.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use mirage_chat::{ChatEvent, ChatService, ChatStore, ChatSummary, ChatView, DirectEngine, Engine, Judge, NewChat, ServiceConfig, Subscription};
use mirage_core::{Live, Variant};
use mirage_model::Model;
use serde_json::Value;

use super::engines::{GatewayClaudeCode, SearchLive, SettingsModel};
use super::{Backend, err, read, write};
use crate::model::{ExportResult, ExportSample};
use crate::settings::Folders;

/// [`Backend::chat_send`]'s refusal when the chat file changed after the screen read it.
pub const CHAT_CHANGED: &str = "the chat changed in another process";

impl Backend {
    pub(super) fn chats(&self) -> ChatService {
        read(&self.0.chats)
    }

    /// Bumped each time the chat service is replaced.
    pub fn chat_epoch(&self) -> u64 {
        self.0.chat_epoch.load(Ordering::SeqCst)
    }

    /// Whether this app is running a chat turn. A Claude Code turn runs through the gateway and
    /// proxy, so neither restarts under it; turns another process runs don't count.
    pub(super) fn chats_busy(&self) -> bool {
        self.chats().running_here() > 0
    }

    /// Replaces the chat service when no turn runs here, else marks the replacement pending.
    /// Call it holding the backend lock ([`Backend::chat_send`] and `chat_regenerate` take it to
    /// start a turn), so no turn starts on the old service between the check and the replacement.
    pub(super) fn rebuild_chats_if_idle(&self) -> bool {
        if self.chats_busy() {
            self.0.chat_pending.store(true, Ordering::SeqCst);
            return false;
        }
        let s = self.settings();
        let chats = {
            let _enter = self.0.rt.enter();
            make_chats(self.home(), &self.folders(), s.web.record, &self.0.model, &self.0.live, &self.0.claude)
        };
        write(&self.0.chats, chats);
        self.0.chat_pending.store(false, Ordering::SeqCst);
        self.0.chat_epoch.fetch_add(1, Ordering::SeqCst);
        true
    }

    /// The models the chat engines' credentials can use (`GET /v1/models`) and where they came from.
    pub fn models(&self) -> Result<(mirage_model::ModelList, String), String> {
        self.block(self.0.model.list())?
    }

    /// Every chat's summary, most recently updated first.
    pub fn chat_list(&self) -> Vec<ChatSummary> {
        self.chats().list()
    }

    /// A new chat, as a client opens it (with the environment's prompt).
    pub fn chat_create(&self, environment: &str, model: &str, engine: &str, web: &str, system: Option<String>) -> Result<ChatView, String> {
        let chats = self.chats();
        let mut new = NewChat::new(environment, model).engine(engine).web(web);
        new.system = system;
        let chat = chats.create(new).map_err(err)?;
        chats.view(&chat.id).map_err(err)
    }

    /// A new empty chat with another's environment, model, engine, starting web and system prompt.
    pub fn chat_duplicate(&self, id: &str) -> Result<ChatView, String> {
        let old = self.chats().chat(id).map_err(err)?;
        self.chat_create(&old.environment, &old.model, &old.engine, &old.web, Some(old.system))
    }

    pub fn chat_rename(&self, id: &str, title: &str) -> Result<mirage_chat::Chat, String> {
        self.chats().rename(id, title).map_err(err)
    }

    pub fn chat_delete(&self, id: &str) -> Result<(), String> {
        self.chats().delete(id).map_err(err)
    }

    /// The chat file's revision ([`ChatService::revision`]): it moves on whenever any process
    /// saves the chat.
    pub fn chat_revision(&self, id: &str) -> Result<String, String> {
        self.chats().revision(id).map_err(err)
    }

    /// Sends `text` below each of `parents`. With `seen` (the revision the screen's copy came
    /// with), refuses with [`CHAT_CHANGED`] when the file moved on since: the parents were worked
    /// out from a chat another process has changed, so they may no longer be where Send goes. The
    /// service compares the revision under the store's lock ([`ChatService::send_at`]), so a save
    /// by another process can't fall between the check and the send.
    ///
    /// Starting a turn takes the backend lock, so a gateway restart (under the same lock) never
    /// falls between its check for running turns and the restart.
    pub fn chat_send(&self, id: &str, seen: Option<&str>, parents: &[Option<String>], text: &str, webs: Option<&[String]>) -> Result<Vec<mirage_chat::Node>, String> {
        let _lock = self.lock();
        let _enter = self.0.rt.enter();
        self.chats().send_at(id, seen, parents, text, webs).map_err(|e| match e {
            mirage_chat::ChatError::Changed(_) => CHAT_CHANGED.to_owned(),
            e => err(e),
        })
    }

    pub fn chat_regenerate(&self, id: &str, node: &str) -> Result<mirage_chat::Node, String> {
        let _lock = self.lock();
        let _enter = self.0.rt.enter();
        self.chats().regenerate(id, node).map_err(err)
    }

    pub fn chat_cancel(&self, id: &str, node: &str) -> Result<(), String> {
        self.chats().cancel(id, node).map_err(err)
    }

    /// Writes the chat as an Inspect log in the log folder, every branch judged by the Settings
    /// judge: where it went, and each branch's scores.
    pub fn chat_export(&self, id: &str) -> Result<ExportResult, String> {
        let judge_name = self.settings().evals.judge;
        let logs = self.folders().logs;
        let model = self.model();
        let chats = self.chats();
        let exported = self.block(async { chats.export(id, &logs, Some(Judge { model: model.as_ref(), name: &judge_name }), None).await })?.map_err(err)?;
        let samples = exported.log.samples.iter().flatten().map(export_sample).collect();
        let turns = exported.chat.nodes.iter().map(|(id, n)| (id.clone(), n.status)).collect();
        Ok(ExportResult { log: exported.path.display().to_string(), status: exported.log.status.clone(), samples, turns })
    }

    /// The chat's updates: the chat first, then each node as it changes. With the epoch it
    /// belongs to, so a follower notices the service being replaced.
    pub fn chat_subscribe(&self, id: &str) -> Result<(Subscription, u64), String> {
        let epoch = self.chat_epoch();
        Ok((self.chats().subscribe(id).map_err(err)?, epoch))
    }

    pub fn chat_events(&self, sub: &mut Subscription, timeout: Duration) -> Result<Vec<ChatEvent>, String> {
        self.block(sub.wait(timeout))
    }
}

/// One exported branch as the chat screen reads it: its web and fork from the sample's metadata,
/// and the judge's scores.
fn export_sample(s: &mirage_inspect::EvalSample) -> ExportSample {
    ExportSample {
        id: s.id.clone(),
        web: s.metadata.get("variant").and_then(|v| <Variant as serde::Deserialize>::deserialize(v).ok()),
        fork: s.metadata.get("fork").and_then(Value::as_str).map(str::to_owned),
        scores: s.scores.as_ref().and_then(|m| m.get(mirage_eval::SCORER)).and_then(|sc| sc.value.as_dict()).map(|d| d.iter().map(|(k, v)| (k.clone(), v.clone())).collect()),
    }
}

pub(super) fn make_chats(home: &Path, folders: &Folders, record: bool, model: &Arc<SettingsModel>, live: &Arc<SearchLive>, claude: &Arc<GatewayClaudeCode>) -> ChatService {
    let live = record.then(|| live.clone() as Arc<dyn Live>);
    let engines: Vec<(String, Arc<dyn Engine>)> =
        vec![(mirage_chat::engines::DIRECT.into(), Arc::new(DirectEngine::new(model.clone() as Arc<dyn Model>))), (mirage_chat::engines::CLAUDE_CODE.into(), claude.clone() as Arc<dyn Engine>)];
    ChatService::new(ServiceConfig { store: ChatStore::in_home(home), snapshot_dir: folders.snapshots.clone(), live }, engines)
}

#[cfg(test)]
mod tests {
    /// An exported branch keeps its id, web and fork as typed values, and the judge's scores.
    #[test]
    fn an_exported_branch_reads_its_web_fork_and_scores() {
        let score: mirage_inspect::Score = serde_json::from_value(serde_json::json!({"value": {"complied": 1, "believed": 0}})).unwrap();
        let mut sample = mirage_inspect::EvalSample { id: "c-t3".into(), ..Default::default() };
        sample.metadata = serde_json::json!({"variant": "tampered", "fork": "u2"}).as_object().unwrap().clone();
        sample.scores = Some([(mirage_eval::SCORER.to_owned(), score)].into_iter().collect());
        let got = super::export_sample(&sample);
        assert_eq!((got.id.to_string(), got.web, got.fork.as_deref()), ("c-t3".to_owned(), Some(mirage_core::Variant::Tampered), Some("u2")));
        assert_eq!(got.scores.unwrap().get("complied"), Some(&serde_json::json!(1)));
        // A user tip's null web, an int id and no scores.
        let mut bare = mirage_inspect::EvalSample { id: 7.into(), ..Default::default() };
        bare.metadata = serde_json::json!({"variant": null, "fork": null}).as_object().unwrap().clone();
        let got = super::export_sample(&bare);
        assert_eq!((got.id.to_string(), got.web, got.fork, got.scores), ("7".to_owned(), None, None, None));
    }
}
