//! The log and its header (`EvalLog`, `EvalSpec`, `EvalPlan`, `EvalResults`, `EvalStats`).

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::json::nonfinite;
use crate::message::Extra;
use crate::output::ModelUsage;
use crate::sample::{EvalError, EvalSample, SampleId};
use crate::score::Score;

/// The log schema version this crate writes (Inspect's `LOG_SCHEMA_VERSION`).
pub const LOG_SCHEMA_VERSION: u32 = 2;

/// Where an eval stands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalStatus {
    /// Running, or stopped without finishing the log.
    #[default]
    Started,
    /// Finished.
    Success,
    /// Cancelled.
    Cancelled,
    /// Failed.
    Error,
    /// A status this version doesn't know, kept as written.
    #[serde(untagged)]
    Other(String),
}

/// A whole eval log. In a `.eval` file the header (`header.json`) is this without samples and
/// reductions, which live in their own members.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalLog {
    /// Log schema version.
    #[serde(default = "schema_version")]
    pub version: u32,
    /// Status.
    #[serde(default)]
    pub status: EvalStatus,
    /// What was run.
    pub eval: EvalSpec,
    /// The solver plan.
    #[serde(default)]
    pub plan: EvalPlan,
    /// Scores and metrics, once the eval finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub results: Option<EvalResults>,
    /// Timing and token usage.
    #[serde(default)]
    pub stats: EvalStats,
    /// The error, if the eval failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<EvalError>,
    /// Whether the log was invalidated after the fact.
    #[serde(default)]
    pub invalidated: bool,
    /// Samples in the eval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_samples: Option<u64>,
    /// Tags added to the log.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Metadata added to the log.
    #[serde(default)]
    pub metadata: Map<String, Value>,
    /// Samples (absent when read header-only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub samples: Option<Vec<EvalSample>>,
    /// Per-sample scores after reducing epochs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reductions: Option<Vec<EvalSampleReductions>>,
    /// Fields not modelled here (log_updates, config_updates, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

fn schema_version() -> u32 {
    LOG_SCHEMA_VERSION
}

impl EvalLog {
    /// A started log for `eval` and `plan`, with nothing else filled in.
    pub fn new(eval: EvalSpec, plan: EvalPlan) -> Self {
        Self {
            version: LOG_SCHEMA_VERSION,
            status: EvalStatus::Started,
            eval,
            plan,
            results: None,
            stats: EvalStats::default(),
            error: None,
            invalidated: false,
            total_samples: None,
            tags: Vec::new(),
            metadata: Map::new(),
            samples: None,
            reductions: None,
            extra: Extra::new(),
        }
    }
}

/// What was evaluated: task, model, dataset and config.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalSpec {
    /// The eval set, if the eval ran in one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eval_set_id: Option<String>,
    /// Unique id of this eval.
    #[serde(default)]
    pub eval_id: String,
    /// Id shared by the evals of one run.
    #[serde(default)]
    pub run_id: String,
    /// When the eval was created, such as `2026-12-15T11:46:03+00:00`.
    pub created: String,
    /// Task name, such as `mirage/fake-reviews`.
    pub task: String,
    /// Unique id of the task.
    #[serde(default)]
    pub task_id: String,
    /// Task version (an int or a string).
    #[serde(default = "zero")]
    pub task_version: Value,
    /// The file that defined the task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_file: Option<String>,
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_display_name: Option<String>,
    /// Task attributes.
    #[serde(default)]
    pub task_attribs: Map<String, Value>,
    /// Task arguments.
    #[serde(default)]
    pub task_args: Map<String, Value>,
    /// Task arguments as passed.
    #[serde(default)]
    pub task_args_passed: Map<String, Value>,
    /// Tags.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    /// The dataset.
    #[serde(default)]
    pub dataset: EvalDataset,
    /// The model, such as `anthropic/claude-haiku-5-5`.
    pub model: String,
    /// Generate config for the model.
    #[serde(default)]
    pub model_generate_config: Map<String, Value>,
    /// The model's base URL, if not the provider default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_base_url: Option<String>,
    /// Model arguments.
    #[serde(default)]
    pub model_args: Map<String, Value>,
    /// Models by role (the judge, for one), kept as written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_roles: Option<Value>,
    /// Eval config.
    #[serde(default)]
    pub config: EvalConfig,
    /// The source revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<EvalRevision>,
    /// Package versions.
    #[serde(default)]
    pub packages: IndexMap<String, String>,
    /// Eval metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    /// Scorers, kept as written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scorers: Option<Vec<Value>>,
    /// Fields not modelled here (solver, sandbox, metrics, viewer, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

fn zero() -> Value {
    Value::from(0)
}

