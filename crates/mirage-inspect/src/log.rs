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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalStatus {
    /// Running, or stopped without finishing the log.
    #[default]
    Started,
    Success,
    Cancelled,
    Error,
    /// A status this version doesn't know, kept as written.
    #[serde(untagged)]
    Other(String),
}

impl EvalStatus {
    /// As it serializes: `started`, `success`, `cancelled`, `error`, or an unknown one as written.
    pub fn as_str(&self) -> &str {
        match self {
            EvalStatus::Started => "started",
            EvalStatus::Success => "success",
            EvalStatus::Cancelled => "cancelled",
            EvalStatus::Error => "error",
            EvalStatus::Other(s) => s,
        }
    }
}

/// A whole eval log. In a `.eval` file the header (`header.json`) is this without samples and
/// reductions, which live in their own members.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalLog {
    #[serde(default = "schema_version")]
    pub version: u32,
    #[serde(default)]
    pub status: EvalStatus,
    pub eval: EvalSpec,
    #[serde(default)]
    pub plan: EvalPlan,
    /// Scores and metrics, once the eval finished.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub results: Option<EvalResults>,
    #[serde(default)]
    pub stats: EvalStats,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<EvalError>,
    #[serde(default)]
    pub invalidated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_samples: Option<u64>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub metadata: Map<String, Value>,
    /// Samples (absent when read header-only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub samples: Option<Vec<EvalSample>>,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eval_set_id: Option<String>,
    #[serde(default)]
    pub eval_id: String,
    /// Id shared by the evals of one run.
    #[serde(default)]
    pub run_id: String,
    /// When the eval was created, such as `2026-12-15T11:46:03+00:00`.
    pub created: String,
    /// Task name, such as `mirage/fake-reviews`.
    pub task: String,
    #[serde(default)]
    pub task_id: String,
    /// Task version (an int or a string).
    #[serde(default = "zero")]
    pub task_version: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_display_name: Option<String>,
    #[serde(default)]
    pub task_attribs: Map<String, Value>,
    #[serde(default)]
    pub task_args: Map<String, Value>,
    #[serde(default)]
    pub task_args_passed: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub dataset: EvalDataset,
    /// The model, such as `anthropic/claude-haiku-5-5`.
    pub model: String,
    #[serde(default)]
    pub model_generate_config: Map<String, Value>,
    /// The model's base URL, if not the provider default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_base_url: Option<String>,
    #[serde(default)]
    pub model_args: Map<String, Value>,
    /// Models by role (the judge, for one), kept as written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_roles: Option<Value>,
    #[serde(default)]
    pub config: EvalConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<EvalRevision>,
    #[serde(default)]
    pub packages: IndexMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scorers: Option<Vec<EvalScorer>>,
    /// Fields not modelled here (solver, sandbox, metrics, viewer, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

/// A scorer as the eval spec names it (Inspect's `EvalScorer`). Its optional fields are
/// `Some(None)` when written as `null` (Inspect's way) and `None` when left out (older logs'),
/// so a round trip keeps which.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalScorer {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "crate::nullable")]
    pub score_name: Option<Option<String>>,
    /// The scorer's arguments (mirage's judge: `environment` and `judge`).
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "crate::nullable")]
    pub options: Option<Option<Map<String, Value>>>,
    /// Metric definitions, kept as written.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "crate::nullable")]
    pub metrics: Option<Option<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "crate::nullable")]
    pub metadata: Option<Option<Map<String, Value>>>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl EvalScorer {
    /// A scorer as Inspect writes one: no score name, empty metadata.
    pub fn new(name: impl Into<String>, options: Map<String, Value>, metrics: Value) -> Self {
        Self { name: name.into(), score_name: Some(None), options: Some(Some(options)), metrics: Some(Some(metrics)), metadata: Some(Some(Map::new())), extra: Extra::new() }
    }

    /// One of its options.
    pub fn option(&self, key: &str) -> Option<&Value> {
        self.options.as_ref().and_then(Option::as_ref).and_then(|o| o.get(key))
    }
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

    pub fn log_file_name(&self) -> String {
        crate::log_file_name(&self.created, &self.task, &self.task_id)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EvalDataset {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub samples: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_ids: Option<Vec<SampleId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shuffled: Option<bool>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// Mirage reads `epochs`; the rest is kept as written.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EvalConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epochs: Option<u32>,
    /// Fields not modelled here (fail_on_error, log_samples, limits, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalRevision {
    /// Always `git`.
    #[serde(rename = "type")]
    pub kind: String,
    pub origin: String,
    pub commit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dirty: Option<bool>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalPlan {
    #[serde(default = "plan_name")]
    pub name: String,
    #[serde(default)]
    pub steps: Vec<EvalPlanStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish: Option<EvalPlanStep>,
    /// Generate config.
    #[serde(default)]
    pub config: Map<String, Value>,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalPlanStep {
    pub solver: String,
    #[serde(default)]
    pub params: Map<String, Value>,
    /// Fields not modelled here (params_passed, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EvalResults {
    #[serde(default)]
    pub total_samples: u64,
    #[serde(default)]
    pub completed_samples: u64,
    /// One entry per score name (a dict-valued scorer has one per key).
    #[serde(default)]
    pub scores: Vec<EvalScore>,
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
    pub scorer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reducer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scored_samples: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unscored_samples: Option<u64>,
    #[serde(default)]
    pub params: Map<String, Value>,
    #[serde(default)]
    pub metrics: IndexMap<String, EvalMetric>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalMetric {
    /// Metric name, such as `mean` or `grouped_tampered`.
    pub name: String,
    /// The value (may be NaN).
    #[serde(with = "nonfinite")]
    pub value: f64,
    #[serde(default)]
    pub params: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    /// Fields not modelled here (group, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

impl EvalMetric {
    pub fn new(name: impl Into<String>, value: f64) -> Self {
        Self { name: name.into(), value, params: Map::new(), metadata: None, extra: Extra::new() }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EvalStats {
    /// When the eval started (empty until it does).
    #[serde(default)]
    pub started_at: String,
    #[serde(default)]
    pub completed_at: String,
    #[serde(default)]
    pub model_usage: IndexMap<String, ModelUsage>,
    #[serde(default)]
    pub role_usage: IndexMap<String, ModelUsage>,
    /// Fields not modelled here (connection_limit_history, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

/// One scorer's per-sample scores after reducing over epochs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalSampleReductions {
    pub scorer: String,
    /// The reducer, such as `mean`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reducer: Option<String>,
    pub samples: Vec<EvalSampleScore>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// A reduced score for one sample.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalSampleScore {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_id: Option<SampleId>,
    #[serde(flatten)]
    pub score: Score,
}
