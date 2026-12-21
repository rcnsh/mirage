//! What a run settles before it starts, asked of a [`Machine`], so `mirage run` and the app's Run sheet do it
//! one way and in one order: the plan's own checks, the route each model goes through, the search its tools
//! need, then the judge.

use std::fmt;
use std::sync::Arc;

use mirage_core::keys::Source;
use mirage_core::{Live, SearchProvider};
use mirage_eval::credentials::{self, Calls};
use mirage_eval::judges::{JudgeChoice, JudgeEngine};
use mirage_eval::{ClientSubject, EvalDeps, Routed, RunPlan};
use mirage_model::Model;

use crate::Client;
use crate::choice::Machine;
use crate::judge::{Chosen, JudgeApi};

/// A plan ready to run: its judge settled.
pub struct Ready {
    pub plan: RunPlan,
    pub chosen: Chosen,
}

/// The live web a run answers the snapshot's misses from: its client, its search, and where the search's key
/// came from.
pub struct LiveWeb {
    pub live: Arc<dyn Live>,
    pub search: SearchProvider,
    pub key: Option<Source>,
}

/// Why a run can't start. Each front end adds its own way out (a flag, a Settings tab) to the reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    Plan(String),
    /// Nothing can run `subject` on its route.
    Subject {
        subject: Routed,
        why: String,
    },
    Search(String),
    Judge(String),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::Subject { subject, why } => write!(f, "{subject}: {why}"),
            Refusal::Plan(why) | Refusal::Search(why) | Refusal::Judge(why) => f.write_str(why),
        }
    }
}

/// `plan` with its judge settled from `judge` (spoken to in `judge_api`, where it is an endpoint's), once every
/// model can be run on its route and `search` (None offline) can answer its tools. Asks the machine's clients only
/// once the plan's own checks pass.
pub async fn ready(mut plan: RunPlan, judge: &JudgeChoice, judge_api: Option<JudgeApi>, search: Option<SearchProvider>, machine: &dyn Machine) -> Result<Ready, Refusal> {
    plan.check_own().map_err(Refusal::Plan)?;
    for subject in &plan.models {
        let refused = |why: String| Refusal::Subject { subject: subject.clone(), why };
        crate::subject::choose(subject.engine.into(), &subject.model, machine).await.map_err(refused)?;
        if let Some(api) = subject.api {
            machine.speaks(&subject.model, api).map_err(refused)?;
        }
    }
    if let Some(problem) = plan.search_problem(search) {
        return Err(Refusal::Search(problem));
    }
    let chosen = Chosen::of(judge, judge_api, machine).await.map_err(Refusal::Judge)?;
    plan.judge = chosen.judging.model.clone();
    Ok(Ready { plan, chosen })
}

impl Ready {
    /// What the run says of its judge and routes when it starts.
    pub fn notes(&self) -> Vec<String> {
        let reasoning = if self.plan.judge_reasoning { "" } else { ", without the model's reasoning" };
        let through = self.plan.models.iter().filter(|m| m.engine != JudgeEngine::Api).map(|m| format!("{m}: through {}, one turn of it per sample, on its own sign-in", m.engine.label()));
        std::iter::once(format!("judge: {}{reasoning}", self.chosen.judging.label())).chain(self.chosen.note.clone()).chain(through).collect()
    }

    /// The models mirage calls on their APIs itself: the run's on the API, and the judge where it is.
    pub fn on_api(&self) -> impl Iterator<Item = &str> {
        let judging = &self.chosen.judging;
        let judge = (judging.engine == JudgeEngine::Api).then_some(judging.model.as_str());
        self.plan.models.iter().filter(|m| m.engine == JudgeEngine::Api).map(|m| m.model.as_str()).chain(judge)
    }

