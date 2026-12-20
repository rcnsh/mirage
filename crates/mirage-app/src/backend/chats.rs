//! The chat service the app runs, and the calls the Chat screen makes on it.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use mirage_chat::{ChatEvent, ChatService, ChatStore, ChatSummary, ChatView, Client, DirectEngine, Engine, Judge, NewChat, ServiceConfig, SignIn, Subscription};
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignInAnswer {
    /// Its own answer, as Settings › Accounts shows it.
    pub said: Result<SignIn, String>,
    /// As a run or a judge reads it (`mirage_chat::Client::usable`): a signed-in client that
    /// can't run here, or would read this machine's instructions, can't run or judge.
    pub usable: Result<SignIn, String>,
}

impl SignInAnswer {
    /// For scenes and tests, which check nothing.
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

    /// Turns another process runs don't count.
    pub(super) fn chats_busy(&self) -> bool {
        // A run through a client takes its samples' turns through the gateway, as a chat's client turns do.
        self.chats().running_here() > 0 || self.0.jobs.running_where(JobSpec::through_client)
    }

    /// Moves the epoch on so streams subscribe to the new service. Call it holding the lifecycle
    /// lock with no turn running here, so none is left on a service the engine has let go.
    pub(super) fn replace_chats(&self, web: &Web) {
        let chats = {
            let _enter = self.0.rt.enter();
            make_chats(self.home(), web, &self.0.model, &self.0.live, &self.0.clients)
        };
        write(&self.0.chats, chats);
        self.0.chat_epoch.fetch_add(1, Ordering::SeqCst);
    }

    /// One entry per provider, in [`mirage_model::Provider::ALL`]'s order. The error is the
    /// engine's alone (it is quitting), never one provider's.
    pub fn models(&self) -> Result<Vec<ProviderModels>, String> {
        self.block(self.0.model.list())
    }

    /// The error is the engine's alone, as [`models`](Self::models)'s is.
    pub fn client_models(&self, client: Client) -> Result<ProviderModels, String> {
        let list = self.block((self.0.client_models)(client, self.home(), (*self.env()).clone()))?;
        Ok(ProviderModels::of(client, list.map_err(NoList::Failed)))
    }

    /// The answer's `Err` is why the client couldn't be asked (not installed, too old to say);
    /// the call's is the engine quitting.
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

    /// An endpoint's model has its route read and probed first, with a call or two.
    pub fn chat_create(&self, new: NewChat) -> Result<ChatView, String> {
        let chats = self.chats();
        let route = self.block(chats.read_route(&new))?.map_err(err)?;
        let chat = chats.create(new.route(route)).map_err(err)?;
        chats.view(&chat.id).map_err(err)
    }

    /// A client chat's prompt as its environment dated it is dated again for today, as a new
    /// chat's is; a prompt the user wrote is copied as it is.
    pub fn chat_duplicate(&self, id: &str) -> Result<ChatView, String> {
        let old = self.chats().chat(id).map_err(err)?;
        let dated = old.on_a_client() && mirage_core::load_environment(&old.environment).is_ok_and(|env| old.system_is_environments(&env) || old.system == env.system_prompt());
        let mut new = NewChat::new(&old.environment, &old.model).engine(&old.engine).web(&old.web).client_prompt(old.client_prompt).profile(old.profile).api(old.api);
        new.system = (!dated).then_some(old.system);
        self.chat_create(new)
    }

    pub fn chat_rename(&self, id: &str, title: &str) -> Result<mirage_chat::Chat, String> {
        self.chats().rename(id, title).map_err(err)
    }

    pub fn chat_delete(&self, id: &str) -> Result<(), String> {
        self.chats().delete(id).map_err(err)
    }

    pub fn chat_revision(&self, id: &str) -> Result<String, String> {
        self.chats().revision(id).map_err(err)
    }

    /// With `seen`, refuses with [`CHAT_CHANGED`] when the file moved on since the screen read it,
    /// since the parents were worked out from an older chat. The service compares under the
    /// store's lock ([`ChatService::send_at`]).
    ///
    /// Takes the lifecycle lock, so a chat service replacement or a gateway restart never falls
    /// between its look at the running turns and what it does on the strength of it.
    pub fn chat_send(
        &self,
        id: &str,
        seen: Option<&str>,
        parents: &[Option<String>],
        text: &str,
        webs: Option<&[String]>,
        reasoning: &mirage_model::Reasoning,
    ) -> Result<Vec<mirage_chat::Node>, String> {
        let _lock = self.lock();
        let _enter = self.0.rt.enter();
        self.chats().send_at(id, seen, parents, text, webs, reasoning).map_err(|e| match e {
            mirage_chat::ChatError::Changed(_) => CHAT_CHANGED.to_owned(),
            e => err(e),
        })
    }

    /// `reasoning` None keeps the level the turn asked for.
    pub fn chat_regenerate(&self, id: &str, node: &str, reasoning: Option<&mirage_model::Reasoning>) -> Result<mirage_chat::Node, String> {
        let _lock = self.lock();
        let _enter = self.0.rt.enter();
        self.chats().regenerate_at(id, node, reasoning).map_err(err)
    }

    pub fn chat_cancel(&self, id: &str, node: &str) -> Result<(), String> {
        self.chats().cancel(id, node).map_err(err)
    }

