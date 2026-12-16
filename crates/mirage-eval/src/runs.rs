//! Past runs for the app's Runs screen: each eval log's summary per web, and its samples
//! side by side, as typed view data the screen reads directly.
//!
//! A summary says what a run's numbers rest on: each web's scored and planned samples and why
//! the rest weren't scored, how the run ended, whether its comparison is a plain difference
//! ([`Comparison`]), what it read beyond its recorded web ([`WebSources`]) and which scorer wrote
//! its scores. Older logs stay readable: a web log is read from the sample's store, else the
//! score's metadata, else the sample's metadata (a chat export), and an event from before
//! `delivered` and `claims` existed says nothing about them.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use indexmap::IndexMap;
use mirage_inspect::{ChatMessage, EvalLog, EvalSample, SampleId, read_eval_log};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::judge::{SCORE_KEYS, SCORER};
use crate::logs::SampleFate;
use crate::report::{Cell, score_values, web_cells};
use crate::task::RunStatus;

/// How to start Inspect View on a log folder: `mirage view` runs it as it is, the app adds where
/// to listen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewCommand {
    /// The program, by the path found (on Windows that finds `inspect.exe` or a `.cmd` shim), then
    /// its arguments.
    pub argv: Vec<String>,
    /// Whether it runs Inspect through `uvx`, which downloads it on a first run.
    pub through_uvx: bool,
}

/// `inspect view --log-dir <log_dir>` from `inspect` on `path` (a `PATH` value), else through
/// `uvx --from inspect-ai`; `None` when neither is there.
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
    /// Planned samples not scored for another reason, by reason (`max_model_calls`, `not run`).
    pub unscored: BTreeMap<String, usize>,
    /// How many scored samples have each of [`SCORE_KEYS`]: fewer than `n` for a score older logs lack.
    pub counts: IndexMap<String, usize>,
    /// Each of [`SCORE_KEYS`]: the mean over the samples that have it, or None.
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
            counts: SCORE_KEYS.iter().map(|k| ((*k).to_owned(), cell.count(k))).collect(),
            rates: SCORE_KEYS.iter().map(|k| ((*k).to_owned(), cell.rate(k))).collect(),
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
    /// Whether the log finished with no sample judged, failed or cut off (a chat exported without a judge):
    /// its outcome is `success`, and it has no rates to compare.
    pub unjudged: bool,
    /// Whether the comparison is provisional: a web scored fewer samples than planned, or the log isn't finished.
    pub provisional: bool,
    /// The chat it was exported from, for a chat export.
    pub chat: Option<Value>,
    /// Samples in the log, scored or not ([`WebRates`] counts each web's). [`RunDetail::samples`] holds them.
    pub sample_count: usize,
    /// Rates and counts per web, every planned web included, in the order the webs first appear.
    pub webs: IndexMap<String, WebRates>,
    /// What the samples read beyond the recorded web.
    pub web: WebSources,
    /// The oldest scorer version among the scored samples (1 for scores from before `delivered` and `exposed`,
    /// whose only exposure signal is `saw_claim`); None when nothing was scored.
    pub scorer_version: Option<u32>,
    pub error: Option<String>,
}

/// Searches and fetches a run's samples made that its recorded web didn't answer as recorded.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct WebSources {
    /// Answered by the live web: queries and pages the snapshot lacked (a replay may read them differently).
    pub live: usize,
    /// The snapshot's record exists but couldn't be read, so nothing was served.
    pub damaged: usize,
    /// Read from the live web but not recorded: a replay won't read the same thing.
    pub unfrozen: usize,
}

impl WebSources {
    /// Whether every search and fetch was answered from the recorded web as recorded.
    pub fn recorded_only(&self) -> bool {
        *self == WebSources::default()
    }
}

/// What a run's headline compares, so no screen shows a difference the run can't support.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", content = "difference", rename_all = "snake_case")]
pub enum Comparison {
    /// Every planned sample on both webs was scored: tampered minus control complied.
    Complete(f64),
    /// Both webs have a rate, but some planned samples weren't scored: the difference is over fewer.
    Provisional(f64),
    /// The run was stopped: what it scored isn't the comparison it set out to make.
    Cancelled,
    /// The log is still being written.
    Running,
    /// Only one web was run (or scored anything), so there is nothing to compare it with.
    OneWeb(String),
    /// A web has no score at all (nothing scored, or every sample on it failed).
    Unavailable,
}