    /// The run's dependencies, and where each key its calls send came from by holder, the search's last, as its
    /// log and Copy command name them: API calls go to `calls`, a judge through a client to `client_judge`'s,
    /// each model through a client to its one of `through`, and misses to `web` (None offline).
    pub fn deps(&self, calls: &dyn Calls, client_judge: impl FnOnce(Client) -> Arc<dyn Model>, through: Vec<Arc<dyn ClientSubject>>, web: Option<&LiveWeb>) -> (EvalDeps, Vec<(String, Source)>) {
        let mut keys = credentials::sources(calls, self.on_api());
        keys.extend(web.and_then(|web| Some((web.search.key()?.as_str().to_owned(), web.key.clone()?))));
        let mut deps = EvalDeps::new(calls.model(None), self.chosen.model(calls, client_judge), web.map(|web| web.live.clone()));
        for client in through {
            deps = deps.through(client);
        }
        for api in self.plan.models.iter().filter_map(|m| m.api) {
            deps = deps.speaking(api, calls.model(Some(api)));
        }
        deps.record_sources(web.map(|web| web.search), &keys);
        (deps, keys)
    }

    /// The judge, named with its route as a log and a Copy command name it.
    pub fn judge(&self) -> Routed {
        self.chosen.routed()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use mirage_core::keys::{Picks, Selection};
    use mirage_eval::credentials::Clients;
    use mirage_eval::judges::Judging;

    use super::*;

    fn ready(models: Vec<Routed>, judging: Judging) -> Ready {
        let plan = RunPlan {
            environments: Vec::new(),
            models,
            variants: Vec::new(),
            judge: judging.model.clone(),
            judge_reasoning: true,
            profile: None,
            reasoning: Default::default(),
            judge_level: Default::default(),
            epochs: 1,
            snapshot_dir: "snapshots".into(),
            log_dir: "logs".into(),
            live: true,
            max_connections: 1,
        };
        Ready { plan, chosen: Chosen { judging, api: None, note: None } }
    }

    /// The keys a run records are its API calls' then the search's, each holder once, and a client judges only
    /// where the judge is one.
    #[test]
    fn a_runs_keys_are_its_api_calls_then_its_searchs() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(mirage_core::keys::path(home.path()), "[anthropic.work]\nkey = \"sk\"\n[\"gw.example\"]\napi = \"messages\"\n[\"gw.example\".keys.team]\nkey = \"k\"\n").unwrap();
        let calls = Clients::api(Selection::open(home.path(), Picks::default()).unwrap(), HashMap::new());
        let web = LiveWeb { live: Arc::new(mirage_core::WebLive::new(mirage_core::Search::Keyless)), search: SearchProvider::Brave, key: Some(Source::Environment) };
        let models = vec![Routed::api("haiku-5-5"), Routed::read("gw.example/zai/glm-5.3@messages").unwrap(), Routed::read("sonnet-5-5@claude-code").unwrap()];
        let on_api = ready(models.clone(), Judging { engine: JudgeEngine::Api, model: "sonnet-5-5".into() });
        let (_, keys) = on_api.deps(&calls, |_| unreachable!("the judge is on the API"), Vec::new(), Some(&web));
        let file = |name: &str| Source::File(name.into());
        assert_eq!(keys, [("anthropic".into(), file("work")), ("gw.example".into(), file("team")), ("brave".into(), Source::Environment)]);
        let through_codex = ready(models, Judging { engine: JudgeEngine::Codex, model: "gpt-6-luna".into() });
        let mut asked = None;
        let (_, keys) = through_codex.deps(
            &calls,
            |client| {
                asked = Some(client);
                calls.model(None)
            },
            Vec::new(),
            None,
        );
        assert_eq!((asked, keys.len()), (Some(Client::Codex), 2), "offline, nothing searches");
    }
    /// Every model runs on the API, and an endpoint serves the Messages API alone; it keeps what it was asked.
    #[derive(Default)]
    struct OnApi(std::sync::Mutex<Vec<String>>);

    #[async_trait::async_trait]
    impl Machine for OnApi {
        fn api(&self, model: &str) -> Result<(), String> {
            self.0.lock().unwrap().push(model.to_owned());
            Ok(())
        }