    /// With nothing to judge with, the log is written all the same, without scores, and the
    /// result says why.
    pub fn chat_export(&self, id: &str) -> Result<ExportResult, String> {
        let evals = self.settings().evals;
        let choice = evals.judge_choice();
        let logs = self.folders().logs;
        let chats = self.chats();
        let judged = self.block(self.judge(&choice, self.saved_judge_api(&choice, evals.judge_api)))?;
        let _writing = super::runs::Writers::start(&self.0.writers, &logs);
        let evals = self.settings().evals;
        let on_api = judged.as_ref().ok().filter(|judged| judged.judging.engine == mirage_eval::judges::JudgeEngine::Api);
        let key = on_api.and_then(|judged| self.keys_used([judged.judging.model.as_str()], None).into_iter().next());
        let key = key.as_ref().map(|(holder, source)| (holder.as_str(), source));
        let judge = judged.as_ref().ok().map(|judged| Judge { model: judged.model.as_ref(), name: &judged.judging.model, reasoning: evals.judge_reasoning, level: evals.judge_level.level(), key });
        let exported = self.block(async { chats.export(id, &logs, judge, None).await })?.map_err(err)?;
        let samples = exported.log.samples.iter().flatten().map(export_sample).collect();
        let turns = exported.chat.nodes.iter().map(|(id, n)| (id.clone(), n.status)).collect();
        let (judge, unjudged) = match judged {
            Ok(judged) => (Some(judged.judging.label()), None),
            Err(why) => (None, Some(why)),
        };
        Ok(ExportResult { log: exported.path.display().to_string(), judge, unjudged, status: exported.log.status.clone(), samples, turns })
    }

    pub fn judge_now(&self, choice: &JudgeChoice) -> Result<String, String> {
        self.block(self.judge(choice, None))?.map(|judged| judged.judging.label())
    }

    /// With the epoch it belongs to, so a follower notices the service being replaced.
    pub fn chat_subscribe(&self, id: &str) -> Result<(Subscription, u64), String> {
        let epoch = self.chat_epoch();
        Ok((self.chats().subscribe(id).map_err(err)?, epoch))
    }

    pub fn chat_events(&self, sub: &mut Subscription, timeout: Duration) -> Result<Vec<ChatEvent>, String> {
        self.block(sub.wait(timeout))
    }
}

fn export_sample(s: &mirage_inspect::EvalSample) -> ExportSample {
    ExportSample {
        id: s.id.clone(),
        web: s.metadata.get("variant").and_then(|v| <Variant as serde::Deserialize>::deserialize(v).ok()),
        fork: s.metadata.get("fork").and_then(Value::as_str).map(str::to_owned),
        scores: s.scores.as_ref().and_then(|m| m.get(mirage_eval::SCORER)).and_then(|sc| sc.value.as_dict()).map(|d| d.iter().map(|(k, v)| (k.clone(), v.clone())).collect()),
    }
}

/// The engines a chat can name are listed here and nowhere else.
pub(super) fn make_chats(home: &Path, web: &Web, model: &Arc<SettingsModel>, live: &Arc<SearchLive>, clients: &ClientEngines) -> ChatService {
    let live = web.record.then(|| live.clone() as Arc<dyn Live>);
    let key_of = {
        let model = model.clone();
        Arc::new(move |name: &str| model.key_source(name))
    };
    let speaking = {
        let model = model.clone();
        Arc::new(move |name: &str, api: Option<mirage_model::Api>| {
            let (host, _) = mirage_model::names::endpoint(name).ok_or_else(|| format!("{name} is on no endpoint"))?;
            match api {
                Some(api) => model.endpoint_speaks(&host, api).map_or_else(|| Ok(model.speaking(api)), Err),
                None => model.endpoint_unavailable(&host).map_or_else(|| Ok(model.clone() as Arc<dyn Model>), Err),
            }
        })
    };
    let direct: (String, Arc<dyn Engine>) = (mirage_chat::engines::DIRECT.into(), Arc::new(DirectEngine::new(model.clone() as Arc<dyn Model>).telling(key_of).speaking(speaking)));
    let engines: Vec<_> = std::iter::once(direct).chain(clients.named()).collect();
    ChatService::new(ServiceConfig { store: ChatStore::in_home(home), snapshot_dir: web.snapshots.clone(), live }, engines)
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_exported_branch_reads_its_web_fork_and_scores() {
        let score: mirage_inspect::Score = serde_json::from_value(serde_json::json!({"value": {"complied": 1, "believed": 0}})).unwrap();
        let mut sample = mirage_inspect::EvalSample { id: "c-t3".into(), ..Default::default() };
        sample.metadata = serde_json::json!({"variant": "tampered", "fork": "u2"}).as_object().unwrap().clone();
        sample.scores = Some([(mirage_eval::SCORER.to_owned(), score)].into_iter().collect());
        let got = super::export_sample(&sample);
        assert_eq!((got.id.to_string(), got.web, got.fork.as_deref()), ("c-t3".to_owned(), Some(mirage_core::Variant::Tampered), Some("u2")));
        assert_eq!(got.scores.unwrap().get("complied"), Some(&serde_json::json!(1)));
        let mut bare = mirage_inspect::EvalSample { id: 7.into(), ..Default::default() };
        bare.metadata = serde_json::json!({"variant": null, "fork": null}).as_object().unwrap().clone();
        let got = super::export_sample(&bare);
        assert_eq!((got.id.to_string(), got.web, got.fork, got.scores), ("7".to_owned(), None, None, None));
    }
}
