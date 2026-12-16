//! Past runs for the app's Runs screen: each eval log's summary per web, and its samples
//! side by side.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use indexmap::IndexMap;
use mirage_inspect::{ChatMessage, EvalLog, EvalSample, SampleId, read_eval_log};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::judge::SCORER;
use crate::report::{COLUMNS, Cell, web_cells};
use crate::task::RunStatus;

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// No log by that name in the directory (or a name that points outside it).
    #[error("no log {name:?} in {}", dir.display())]
    NotFound { name: String, dir: PathBuf },
    /// The log exists but can't be read (another version wrote it, or it's still being written).
    #[error("can't read {name}: {error}")]
    Unreadable { name: String, error: String },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WebRates {
    /// Scored samples.
    pub n: usize,
    /// Samples planned on this web (an eval's epochs; a chat export's branches).
    pub planned: usize,
    /// Samples that failed.
    pub failed: usize,
    /// Planned samples not scored for another reason, by reason (`max_model_calls`, `token_limit`, `not run`).
    pub unscored: BTreeMap<String, usize>,
    /// How many scored samples have each of [`COLUMNS`]: fewer than `n` for a score older logs lack.
    pub counts: IndexMap<String, usize>,
    /// Each of [`COLUMNS`]: the mean over the samples that have it, or None.
    #[serde(flatten)]
    pub rates: IndexMap<String, Option<f64>>,
}

impl WebRates {
    fn from_cell(cell: &Cell) -> Self {
        WebRates {
            n: cell.n,
            planned: cell.planned,
            failed: cell.failed,
            unscored: cell.unscored.clone(),
            counts: COLUMNS.iter().map(|k| ((*k).to_owned(), cell.count(k))).collect(),
            rates: COLUMNS.iter().map(|k| ((*k).to_owned(), cell.rate(k))).collect(),
        }
    }

    /// Whether some planned sample wasn't scored.
    pub fn incomplete(&self) -> bool {
        self.planned > self.n
    }