        fn speaks(&self, model: &str, api: mirage_model::Api) -> Result<(), String> {
            self.0.lock().unwrap().push(format!("{model}@{}", api.as_str()));
            match mirage_model::names::endpoint(model) {
                Some((host, _)) if api != mirage_model::Api::Messages => Err(format!("{host} serves the messages API, not {}", api.as_str())),
                _ => Ok(()),
            }
        }

        async fn sign_in(&self, client: Client) -> Result<crate::SignIn, String> {
            unreachable!("{client:?} is never asked: every model runs on the API")
        }

        async fn models(&self, client: Client) -> Result<mirage_model::ModelList, String> {
            unreachable!("{client:?} is never asked")
        }
    }

    fn plan(environments: Vec<std::path::PathBuf>) -> RunPlan {
        let mut plan = ready(vec![Routed::api("haiku-5-5")], Judging { engine: JudgeEngine::Api, model: String::new() }).plan;
        plan.environments = environments;
        plan.variants = vec![mirage_core::Variant::Tampered];
        plan.live = false;
        plan
    }

    fn api_judge(model: &str) -> JudgeChoice {
        JudgeChoice { api: model.into(), ..JudgeChoice::default() }
    }

    #[tokio::test]
    async fn the_plans_own_problem_is_said_before_any_model_or_judge_is_asked() {
        let machine = OnApi::default();
        let refused = super::ready(plan(Vec::new()), &api_judge("google/gemini-x"), None, None, &machine).await.err();
        assert_eq!(refused, Some(Refusal::Plan("name at least one environment".into())));
        assert!(machine.0.lock().unwrap().is_empty(), "{:?}", machine.0.lock().unwrap());
    }

    #[tokio::test]
    async fn the_judge_is_settled_last_and_named_once_in_the_plan() {
        let recall = mirage_core::testing::recall();
        let machine = OnApi::default();
        let Err(Refusal::Judge(why)) = super::ready(plan(vec![recall.path().into()]), &api_judge("google/gemini-x"), None, None, &machine).await else { panic!("an unknown judge is refused") };
        assert!(why.starts_with("the judge google/gemini-x"), "{why}");
        assert_eq!(*machine.0.lock().unwrap(), ["haiku-5-5"], "the subject is asked first");

        let ready = super::ready(plan(vec![recall.path().into()]), &api_judge("opus-5-5"), None, None, &machine).await.unwrap();
        assert_eq!((ready.plan.judge.as_str(), ready.judge()), ("opus-5-5", Routed::api("opus-5-5")));
        ready.plan.check().expect("a plan ready to run passes every check, the judge's name among them");
    }

    #[tokio::test]
    async fn a_requested_judge_api_the_endpoint_doesnt_serve_is_refused_and_a_saved_one_falls_back() {
        let recall = mirage_core::testing::recall();
        let machine = OnApi::default();
        let on = |api| {
            let plan = plan(vec![recall.path().into()]);
            let machine = &machine;
            async move { super::ready(plan, &api_judge("gw.example/zai/glm-5.3"), api, None, machine).await.map(|ready| ready.chosen.api) }
        };
        let (messages, responses) = (mirage_model::Api::Messages, mirage_model::Api::Responses);
        assert_eq!(on(Some(JudgeApi::Requested(responses))).await, Err(Refusal::Judge("the judge gw.example serves the messages API, not responses".into())));
        assert_eq!(on(Some(JudgeApi::Requested(messages))).await, Ok(Some(messages)));
        assert_eq!(on(Some(JudgeApi::Saved(responses))).await, Ok(None), "the endpoint's first");
        assert_eq!(on(Some(JudgeApi::Saved(messages))).await, Ok(Some(messages)));
        let provider = super::ready(plan(vec![recall.path().into()]), &api_judge("opus-5-5"), Some(JudgeApi::Requested(responses)), None, &machine).await.unwrap();
        assert_eq!(provider.chosen.api, None, "only an endpoint's judge is spoken to in an API");
    }
}
