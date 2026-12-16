//! Runs an environment as an eval and reads the results back, in place of Inspect's task, scorer and log tooling.
//! Logs are Inspect `.eval` files that Inspect View and `inspect_ai.log` read.

pub mod convert;
pub mod judge;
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
pub use plan::{PlanOutcome, RunPlan, progress_line, run_plan};
pub use record::{RecordLine, RecordOptions, record};
pub use report::{COLUMNS, Cell, Table, format_table, latest_run, score_values, summarize};
pub use runs::{RunDetail, RunError, RunRow, RunSummary, Runs, SampleView, WebRates};
pub use task::{Error, EvalDeps, EvalOptions, EvalRun, Progress, ProgressFn, RunControl, Totals, WebTotals, grouped_metrics, headline, run_eval, scorer_metrics};
pub use tokio_util::sync::CancellationToken;
pub use turn::{TurnFailure, WebTurn, web_turn};
