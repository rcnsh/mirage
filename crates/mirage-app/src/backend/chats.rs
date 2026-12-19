//! Chats: the chat service the app runs (replaced when the snapshot folder or web mode changes,
//! once no turn runs: `change.rs` says when), and the calls the Chat screen makes on it.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use mirage_chat::{ChatEvent, ChatService, ChatStore, ChatSummary, ChatView, Client, ClientPrompt, DirectEngine, Engine, Judge, NewChat, ServiceConfig, SignIn, Subscription};
use mirage_core::{Live, Variant};
use mirage_eval::judges::JudgeChoice;
use mirage_model::Model;
use serde_json::Value;

use super::change::Web;
use super::engines::{ClientEngines, NoList, ProviderModels, SearchLive, SettingsModel};
use super::jobs::JobSpec;
use super::{Backend, err, read, write};
use crate::model::{ExportResult, ExportSample};

/// [`Backend::chat_send`]'s refusal when the chat file changed after the screen read it.
pub const CHAT_CHANGED: &str = "the chat changed in another process";

/// What a client said of its sign-in, and what that comes to for a run or a judge on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignInAnswer {
    /// Its own answer, as Settings › Accounts shows it.
    pub said: Result<SignIn, String>,
    /// The answer as a run or a judge reads it (`mirage_chat::Client::usable`): a client that is signed in but
    /// would start where it can't run, or would read this machine's instructions, can't run or judge.
    pub usable: Result<SignIn, String>,
}

