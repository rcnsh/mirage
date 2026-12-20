//! What a run settles before it starts, asked of a [`Machine`], so `mirage run` and the app's Run sheet do it
//! one way and in one order: the plan's own checks, the route each model goes through, the search its tools
//! need, then the judge.

use std::fmt;

use mirage_core::SearchProvider;
use mirage_eval::judges::{JudgeChoice, JudgeEngine, Judging};
use mirage_eval::{Routed, RunPlan};
use mirage_model::Api;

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

    /// The judge, named with its route as a log and a Copy command name it.
    pub fn judge(&self) -> Routed {
        Routed { model: self.judging.model.clone(), engine: self.judging.engine, api: self.judge_api }
    }
}