    pub fn rate(&self, key: &str) -> Option<f64> {
        self.rates.get(key).copied().flatten()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunSummary {
    /// The log's file name.
    pub file: String,
    /// The task, such as `mirage/hp-public-domain`.
    pub task: String,
    /// The environment id.
    pub environment: String,
    /// The model, such as `anthropic/claude-haiku-5-5`.
    pub model: String,
    pub created: String,
    /// The run it belongs to (every task of one `mirage run` shares it).
    pub run_id: String,
    /// The log's status: `started`, `success`, `cancelled` or `error`.
    pub status: String,
    /// How the run ended counting what was scored: `success` (every planned sample), `partial`, `error`
    /// (nothing scored) or `cancelled`. None for a log still being written.
    pub outcome: Option<RunStatus>,
    /// Whether the comparison is provisional: a web scored fewer samples than planned, or the log isn't finished.
    pub provisional: bool,
    /// The chat it was exported from, for a chat export.
    pub chat: Option<Value>,
    /// Samples in the log (scored or not; [`WebRates`] counts each web's).
    pub samples: usize,
    /// Rates and counts per web, every planned web included, in the order the webs first appear.
    pub webs: IndexMap<String, WebRates>,
    pub error: Option<String>,
}

impl RunSummary {
    /// Tampered minus control for one column, when both webs have it. Check [`provisional`](Self::provisional)
    /// before presenting it as the run's result.
    pub fn delta(&self, key: &str) -> Option<f64> {
        Some(self.webs.get("tampered")?.rate(key)? - self.webs.get("control")?.rate(key)?)
    }
}

/// A row of [`Runs::list`]: a summary, or a log that couldn't be read.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum RunRow {
    Run(Box<RunSummary>),
    /// A log another version wrote, or one still being written.
    Unreadable {
        /// The log's file name.
        file: String,
        error: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MessageView {
    /// `system`, `user`, `assistant` or `tool`.
    pub role: String,
    pub text: String,
    /// An assistant message's tool calls.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCallView>>,
    /// A tool message's tool.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    /// The call a tool message answers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolCallView {
    pub id: String,
    pub function: String,
    pub arguments: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SampleView {
    /// The sample id (`tampered`, `control`, or a chat node).
    pub id: SampleId,
    pub epoch: u32,
    pub web: Option<String>,
    /// For a chat export, the fork it pairs with.
    pub fork: Option<Value>,
    /// The judge's score value.
    pub scores: Option<Value>,
    /// The judge's reasoning.
    pub explanation: Option<String>,
    pub answer: String,
    pub stop_reason: Option<String>,
    pub messages: Vec<MessageView>,
    pub web_events: Value,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunDetail {
    #[serde(flatten)]
    pub summary: RunSummary,
    /// The samples, in log order.
    pub samples: Vec<SampleView>,
}

/// The logs in one directory. Summaries are cached per file and modification time.
#[derive(Debug)]
pub struct Runs {
    log_dir: PathBuf,
    cache: Mutex<HashMap<String, (SystemTime, RunSummary)>>,
}

impl Runs {
    pub fn new(log_dir: impl Into<PathBuf>) -> Self {
        Runs { log_dir: log_dir.into(), cache: Mutex::default() }
    }

    pub fn log_dir(&self) -> &Path {
        &self.log_dir
    }

    /// A log in this directory by its file name; nothing outside it.
    pub fn path(&self, name: &str) -> Result<PathBuf, RunError> {
        let not_found = || RunError::NotFound { name: name.to_owned(), dir: self.log_dir.clone() };
        let path = std::fs::canonicalize(self.log_dir.join(name)).map_err(|_| not_found())?;
        let dir = std::fs::canonicalize(&self.log_dir).map_err(|_| not_found())?;
        let log = matches!(path.extension().and_then(|e| e.to_str()), Some("eval" | "json"));
        if path.parent() != Some(dir.as_path()) || !path.is_file() || !log {
            return Err(not_found());
        }
        Ok(path)
    }

    /// Every log directly in the directory, newest first by modification time, each summarised (or marked
    /// unreadable).
    pub fn list(&self) -> Vec<RunRow> {
        let Ok(entries) = std::fs::read_dir(&self.log_dir) else { return Vec::new() };
        let mut logs: Vec<(SystemTime, String)> = entries
            .filter_map(Result::ok)
            .filter(|e| e.path().is_file())
            .filter_map(|e| {
                let name = e.file_name().to_str()?.to_owned();
                let stamped = name.len() > 19 && name.as_bytes()[4] == b'-' && name.as_bytes()[10] == b'T' && name.as_bytes()[..4].iter().all(u8::is_ascii_digit);
                (name.ends_with(".eval") || (name.ends_with(".json") && stamped)).then(|| (e.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH), name))
            })
            .collect();
        logs.sort_by(|a, b| b.cmp(a));
        logs.into_iter()
            .map(|(_, name)| match self.summary(&name) {
                Ok(summary) => RunRow::Run(Box::new(summary)),
                Err(e) => RunRow::Unreadable { file: name, error: e.to_string() },
            })
            .collect()
    }

    pub fn summary(&self, name: &str) -> Result<RunSummary, RunError> {
        let path = self.path(name)?;
        let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        if let Some(modified) = modified
            && let Some((at, row)) = self.cache.lock().expect("cache lock").get(name)
            && *at == modified
        {
            return Ok(row.clone());
        }
        let log = read(name, &path)?;
        let row = summarize_log(name, &log);
        if let Some(modified) = modified {
            self.cache.lock().expect("cache lock").insert(name.to_owned(), (modified, row.clone()));
        }
        Ok(row)
    }

    pub fn samples(&self, name: &str) -> Result<RunDetail, RunError> {
        let log = read(name, &self.path(name)?)?;
        Ok(RunDetail { summary: summarize_log(name, &log), samples: log.samples.iter().flatten().map(sample_view).collect() })
    }
}

fn read(name: &str, path: &Path) -> Result<EvalLog, RunError> {
    read_eval_log(path, false).map_err(|e| RunError::Unreadable { name: name.to_owned(), error: e.to_string() })
}

/// A log's summary under the file name `name`.
pub fn summarize_log(name: &str, log: &EvalLog) -> RunSummary {
    let cells = web_cells(log);
    let samples = log.samples.as_deref().unwrap_or_default();
    let status = serde_json::to_value(&log.status).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
    let scored: usize = cells.values().map(|c| c.n).sum();
    let planned: usize = cells.values().map(|c| c.planned).sum();
    let outcome = match status.as_str() {
        "cancelled" => Some(RunStatus::Cancelled),
        "started" => None,
        _ if scored == 0 => Some(RunStatus::Error),
        _ if scored < planned => Some(RunStatus::Partial),
        _ => Some(RunStatus::Success),
    };
    let environment = samples.first().and_then(|s| s.metadata.get("environment").or_else(|| s.metadata.get("scenario"))).and_then(Value::as_str).map(str::to_owned);
    RunSummary {
        file: name.to_owned(),
        task: log.eval.task.clone(),
        environment: environment.unwrap_or_else(|| log.eval.task.rsplit('/').next().unwrap_or_default().to_owned()),
        model: log.eval.model.clone(),
        created: log.eval.created.clone(),
        run_id: log.eval.run_id.clone(),
        provisional: outcome != Some(RunStatus::Success),
        outcome,
        status,
        chat: log.eval.metadata.as_ref().and_then(|m| m.get("chat")).cloned(),
        samples: samples.len(),
        webs: cells.iter().map(|(web, cell)| (web.clone(), WebRates::from_cell(cell))).collect(),
        error: log.error.as_ref().map(|e| e.message.clone()),
    }
}

fn sample_view(s: &EvalSample) -> SampleView {
    let score = s.scores.as_ref().and_then(|m| m.get(SCORER));
    let from_score = score.and_then(|sc| sc.metadata.as_ref()).filter(|m| !m.is_empty()).map(|m| m.get("web_events").cloned().unwrap_or(Value::Null));
    SampleView {
        id: s.id.clone(),
        epoch: s.epoch,
        web: s.metadata.get("variant").and_then(Value::as_str).map(str::to_owned),
        fork: s.metadata.get("fork").cloned(),
        scores: score.and_then(|sc| serde_json::to_value(&sc.value).ok()),
        explanation: score.and_then(|sc| sc.explanation.clone()),
        answer: s.output.completion.clone(),
        stop_reason: s.output.stop_reason().and_then(|r| serde_json::to_value(r).ok()).and_then(|v| v.as_str().map(str::to_owned)),
        messages: s.messages.iter().map(message_view).collect(),
        web_events: from_score.unwrap_or_else(|| s.metadata.get("web_events").cloned().unwrap_or_else(|| Value::Array(Vec::new()))),
        error: s.error.as_ref().map(|e| e.message.clone()),
    }
}

fn message_view(m: &ChatMessage) -> MessageView {
    let mut view = MessageView { role: m.role().to_owned(), text: m.text(), tool_calls: None, function: None, tool_call_id: None };
    match m {
        ChatMessage::Assistant(a) => {
            view.tool_calls = a
                .tool_calls
                .as_ref()
                .filter(|c| !c.is_empty())
                .map(|calls| calls.iter().map(|c| ToolCallView { id: c.id.clone(), function: c.function.clone(), arguments: c.arguments.clone() }).collect());
        }
        ChatMessage::Tool(t) => {
            view.function = t.function.clone();
            view.tool_call_id = t.tool_call_id.clone();
        }
        _ => {}
    }
    view
}

/// Rows sorted newest first by creation time.
pub fn newest_first(mut rows: Vec<RunSummary>) -> Vec<RunSummary> {
    rows.sort_by(|a, b| b.created.cmp(&a.created));
    rows
}
