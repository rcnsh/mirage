//! Runs an environment as an eval and reads the results back, in place of Inspect's task, scorer and log tooling.
//! Logs are Inspect `.eval` files that Inspect View and `inspect_ai.log` read.

pub mod convert;
pub mod judge;
pub mod logs;
mod plan;
pub mod record;
pub mod report;
pub mod runs;
mod task;
pub mod tools;
pub mod turn;

pub use judge::{
    DEFAULT_JUDGE, JudgeError, JudgeErrorKind, JudgeInput, Judged, QUESTIONS, SCORE_KEYS, SCORER, Verdict, VerdictError, judge_eval_sample, judge_sample, normalize, parse_verdict, render_transcript,
};
pub use logs::{SampleFate, environment_id, web_log};
pub use plan::{PlanOutcome, PreparedPlan, RunOutcome, RunPlan, progress_line, run_plan};
pub use record::{RecordLine, RecordOptions, RecordSummary, record};
pub use report::{Cell, LatestRun, Table, format_table, latest_run, score_values, summarize, web_cells};
pub use runs::{RunDetail, RunError, RunRow, RunSummary, Runs, SampleView, ViewCommand, WebRates, view_command};
pub use task::{
    CallBudget, DIFFERENCE, Error, EvalDeps, EvalOptions, EvalRun, Progress, ProgressFn, RunControl, RunCounts, RunStatus, Totals, WebTotals, comparison, generation, grouped_metrics, headline,
    log_results, reduce_samples, run_eval, run_prepared, scorer_digest, scorer_metrics, scorer_params, scorer_provenance,
};
pub use tokio_util::sync::CancellationToken;
pub use turn::{TurnFailure, WebTurn, web_turn};
