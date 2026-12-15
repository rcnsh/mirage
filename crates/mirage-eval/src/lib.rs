//! mirage-eval: runs a scenario as an eval and reads the results back, in place of Inspect's task, scorer and
//! log tooling. The Python under `src/mirage` (`task.py`, `scorer.py`, `report.py`, `workbench/runs.py`) is the
//! reference; logs are Inspect `.eval` files that Inspect View and `inspect_ai.log` read.
//!
//! - [`run_eval`]: one scenario on one model, every variant for every epoch, judged and logged as samples finish;
//!   [`run_plan`]: several scenarios on several models, as `mirage run` and the app's Launcher start them.
//! - [`judge`]: the judge prompt, transcript rendering, verdict parsing and the deterministic scores;
//!   [`judge_sample`] scores one finished sample (chat export reuses it).
//! - [`web_turn`](turn::web_turn): one turn of a model on mirage's web, recorded as Inspect records it; an eval
//!   sample and a Direct chat turn are both one.
//! - [`convert`]: the translation between Messages API messages and Inspect's, both ways.
//! - [`report`]: the summary table across logs; [`runs`]: per-log summaries and samples for the Runs screen.
//! - [`record`](record::record): capture a scenario's seed queries into its snapshot.
//!
//! See `docs/rust-migration.md` for where this sits in the Rust app.

#![warn(missing_docs)]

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