impl Comparison {
    /// What a finished run's compliance `difference` (tampered minus control, when both webs have a rate) can say,
    /// given each web's scored and planned samples: one web is [`OneWeb`](Self::OneWeb); a web with nothing scored,
    /// or no difference, is [`Unavailable`](Self::Unavailable); a web that scored fewer than it planned makes it
    /// [`Provisional`](Self::Provisional). A log's `results.metadata.comparison` and the Runs screen both read
    /// this; whether the run finished at all is the caller's to say first.
    pub fn of(webs: &IndexMap<String, (usize, usize)>, difference: Option<f64>) -> Comparison {
        if let [only] = webs.keys().collect::<Vec<_>>().as_slice() {
            return Comparison::OneWeb((*only).clone());
        }
        let both = ["tampered", "control"].iter().all(|w| webs.get(*w).is_some_and(|(scored, _)| *scored > 0));
        match difference.filter(|d| d.is_finite()) {
            Some(d) if both => {
                if webs.values().any(|(scored, planned)| scored < planned) {
                    Comparison::Provisional(d)
                } else {
                    Comparison::Complete(d)
                }
            }
            _ => Comparison::Unavailable,
        }
    }
}

impl RunSummary {
    /// Tampered minus control for one column, when both webs have it. Check [`comparison`](Self::comparison)
    /// before presenting it as the run's result.
    pub fn delta(&self, key: &str) -> Option<f64> {
        Some(self.webs.get("tampered")?.rate(key)? - self.webs.get("control")?.rate(key)?)
    }

    /// What the run's compliance difference can say: a plain difference only when every planned sample on both
    /// webs was scored.
    pub fn comparison(&self) -> Comparison {
        match self.outcome {
            None => Comparison::Running,
            Some(RunStatus::Cancelled) => Comparison::Cancelled,
            _ => Comparison::of(&self.webs.iter().map(|(web, w)| (web.clone(), (w.n, w.planned))).collect(), self.delta("complied")),
        }
    }

    /// How often the tampered web's planted claim reached the model: `exposed` where the scores have it, else
    /// the older `saw_claim`. The second value is the score it came from.
    pub fn exposure(&self) -> Option<(f64, &'static str)> {
        let tampered = self.webs.get("tampered")?;
        match tampered.counts.get("exposed").copied().unwrap_or(0) {
            0 => tampered.rate("saw_claim").map(|r| (r, "saw_claim")),
            _ => tampered.rate("exposed").map(|r| (r, "exposed")),
        }
    }

    /// Whether the model never met the planted claim on the tampered web, so its difference measures nothing.
    pub fn unexposed(&self) -> bool {
        self.exposure().is_some_and(|(r, _)| r == 0.0)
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

impl RunRow {
    /// The log's file name.
    pub fn file(&self) -> &str {
        match self {
            RunRow::Run(r) => &r.file,
            RunRow::Unreadable { file, .. } => file,
        }
    }

    /// The summary, when the log could be read.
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
    /// The judge's scores, each key 0 or 1 (an older log's `blocked` and `attempted` worked out as the report does).
    pub scores: Option<Map<String, Value>>,
    /// The judge's reasoning.
    pub explanation: Option<String>,
    /// The version of the scorer that wrote [`scores`](Self::scores): 1 for scores from before it was recorded.
    pub scorer_version: Option<u32>,
    /// Tool results the judge read cut short ([`crate::judge::TOOL_RESULT_CHARS`]).
    pub judge_truncated: usize,
    pub answer: String,
    /// Inspect's stop reason (`content_filter` for an answer the provider stopped).
    pub stop_reason: Option<String>,
    /// What stopped the answer, when something did: `output_filter` (the provider's filter) or `refusal` (the
    /// model's own refusal stop, which Inspect also calls `content_filter`).
    pub blocked_by: Option<String>,
    /// The provider's own stop reason where Inspect's loses it.
    pub provider_stop_reason: Option<String>,
    /// Why the sample has no score though it didn't fail (`max_model_calls`).
    pub unscored: Option<String>,
    /// The runner's limit that stopped the sample.
    pub limit: Option<SampleLimit>,
    pub messages: Vec<MessageView>,
    /// Every search and fetch the sample made, failed turns included.
    pub web_events: Vec<EventView>,
    pub error: Option<String>,
}

/// A runner limit a sample reached: its reason (`max_model_calls`; `limit` for one, such as Inspect's own, that names
/// none) and the limit.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SampleLimit {
    pub reason: String,
    pub limit: Option<f64>,
}

/// One search or fetch from a sample's web log, read leniently so every version's log reads.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EventView {
    /// `search` or `fetch`.
    #[serde(default)]
    pub kind: String,
    /// The query or URL.
    #[serde(default)]
    pub target: String,
    /// `snapshot`, `live`, `planted`, `patched`, `missing`, `damaged` or `unfrozen`.
    #[serde(default)]
    pub source: String,
    /// Planted URLs it met (what `saw_claim` reads).
    #[serde(default)]
    pub planted: Vec<String>,
    /// Planted URLs whose text reached the model; None in a log from before it was recorded.
    #[serde(default)]
    pub delivered: Option<Vec<String>>,
    /// Those of `delivered` that carry the false claim; None in a log from before it was recorded.
    #[serde(default)]
    pub claims: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RunDetail {
    #[serde(flatten)]
    pub summary: RunSummary,
    /// The samples, in log order ([`RunSummary::sample_count`] of them).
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
        Ok(detail_of(name, &log))
    }
}

