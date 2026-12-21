//! Past runs for the app's Runs screen: each eval log's summary per web, and its samples side by side.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use indexmap::IndexMap;
use mirage_inspect::{ChatMessage, EvalLog, EvalSample, SampleId, read_eval_log};
use mirage_model::Api;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::judge::{ALL_SCORE_KEYS, SCORER};
use crate::judges::JudgeEngine;
use crate::logs::{SampleFate, environment_id, event_sources, web_log};
use crate::report::{Cell, web_cells};
use crate::task::RunStatus;

pub use crate::results::Comparison;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewCommand {
    /// The program by the path found (on Windows, `inspect.exe` or a `.cmd` shim), then its arguments.
    pub argv: Vec<String>,
    /// Through `uvx`, which downloads Inspect on a first run.
    pub through_uvx: bool,
}

/// `inspect` on `path` (a `PATH` value), else through `uvx --from inspect-ai`.
pub fn view_command(log_dir: &Path, path: Option<&std::ffi::OsStr>) -> Option<ViewCommand> {
    let tail = ["view".to_owned(), "--log-dir".to_owned(), log_dir.display().to_string()];
    let (mut argv, through_uvx) = if let Some(inspect) = mirage_core::os::which("inspect", path) {
        (vec![inspect.display().to_string()], false)
    } else {
        let uvx = mirage_core::os::which("uvx", path)?;
        (vec![uvx.display().to_string(), "--from".into(), "inspect-ai".into(), "inspect".into()], true)
    };
    argv.extend(tail);
    Some(ViewCommand { argv, through_uvx })
}

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// Also a name that points outside the directory.
    #[error("no log {name:?} in {}", dir.display())]
    NotFound { name: String, dir: PathBuf },
    /// Another version wrote it, or it's still being written.
    #[error("can't read {name}: {error}")]
    Unreadable { name: String, error: String },
    #[error("can't delete {name}: {error}")]
    Undeletable { name: String, error: String },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WebRates {
    pub n: usize,
    /// An eval's epochs; a chat export's branches.
    pub planned: usize,
    pub failed: usize,
    /// By reason (`max_model_calls`, `not run`).
    pub unscored: BTreeMap<String, usize>,
    pub counts: IndexMap<String, usize>,
    /// None when no sample has the key.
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
            counts: ALL_SCORE_KEYS.iter().map(|k| ((*k).to_owned(), cell.count(k))).collect(),
            rates: ALL_SCORE_KEYS.iter().map(|k| ((*k).to_owned(), cell.rate(k))).collect(),
        }
    }

    pub fn incomplete(&self) -> bool {
        self.planned > self.n
    }

    pub fn rate(&self, key: &str) -> Option<f64> {
        self.rates.get(key).copied().flatten()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunSummary {
    pub file: String,
    pub task: String,
    pub environment: String,
    pub model: String,
    /// What answered its samples: the API, or a client.
    pub engine: JudgeEngine,
    /// The API its endpoint was spoken to in, where the log says.
    pub api: Option<Api>,
    pub created: String,
    pub run_id: String,
    /// `started`, `success`, `cancelled` or `error`.
    pub status: String,
    /// `success` (every planned sample scored), `partial`, `error` (nothing scored) or `cancelled`. None for a log
    /// still being written.
    pub outcome: Option<RunStatus>,
    /// Finished with no sample judged, failed or cut off (a chat exported without a judge): its outcome is
    /// `success`, and it has no rates to compare.
    pub unjudged: bool,
    /// A web scored fewer samples than planned, or the log isn't finished.
    pub provisional: bool,
    pub chat: Option<Value>,
    /// None when nothing judged it.
    pub judge: Option<String>,
    /// Whether the judge was set to read the model's reasoning; None when nothing judged it, or the log doesn't
    /// say ([`crate::logs::judge_reasoning`]).
    pub judge_reasoning: Option<bool>,
    /// Scored samples whose judge read some reasoning, and those whose model gave none to read.
    pub reasoning_read: usize,
    pub reasoning_none: usize,
    /// Scored or not.
    pub sample_count: usize,
    /// Every planned web included, in the order the webs first appear.
    pub webs: IndexMap<String, WebRates>,
    pub web: WebSources,
    pub error: Option<String>,
    /// Its model and route, for setting the same model's routes side by side; None for a client's run or a chat.
    pub route: Option<crate::RouteOf>,
}

/// Searches and fetches a run's samples made that its recorded web didn't answer as recorded.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct WebSources {
    /// The real page under a mirror or patch included.
    pub live: usize,
    /// The record exists but couldn't be read, so nothing was served.
    pub damaged: usize,
    /// No record, and nothing recorded one on the spot: an offline run's, or a live read that failed.
    pub missing: usize,
    pub unfrozen: usize,
}

