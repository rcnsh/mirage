//! What a run settles before it starts, asked of a [`Machine`], so `mirage run` and the app's Run sheet do it
//! one way and in one order: the plan's own checks, the route each model goes through, the search its tools
//! need, then the judge.

use std::fmt;
use std::sync::Arc;

use mirage_core::keys::Source;
use mirage_core::{Live, SearchProvider};
use mirage_eval::credentials::{self, Calls};
use mirage_eval::judges::{JudgeChoice, JudgeEngine, Judging};
use mirage_eval::{ClientSubject, EvalDeps, Routed, RunPlan};
use mirage_model::{Api, Model};

use crate::Client;
use crate::choice::Machine;

/// A plan ready to run: its judge settled.
pub struct Ready {
    pub plan: RunPlan,
    pub judging: Judging,
    /// The API spoken to the judge's endpoint, where one was named.
    pub judge_api: Option<Api>,
    /// Said when a client judges with another model than the one named.
    pub note: Option<String>,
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
pub async fn ready(mut plan: RunPlan, judge: &JudgeChoice, judge_api: Option<Api>, search: Option<SearchProvider>, machine: &dyn Machine) -> Result<Ready, Refusal> {
    // The plan's checks read the judge's name; the one settled below replaces it.
    plan.judge = mirage_eval::DEFAULT_JUDGE.to_owned();
    plan.check().map_err(Refusal::Plan)?;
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
    let (judging, note) = crate::judge::choose(judge, machine).await.map_err(Refusal::Judge)?;
    let judge_api = judge_api.filter(|_| judging.engine == JudgeEngine::Api);
    if let Some(api) = judge_api {
        machine.speaks(&judging.model, api).map_err(|why| Refusal::Judge(format!("the judge {why}")))?;
    }
    plan.judge = judging.model.clone();
    Ok(Ready { plan, judging, judge_api, note })
}

impl Ready {
    /// What the run says of its judge and routes when it starts.
    pub fn notes(&self) -> Vec<String> {
        let reasoning = if self.plan.judge_reasoning { "" } else { ", without the model's reasoning" };
        let through = self.plan.models.iter().filter(|m| m.engine != JudgeEngine::Api).map(|m| format!("{m}: through {}, one turn of it per sample, on its own sign-in", m.engine.label()));
        std::iter::once(format!("judge: {}{reasoning}", self.judging.label())).chain(self.note.clone()).chain(through).collect()
    }

    /// The models mirage calls on their APIs itself: the run's on the API, and the judge where it is.
    pub fn on_api(&self) -> impl Iterator<Item = &str> {
        let judge = (self.judging.engine == JudgeEngine::Api).then_some(self.judging.model.as_str());
        self.plan.models.iter().filter(|m| m.engine == JudgeEngine::Api).map(|m| m.model.as_str()).chain(judge)
    }

    /// The run's dependencies, and where each key its calls send came from by holder, the search's last, as its
    /// log and Copy command name them: API calls go to `calls`, a judge through a client to `client_judge`'s,
    /// each model through a client to its one of `through`, and misses to `web` (None offline).
    pub fn deps(&self, calls: &dyn Calls, client_judge: impl FnOnce(Client) -> Arc<dyn Model>, through: Vec<Arc<dyn ClientSubject>>, web: Option<&LiveWeb>) -> (EvalDeps, Vec<(String, Source)>) {
        let mut keys = credentials::sources(calls, self.on_api());
        keys.extend(web.and_then(|web| Some((web.search.key()?.as_str().to_owned(), web.key.clone()?))));
        let judge = match Client::of(self.judging.engine) {
            Some(client) => client_judge(client),
            None => calls.model(self.judge_api),
        };
        let mut deps = EvalDeps::new(calls.model(None), judge, web.map(|web| web.live.clone()));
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
        Routed { model: self.judging.model.clone(), engine: self.judging.engine, api: self.judge_api }
    }
}
