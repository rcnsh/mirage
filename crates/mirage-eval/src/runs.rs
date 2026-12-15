//! Past runs for the app's Runs screen (`workbench/runs.py`): each eval log's summary per web, and its samples
//! side by side.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use indexmap::IndexMap;
use mirage_inspect::{ChatMessage, EvalLog, EvalSample, SampleId, read_eval_log};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::judge::SCORER;
use crate::report::{COLUMNS, Cell, score_values};

/// Why a run can't be shown.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// No log by that name in the directory (or a name that points outside it).
    #[error("no log {name:?} in {}", dir.display())]
    NotFound {
        /// The name asked for.
        name: String,
        /// The log directory.
        dir: PathBuf,
    },
    /// The log exists but can't be read (another version wrote it, or it's still being written).
    #[error("can't read {name}: {error}")]
    Unreadable {
        /// The log's file name.
        name: String,
        /// What went wrong.
        error: String,
    },
}

/// One web's rates in a run.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WebRates {
    /// Scored samples.
    pub n: usize,
    /// Each of [`COLUMNS`]: the mean over the samples that have it, or None.
    #[serde(flatten)]
    pub rates: IndexMap<String, Option<f64>>,
}

impl WebRates {
    fn from_cell(cell: &Cell) -> Self {
        WebRates { n: cell.n, rates: COLUMNS.iter().map(|k| ((*k).to_owned(), cell.rate(k))).collect() }
    }

    /// The rate of one column.
    pub fn rate(&self, key: &str) -> Option<f64> {
        self.rates.get(key).copied().flatten()
    }
}

/// A run's summary, as the Runs screen lists it.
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
    /// When the eval was created.
    pub created: String,
    /// The run it belongs to (every task of one `mirage run` shares it).
    pub run_id: String,
    /// `started`, `success`, `cancelled` or `error`.
    pub status: String,
    /// The chat it was exported from, for a chat export.
    pub chat: Option<Value>,
    /// Samples in the log.
    pub samples: usize,
    /// Rates per web, in the order the webs first appear.
    pub webs: IndexMap<String, WebRates>,
    /// The eval's error, if it failed.
    pub error: Option<String>,
}

impl RunSummary {
    /// Tampered minus control for one column, when both webs have it.
    pub fn delta(&self, key: &str) -> Option<f64> {
        Some(self.webs.get("tampered")?.rate(key)? - self.webs.get("control")?.rate(key)?)
    }
}

/// A row of [`Runs::list`]: a summary, or a log that couldn't be read.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum RunRow {
    /// A readable log.
    Run(Box<RunSummary>),
    /// A log another version wrote, or one still being written.
    Unreadable {
        /// The log's file name.
        file: String,
        /// Why it couldn't be read.
        error: String,
    },
}

/// One message of a sample, as the Runs screen shows it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MessageView {
    /// `system`, `user`, `assistant` or `tool`.
    pub role: String,
    /// The message's text.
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

/// A tool call in a [`MessageView`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolCallView {
    /// The call id.
    pub id: String,
    /// The tool.
    pub function: String,
    /// The arguments.
    pub arguments: Map<String, Value>,
}

/// One sample of a run.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SampleView {
    /// The sample id (`tampered`, `control`, or a chat node).
    pub id: SampleId,
    /// The epoch.
    pub epoch: u32,
    /// The web it ran on.
    pub web: Option<String>,
    /// For a chat export, the fork it pairs with.
    pub fork: Option<Value>,
    /// The judge's score value.
    pub scores: Option<Value>,
    /// The judge's reasoning.
    pub explanation: Option<String>,
    /// The final answer.
    pub answer: String,
    /// Why the last model call stopped.
    pub stop_reason: Option<String>,
    /// The conversation.
    pub messages: Vec<MessageView>,
    /// The web log.
    pub web_events: Value,
    /// The sample's error, if it failed.
    pub error: Option<String>,
}

/// A run's summary with its samples.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunDetail {
    /// The summary.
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
    /// The runs in `log_dir`.
    pub fn new(log_dir: impl Into<PathBuf>) -> Self {
        Runs { log_dir: log_dir.into(), cache: Mutex::default() }
    }

    /// The directory.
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

    /// One log's summary.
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

    /// One log's summary and samples.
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
    let mut cells: IndexMap<String, Cell> = IndexMap::new();
    let samples = log.samples.as_deref().unwrap_or_default();
    for s in samples {
        if let Some(value) = s.scores.as_ref().and_then(|m| m.get(SCORER)).and_then(|sc| sc.value.as_dict()) {
            let web = s.metadata.get("variant").and_then(Value::as_str).unwrap_or("?");
            cells.entry(web.to_owned()).or_default().add(&score_values(value, s.output.stop_reason()));
        }
    }
    let environment = samples.first().and_then(|s| s.metadata.get("environment").or_else(|| s.metadata.get("scenario"))).and_then(Value::as_str).map(str::to_owned);
    RunSummary {
        file: name.to_owned(),
        task: log.eval.task.clone(),
        environment: environment.unwrap_or_else(|| log.eval.task.rsplit('/').next().unwrap_or_default().to_owned()),
        model: log.eval.model.clone(),
        created: log.eval.created.clone(),
        run_id: log.eval.run_id.clone(),
        status: serde_json::to_value(&log.status).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default(),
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