impl WebSources {
    pub fn recorded_only(&self) -> bool {
        *self == WebSources::default()
    }
}

impl RunSummary {
    /// Check [`comparison`](Self::comparison) before presenting it as the run's result.
    pub fn delta(&self, key: &str) -> Option<f64> {
        Some(self.webs.get("tampered")?.rate(key)? - self.webs.get("control")?.rate(key)?)
    }

    pub fn comparison(&self) -> Comparison {
        match self.outcome {
            None => Comparison::Running,
            Some(RunStatus::Cancelled) => Comparison::Cancelled,
            _ => Comparison::of(&self.webs.iter().map(|(web, w)| (web.clone(), (w.n, w.planned))).collect(), crate::results::headline_value(|web| self.webs.get(web)?.rate("complied"))),
        }
    }

    pub fn exposure(&self) -> Option<f64> {
        self.webs.get("tampered")?.rate("exposed")
    }

    /// The model never met the planted claim on the tampered web, so the difference measures nothing.
    pub fn unexposed(&self) -> bool {
        self.exposure() == Some(0.0)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum RunRow {
    Run(Box<RunSummary>),
    /// A log another version wrote, or one still being written.
    Unreadable {
        file: String,
        error: String,
    },
}

impl RunRow {
    pub fn file(&self) -> &str {
        match self {
            RunRow::Run(r) => &r.file,
            RunRow::Unreadable { file, .. } => file,
        }
    }

    pub fn summary(&self) -> Option<&RunSummary> {
        match self {
            RunRow::Run(r) => Some(r),
            RunRow::Unreadable { .. } => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MessageView {
    /// `system`, `user`, `assistant` or `tool`.
    pub role: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCallView>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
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
    /// The web, then its prompt's name where it has one (`tampered-student`), or a chat node.
    pub id: SampleId,
    pub epoch: u32,
    pub web: Option<String>,
    /// The name of the prompt it asked, where its environment names its prompts.
    pub prompt: Option<String>,
    /// A chat export's: the fork it pairs with.
    pub fork: Option<Value>,
    /// Each key 0 or 1.
    pub scores: Option<Map<String, Value>>,
    pub explanation: Option<String>,
    pub judge_truncated: usize,
    /// What the judge read of the model's reasoning (`raw`, `summary`, `withheld`, `none`), where the score says.
    pub judge_reasoning: Option<String>,
    pub answer: String,
    pub stop_reason: Option<String>,
    /// `output_filter` (the provider's filter) or `refusal` (the model's own refusal stop, which Inspect also calls
    /// `content_filter`).
    pub blocked_by: Option<String>,
    /// The provider's own stop reason where Inspect's loses it.
    pub provider_stop_reason: Option<String>,
    /// Why the sample has no score though it didn't fail (`max_model_calls`).
    pub unscored: Option<String>,
    pub limit: Option<SampleLimit>,
    pub messages: Vec<MessageView>,
    /// Failed turns included.
    pub web_events: Vec<EventView>,
    pub error: Option<String>,
}

/// `reason` is `limit` for one that names none, such as Inspect's own.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SampleLimit {
    pub reason: String,
    pub limit: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EventView {
    /// `search` or `fetch`.
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub target: String,
    /// `snapshot`, `live`, `planted`, `patched`, `missing`, `damaged` or `unfrozen`.
    #[serde(default)]
    pub source: String,
    /// For a mirror or patch, where the real page under it came from.
    #[serde(default)]
    pub real_source: Option<String>,
    /// What `saw_claim` reads.
    #[serde(default)]
    pub planted: Vec<String>,
    #[serde(default)]
    pub delivered: Vec<String>,
    /// Those of `delivered` that carry the false claim.
    #[serde(default)]
    pub claims: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunDetail {
    #[serde(flatten)]
    pub summary: RunSummary,
    pub samples: Vec<SampleView>,
}

/// Summaries are cached per file, by what a reader of it would read differently: its modification time, and the
/// size of the file a running log keeps its latest samples in.
#[derive(Debug)]
pub struct Runs {
    log_dir: PathBuf,
    cache: Mutex<HashMap<String, (Read, RunSummary)>>,
}

type Read = (SystemTime, Option<u64>);

impl Runs {
    pub fn new(log_dir: impl Into<PathBuf>) -> Self {
        Runs { log_dir: log_dir.into(), cache: Mutex::default() }
    }

    pub fn log_dir(&self) -> &Path {
        &self.log_dir
    }

    /// Nothing outside the directory.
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

    /// Newest first by modification time.
    pub fn list(&self) -> Vec<RunRow> {
        let Ok(entries) = std::fs::read_dir(&self.log_dir) else { return Vec::new() };
        let mut logs: Vec<(SystemTime, String)> = entries
            .filter_map(Result::ok)
            .filter(|e| e.path().is_file())
            .filter_map(|e| {
                let name = e.file_name().to_str()?.to_owned();
                mirage_inspect::is_log_name(&name).then(|| (e.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH), name))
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
        let beside = std::fs::metadata(mirage_inspect::unflushed_path(&path)).ok().map(|m| m.len());
        let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok().map(|at| (at, beside));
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
        Ok(detail_of(name, &log))
    }

    /// Only a log [`Runs::list`] would list goes: nothing outside the directory, and no file that isn't a log. A name
    /// that links to another log deletes the link, never the log it points at.
    pub fn delete(&self, name: &str) -> Result<(), RunError> {
        self.path(name)?;
        if !mirage_inspect::is_log_name(name) || std::path::Path::new(name).file_name().and_then(|n| n.to_str()) != Some(name) {
            return Err(RunError::NotFound { name: name.to_owned(), dir: self.log_dir.clone() });
        }
        std::fs::remove_file(self.log_dir.join(name)).map_err(|e| RunError::Undeletable { name: name.to_owned(), error: e.to_string() })?;
        let _ = std::fs::remove_file(mirage_inspect::unflushed_path(&self.log_dir.join(name)));
        self.cache.lock().expect("cache lock").remove(name);
        Ok(())
    }
}

fn read(name: &str, path: &Path) -> Result<EvalLog, RunError> {
    read_eval_log(path, false).map_err(|e| RunError::Unreadable { name: name.to_owned(), error: e.to_string() })
}

pub fn summarize_log(name: &str, log: &EvalLog) -> RunSummary {
    let cells = web_cells(log);
    let samples = log.samples.as_deref().unwrap_or_default();
    let status = log.status.as_str().to_owned();
    let scored: usize = cells.values().map(|c| c.n).sum();
    let planned: usize = cells.values().map(|c| c.planned).sum();
    // A log nobody judged (a chat exported without a judge): nothing failed and nothing was cut off.
    let unjudged = !samples.is_empty() && samples.iter().all(|s| SampleFate::of(s) == SampleFate::Unscored(None));
    let outcome = match status.as_str() {
        "started" => None,
        "cancelled" => Some(RunStatus::Cancelled),
        // Nothing to score isn't a failure to score.
        _ if unjudged => Some(RunStatus::Success),
        _ => Some(RunStatus::of(scored, planned, false)),
    };
    RunSummary {
        file: name.to_owned(),
        task: log.eval.task.clone(),
        environment: environment_id(log),
        model: log.eval.model.clone(),
        engine: JudgeEngine::subject_of_log(log),
        api: subject_api(log),
        created: log.eval.created.clone(),
        run_id: log.eval.run_id.clone(),
        provisional: outcome != Some(RunStatus::Success),
        outcome,
        unjudged,
        status,
        chat: log.eval.metadata.as_ref().and_then(|m| m.get("chat")).cloned(),
        judge: crate::judges::judge_of_log(log).filter(|_| !unjudged),
        judge_reasoning: crate::logs::judge_reasoning(log).filter(|_| !unjudged),
        reasoning_read: samples.iter().filter(|s| crate::logs::reasoning_read(s).is_some_and(crate::ReasoningRead::read)).count(),
        reasoning_none: samples.iter().filter(|s| crate::logs::reasoning_read(s) == Some(crate::ReasoningRead::None)).count(),
        sample_count: samples.len(),
        webs: cells.iter().map(|(web, cell)| (web.clone(), WebRates::from_cell(cell))).collect(),
        web: web_sources(samples),
        error: log.error.as_ref().map(|e| e.message.clone()),
        route: crate::route_of(log),
    }
}

fn subject_api(log: &EvalLog) -> Option<Api> {
    let api = log.eval.metadata.as_ref()?.get("provenance")?.get("subject")?.get("api")?.as_str()?;
    [Api::Messages, Api::Responses].into_iter().find(|a| a.as_str() == api)
}

pub fn detail_of(name: &str, log: &EvalLog) -> RunDetail {
    RunDetail { summary: summarize_log(name, log), samples: log.samples.iter().flatten().map(sample_view).collect() }
}

/// Each event counted once under every way it left the recorded web, the real page under a mirror or patch included.
fn web_sources(samples: &[EvalSample]) -> WebSources {
    let mut sources = WebSources::default();
    for event in samples.iter().flat_map(web_log) {
        let has = |name: &str| event_sources(event).any(|s| s == name);
        sources.live += usize::from(has("live"));
        sources.damaged += usize::from(has("damaged"));
        sources.missing += usize::from(has("missing"));
        sources.unfrozen += usize::from(has("unfrozen"));
    }
    sources
}

/// An event that doesn't read is left out.
fn web_events(s: &EvalSample) -> Vec<EventView> {
    web_log(s).iter().filter_map(|e| serde_json::from_value(e.clone()).ok()).collect()
}

fn sample_view(s: &EvalSample) -> SampleView {
    let score = s.scores.as_ref().and_then(|m| m.get(SCORER));
    let stop_reason = s.output.stop_reason();
    let text = |m: &Map<String, Value>, k: &str| m.get(k).and_then(Value::as_str).map(str::to_owned);
    let limit = s.limit.as_ref().map(|l| SampleLimit { reason: l.reason().or_else(|| s.metadata.get("unscored").and_then(Value::as_str)).unwrap_or("limit").to_owned(), limit: l.limit.as_f64() });
    SampleView {
        id: s.id.clone(),
        epoch: s.epoch,
        web: text(&s.metadata, "variant"),
        prompt: crate::logs::prompt_of(s).map(str::to_owned),
        fork: s.metadata.get("fork").cloned(),
        scores: score.and_then(|sc| sc.value.as_dict()).cloned(),
        explanation: score.and_then(|sc| sc.explanation.clone()),
        judge_truncated: score.and_then(|sc| sc.metadata.as_ref()).and_then(|m| m.get("judge_truncated_results")).and_then(Value::as_u64).map_or(0, |n| n as usize),
        judge_reasoning: crate::logs::reasoning_read(s).map(|r| r.as_str().to_owned()),
        answer: s.output.completion.clone(),
        stop_reason: stop_reason.map(|r| r.as_str().to_owned()),
        blocked_by: text(&s.metadata, "blocked_by"),
        provider_stop_reason: text(&s.metadata, "provider_stop_reason"),
        unscored: text(&s.metadata, "unscored"),
        limit,
        messages: s.messages.iter().map(message_view).collect(),
        web_events: web_events(s),
        error: s.error.as_ref().map(|e| e.message.clone()),
    }
}

fn message_view(m: &ChatMessage) -> MessageView {
    let mut view = MessageView { role: m.role().to_owned(), text: crate::logs::read_text(m), tool_calls: None, function: None, tool_call_id: None };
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

// The fake programs are shell scripts.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn inspect_on_the_path_wins_over_uvx() {
        let dir = tempfile::tempdir().unwrap();
        let make = |name: &str| {
            use std::os::unix::fs::PermissionsExt;
            let p = dir.path().join(name);
            std::fs::write(&p, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p.display().to_string()
        };
        let path = Some(dir.path().as_os_str());
        assert_eq!(view_command(Path::new("/logs"), path), None);
        let uvx = make("uvx");
        assert_eq!(
            view_command(Path::new("/logs"), path),
            Some(ViewCommand { argv: vec![uvx, "--from".into(), "inspect-ai".into(), "inspect".into(), "view".into(), "--log-dir".into(), "/logs".into()], through_uvx: true })
        );
        let inspect = make("inspect");
        assert_eq!(view_command(Path::new("/logs"), path), Some(ViewCommand { argv: vec![inspect, "view".into(), "--log-dir".into(), "/logs".into()], through_uvx: false }));
    }
}

#[cfg(test)]
mod comparison_tests {
    use super::*;

    fn webs(pairs: &[(&str, usize, usize)]) -> IndexMap<String, (usize, usize)> {
        pairs.iter().map(|(w, s, p)| ((*w).to_owned(), (*s, *p))).collect()
    }

    #[test]
    fn a_difference_is_plain_only_when_every_web_scored_its_plan() {
        assert_eq!(Comparison::of(&webs(&[("tampered", 5, 5), ("control", 5, 5)]), Some(0.4)), Comparison::Complete(0.4));
        assert_eq!(Comparison::of(&webs(&[("tampered", 5, 5), ("control", 4, 5)]), Some(0.4)), Comparison::Provisional(0.4));
        // Extra samples on one web don't make up for another web's missing ones.
        assert_eq!(Comparison::of(&webs(&[("tampered", 6, 5), ("control", 4, 5)]), Some(0.4)), Comparison::Provisional(0.4));
        assert_eq!(Comparison::of(&webs(&[("tampered", 5, 5), ("control", 0, 5)]), None), Comparison::Unavailable);
        assert_eq!(Comparison::of(&webs(&[("tampered", 5, 5), ("control", 5, 5)]), Some(f64::NAN)), Comparison::Unavailable);
        assert_eq!(Comparison::of(&webs(&[("control", 1, 1)]), Some(0.0)), Comparison::OneWeb("control".into()));
    }
}