impl SignInAnswer {
    /// An answer that is also what a run or a judge reads (scenes and tests, which check nothing).
    pub fn as_said(said: Result<SignIn, String>) -> SignInAnswer {
        SignInAnswer { usable: said.clone(), said }
    }
}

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
        // A run through a client takes its samples' turns through the gateway, as a chat's client turns do.
        self.chats().running_here() > 0 || self.0.jobs.running_where(JobSpec::through_client)
    }

    /// Replaces the chat service with one on `web`, and moves the epoch on so streams subscribe
    /// to it. Call it holding the lifecycle lock ([`Backend::chat_send`] and `chat_regenerate`
    /// take it to start a turn) with no turn running here, so none is left on a service the
    /// engine has let go.
    pub(super) fn replace_chats(&self, web: &Web) {
        let chats = {
            let _enter = self.0.rt.enter();
            make_chats(self.home(), web, &self.0.model, &self.0.live, &self.0.clients)
        };
        write(&self.0.chats, chats);
        self.0.chat_epoch.fetch_add(1, Ordering::SeqCst);
    }

    /// Each provider's models that its credentials can use (its `GET /v1/models`) and where they
    /// came from, or why it has none to list: one entry per provider, in [`mirage_model::Provider::ALL`]'s
    /// order. The error is the engine's alone (it is quitting), never one provider's.
    pub fn models(&self) -> Result<Vec<ProviderModels>, String> {
        self.block(self.0.model.list())
    }

    /// The models `client` offers on this machine (`mirage_chat::Client::ask_models`), or why it
    /// has none to list: what a chat on that client is picked from,
    /// since its turns run on the client's own sign-in and never on the key an API's list came
    /// from. Asked with the environment the client's turn starts from. The error is the engine's
    /// alone, as [`models`](Self::models)'s is.
    pub fn client_models(&self, client: Client) -> Result<ProviderModels, String> {
        let list = self.block((self.0.client_models)(client, self.home(), (*self.env()).clone()))?;
        Ok(ProviderModels::of(client, list.map_err(NoList::Failed)))
    }

    /// Whether `client` is signed in on this machine, and how, as the client says
    /// (`mirage_chat::Client::ask_sign_in`): a chat on that client runs on that sign-in. Asked with the
    /// environment the client's turn starts from, and read as a run or a judge reads it too, as the engine
    /// does at Start ([`SignInAnswer::usable`]). The answer's `Err` is why it couldn't be asked: not
    /// installed, too old to say; the call's is the engine quitting.
    pub fn client_sign_in(&self, client: Client) -> Result<SignInAnswer, String> {
        let env = self.env();
        let said = self.block((self.0.client_sign_in)(client, self.home(), (*env).clone()))?;
        let usable = client.usable(self.home(), &env, said.clone());
        Ok(SignInAnswer { said, usable })
    }

    /// Every chat's summary, most recently updated first.
    pub fn chat_list(&self) -> Vec<ChatSummary> {
        self.chats().list()
    }

    /// A new chat, as a client opens it (with the environment's prompt).
    pub fn chat_create(&self, environment: &str, model: &str, engine: &str, web: &str, client_prompt: ClientPrompt, system: Option<String>) -> Result<ChatView, String> {
        let chats = self.chats();
        let mut new = NewChat::new(environment, model).engine(engine).web(web).client_prompt(client_prompt);
        new.system = system;
        let chat = chats.create(new).map_err(err)?;
        chats.view(&chat.id).map_err(err)
    }

    /// A new empty chat with another's environment, model, engine, starting web, system prompt and
    /// whether it replaced its client's.
    /// A client chat's prompt as its environment dated it is dated again, for today, as a new
    /// chat's is; a prompt the user wrote is copied as it is.
    pub fn chat_duplicate(&self, id: &str) -> Result<ChatView, String> {
        let old = self.chats().chat(id).map_err(err)?;
        let dated =
            old.on_a_client() && mirage_core::load_environment(&old.environment).is_ok_and(|env| [env.clone().as_of(old.dated(&env)).system_prompt(), env.system_prompt()].contains(&old.system));
        self.chat_create(&old.environment, &old.model, &old.engine, &old.web, old.client_prompt, (!dated).then_some(old.system))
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
    /// Starting a turn takes the lifecycle lock, so a chat service replacement or a gateway
    /// restart (under the same lock) never falls between its look at the running turns and what
    /// it does on the strength of it.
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
    /// judge: where it went, what judged it, and each branch's scores. With nothing to judge with
    /// (no key for the judge's provider, no client signed in) the log is written all the same,
    /// without scores, and the result says why.
    pub fn chat_export(&self, id: &str) -> Result<ExportResult, String> {
        let choice = self.settings().evals.judge_choice();
        let logs = self.folders().logs;
        let chats = self.chats();
        let judged = self.block(self.judge(&choice))?;
        let _writing = super::runs::Writers::start(&self.0.writers, &logs);
        let judge = judged.as_ref().ok().map(|judged| Judge { model: judged.model.as_ref(), name: &judged.judging.model });
        let exported = self.block(async { chats.export(id, &logs, judge, None).await })?.map_err(err)?;
        let samples = exported.log.samples.iter().flatten().map(export_sample).collect();
        let turns = exported.chat.nodes.iter().map(|(id, n)| (id.clone(), n.status)).collect();
        let (judge, unjudged) = match judged {
            Ok(judged) => (Some(judged.judging.label()), None),
            Err(why) => (None, Some(why)),
        };
        Ok(ExportResult { log: exported.path.display().to_string(), judge, unjudged, status: exported.log.status.clone(), samples, turns })
    }

    /// The judge the Settings name comes to now, as a line names it, or why nothing can judge:
    /// what the chat screen says it is judging with.
    pub fn judge_now(&self, choice: &JudgeChoice) -> Result<String, String> {
        self.block(self.judge(choice))?.map(|judged| judged.judging.label())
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

/// The chat service on `web`, with the engines a chat can name: Direct on the app's model (every
/// provider's models, each on its own client), and the real clients through the gateway
/// ([`ClientEngines`]: Claude Code and Codex). The engine list is here and nowhere else.
pub(super) fn make_chats(home: &Path, web: &Web, model: &Arc<SettingsModel>, live: &Arc<SearchLive>, clients: &ClientEngines) -> ChatService {
    let live = web.record.then(|| live.clone() as Arc<dyn Live>);
    let direct: (String, Arc<dyn Engine>) = (mirage_chat::engines::DIRECT.into(), Arc::new(DirectEngine::new(model.clone() as Arc<dyn Model>)));
    let engines: Vec<_> = std::iter::once(direct).chain(clients.named()).collect();
    ChatService::new(ServiceConfig { store: ChatStore::in_home(home), snapshot_dir: web.snapshots.clone(), live }, engines)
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
