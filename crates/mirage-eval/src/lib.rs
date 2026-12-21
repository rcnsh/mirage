//! Runs an environment as an eval and reads the results back, in place of Inspect's task, scorer and log tooling.

pub mod client;
pub mod convert;
pub mod credentials;
pub mod endpoints;
pub mod judge;
pub mod judges;
pub mod logs;
mod plan;
pub mod probe;
pub mod record;
mod replay;
pub mod report;
mod results;
pub mod routes;
pub mod runs;
pub mod settle;
mod spec;
mod task;
pub mod tools;
mod transcript;
pub mod turn;

pub use client::{ClientAnswer, ClientSubject, ClientTurn};
pub use judge::{
    ALL_SCORE_KEYS, DEFAULT_JUDGE, JUDGE_REASONING, JudgeError, JudgeErrorKind, JudgeInput, Judged, QUESTIONS, ReasoningRead, SCORE_KEYS, SCORER, TWIN_QUESTIONS, TWIN_SCORE_KEYS, Verdict,
    VerdictError, judge_eval_sample, judge_sample, normalize, parse_answers, parse_verdict, render_transcript,
};
pub use judges::{JudgeChoice, JudgeEngine, JudgeWith, Judging, Offered, subject_engines};
pub use logs::{PROMPT, SampleFate, environment_id, event_sources, gap, judge_reasoning, reasoning_read, web_log, went_live};
pub use plan::{LevelsAsked, PlanOutcome, PlanProgress, PlanWatch, PreparedPlan, RunOutcome, RunPlan, progress_line, run_plan, run_plan_watched};
pub use record::{Kept, RecordLine, RecordOptions, RecordSummary, record};
pub use report::{
    Cell, LatestRun, RouteGroup, RouteKeys, RouteOf, RouteRow, Table, format_routes, format_table, latest_run, prompts_of, route_groups, route_of, summarize, summarize_by_prompt, web_cells,
};
pub use results::{DIFFERENCE, GAPS, TWIN, by_prompt, comparison, gaps, grouped_metrics, headline, headline_value, log_results, reduce_samples, scorer_metrics};
pub use routes::Routed;
pub use runs::{RunDetail, RunError, RunRow, RunSummary, Runs, SampleView, ViewCommand, WebRates, view_command};
pub use spec::{
    JUDGE_REASONING_LEVEL, JUDGE_ROUTE, REASONING, ROUTE, TOOLS, generation, judge_generation, level_provenance, scorer_digest, scorer_params, scorer_provenance, tools_provenance, tools_version,
};
pub use task::{CallBudget, Error, EvalDeps, EvalOptions, EvalRun, Progress, ProgressFn, Resolved, RunControl, RunCounts, RunStatus, Totals, WebTotals, resolve_levels, run_eval, run_prepared};
pub use tokio_util::sync::CancellationToken;
pub use turn::{Subject, TurnFailure, WebTurn, web_turn};