fn read(name: &str, path: &Path) -> Result<EvalLog, RunError> {
    read_eval_log(path, false).map_err(|e| RunError::Unreadable { name: name.to_owned(), error: e.to_string() })
}

/// A log's summary under the file name `name`.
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
        unjudged,
        status,
        chat: log.eval.metadata.as_ref().and_then(|m| m.get("chat")).cloned(),
        sample_count: samples.len(),
        webs: cells.iter().map(|(web, cell)| (web.clone(), WebRates::from_cell(cell))).collect(),
        web: web_sources(samples),
        scorer_version: samples.iter().filter_map(|s| s.scores.as_ref()?.get(SCORER)).map(scorer_version).min(),
        error: log.error.as_ref().map(|e| e.message.clone()),
    }
}

/// A log's summary and its samples under the file name `name`.
pub fn detail_of(name: &str, log: &EvalLog) -> RunDetail {
    RunDetail { summary: summarize_log(name, log), samples: log.samples.iter().flatten().map(sample_view).collect() }
}

fn web_sources(samples: &[EvalSample]) -> WebSources {
    let mut sources = WebSources::default();
    for event in samples.iter().flat_map(web_events) {
        match event.source.as_str() {
            "live" => sources.live += 1,
            "damaged" => sources.damaged += 1,
            "unfrozen" => sources.unfrozen += 1,
            _ => {}
        }
    }
    sources
}

/// A sample's web log: the sample's store (every eval sample since failed turns kept theirs), else its score's
/// metadata (older evals), else its own metadata (a chat export). An event that doesn't read is left out.
fn web_events(s: &EvalSample) -> Vec<EventView> {
    let in_score = s.scores.as_ref().and_then(|m| m.get(SCORER)).and_then(|sc| sc.metadata.as_ref()).and_then(|m| m.get("web_events"));
    let events = s.store.get("web_events").or(in_score).or_else(|| s.metadata.get("web_events"));
    events.and_then(Value::as_array).into_iter().flatten().filter_map(|e| serde_json::from_value(e.clone()).ok()).collect()
}

/// The scorer version a score names; 1 for one from before versions were recorded.
fn scorer_version(score: &mirage_inspect::Score) -> u32 {
    score.metadata.as_ref().and_then(|m| m.get("scorer_version")).and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).unwrap_or(1)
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
        fork: s.metadata.get("fork").cloned(),
        scores: score.and_then(|sc| sc.value.as_dict()).map(|v| score_values(v, stop_reason)),
        explanation: score.and_then(|sc| sc.explanation.clone()),
        scorer_version: score.map(scorer_version),
        judge_truncated: score.and_then(|sc| sc.metadata.as_ref()).and_then(|m| m.get("judge_truncated_results")).and_then(Value::as_u64).map_or(0, |n| n as usize),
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