impl EvalSpec {
    /// A spec for `task` on `model`, with fresh ids and the current time.
    pub fn new(task: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            eval_set_id: None,
            eval_id: crate::short_uuid(),
            run_id: crate::short_uuid(),
            created: crate::now_utc_seconds(),
            task: task.into(),
            task_id: crate::short_uuid(),
            task_version: zero(),
            task_file: None,
            task_display_name: None,
            task_attribs: Map::new(),
            task_args: Map::new(),
            task_args_passed: Map::new(),
            tags: None,
            dataset: EvalDataset::default(),
            model: model.into(),
            model_generate_config: Map::new(),
            model_base_url: None,
            model_args: Map::new(),
            model_roles: None,
            config: EvalConfig::default(),
            revision: None,
            packages: IndexMap::new(),
            metadata: None,
            scorers: None,
            extra: Extra::new(),
        }
    }

    /// Inspect's file name for this eval's log.
    pub fn log_file_name(&self) -> String {
        crate::log_file_name(&self.created, &self.task, &self.task_id)
    }
}

/// The dataset an eval ran on.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EvalDataset {
    /// Dataset name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Where it was loaded from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// Number of samples.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub samples: Option<u64>,
    /// Sample ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_ids: Option<Vec<SampleId>>,
    /// Whether the samples were shuffled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shuffled: Option<bool>,
    /// Fields not modelled here.
    #[serde(flatten)]
    pub extra: Extra,
}

/// Eval config. Mirage reads `epochs`; the rest is kept as written.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EvalConfig {
    /// Epochs per sample.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epochs: Option<u32>,
    /// Fields not modelled here (fail_on_error, log_samples, limits, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

/// The git revision the eval ran from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalRevision {
    /// Always `git`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The remote URL.
    pub origin: String,
    /// The commit.
    pub commit: String,
    /// Whether the tree had uncommitted changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dirty: Option<bool>,
    /// Fields not modelled here.
    #[serde(flatten)]
    pub extra: Extra,
}

/// The solver plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalPlan {
    /// Plan name.
    #[serde(default = "plan_name")]
    pub name: String,
    /// Solver steps.
    #[serde(default)]
    pub steps: Vec<EvalPlanStep>,
    /// The finishing step, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish: Option<EvalPlanStep>,
    /// Generate config.
    #[serde(default)]
    pub config: Map<String, Value>,
    /// Fields not modelled here.
    #[serde(flatten)]
    pub extra: Extra,
}

fn plan_name() -> String {
    "plan".into()
}

impl Default for EvalPlan {
    fn default() -> Self {
        Self { name: plan_name(), steps: Vec::new(), finish: None, config: Map::new(), extra: Extra::new() }
    }
}

/// One solver in the plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalPlanStep {
    /// Solver name.
    pub solver: String,
    /// Its parameters.
    #[serde(default)]
    pub params: Map<String, Value>,
    /// Fields not modelled here (params_passed, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

/// Scores and metrics over the eval.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EvalResults {
    /// Samples in the eval.
    #[serde(default)]
    pub total_samples: u64,
    /// Samples that completed.
    #[serde(default)]
    pub completed_samples: u64,
    /// One entry per score name (a dict-valued scorer has one per key).
    #[serde(default)]
    pub scores: Vec<EvalScore>,
    /// Results metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    /// Fields not modelled here (headline, early_stopping, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

/// The metrics for one score.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalScore {
    /// Score name (for a dict-valued scorer, the key).
    pub name: String,
    /// The scorer.
    pub scorer: String,
    /// The epoch reducer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reducer: Option<String>,
    /// Samples scored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scored_samples: Option<u64>,
    /// Samples not scored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unscored_samples: Option<u64>,
    /// Scorer parameters.
    #[serde(default)]
    pub params: Map<String, Value>,
    /// Metrics by name.
    #[serde(default)]
    pub metrics: IndexMap<String, EvalMetric>,
    /// Metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    /// Fields not modelled here.
    #[serde(flatten)]
    pub extra: Extra,
}

/// One metric's value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalMetric {
    /// Metric name, such as `mean` or `grouped_tampered`.
    pub name: String,
    /// The value (may be NaN).
    #[serde(with = "nonfinite")]
    pub value: f64,
    /// Metric parameters.
    #[serde(default)]
    pub params: Map<String, Value>,
    /// Metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    /// Fields not modelled here (group, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

impl EvalMetric {
    /// A metric with a name and value.
    pub fn new(name: impl Into<String>, value: f64) -> Self {
        Self { name: name.into(), value, params: Map::new(), metadata: None, extra: Extra::new() }
    }
}

/// Timing and token usage over the eval.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EvalStats {
    /// When the eval started (empty until it does).
    #[serde(default)]
    pub started_at: String,
    /// When it finished.
    #[serde(default)]
    pub completed_at: String,
    /// Token usage by model.
    #[serde(default)]
    pub model_usage: IndexMap<String, ModelUsage>,
    /// Token usage by role.
    #[serde(default)]
    pub role_usage: IndexMap<String, ModelUsage>,
    /// Fields not modelled here (connection_limit_history, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

/// One scorer's per-sample scores after reducing over epochs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalSampleReductions {
    /// The scorer.
    pub scorer: String,
    /// The reducer, such as `mean`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reducer: Option<String>,
    /// One reduced score per sample.
    pub samples: Vec<EvalSampleScore>,
    /// Fields not modelled here.
    #[serde(flatten)]
    pub extra: Extra,
}

/// A reduced score for one sample.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalSampleScore {
    /// The sample.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_id: Option<SampleId>,
    /// The score.
    #[serde(flatten)]
    pub score: Score,
}
