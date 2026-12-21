//! Inspect eval logs in Rust: the data types mirage reads and writes, a `.eval` reader that loads
//! samples one at a time, a writer that streams samples into a running log, and Inspect's older
//! `.json` format.
//!
//! The types follow the pydantic models of `inspect_ai` [`INSPECT_VERSION`]. Each keeps the fields it doesn't
//! model in an `extra` map, so a log from a newer or older Inspect reads and writes back without
//! losing anything. Logs this crate writes open in Inspect View and `inspect_ai.log.read_eval_log`.
//!
//! ```no_run
//! use mirage_inspect::{ChatMessage, EvalLogWriter, EvalPlan, EvalSample, EvalSpec, EvalStatus, LogFinish};
//!
//! let eval = EvalSpec::new("mirage/fake-reviews", "anthropic/claude-haiku-5-5");
//! let path = std::path::Path::new("logs").join(eval.log_file_name());
//! let mut log = EvalLogWriter::create(path, eval, EvalPlan::default())?;
//! let sample = EvalSample { id: "tampered".into(), epoch: 1, messages: vec![ChatMessage::user("hi")], ..Default::default() };
//! log.write_sample(&sample)?;
//! log.finish(LogFinish { status: EvalStatus::Success, stats: Default::default(), results: None, error: None, reductions: None })?;
//! # Ok::<(), mirage_inspect::Error>(())
//! ```

mod eval_file;
mod ids;
pub mod json;
mod log;
mod message;
mod output;
mod sample;
mod score;
mod transcript;

use std::fs;
use std::path::{Path, PathBuf};

/// The `inspect_ai` release the types, reader and writer are matched to, and the one the tests
/// that run Inspect install.
pub const INSPECT_VERSION: &str = "0.3.297";

pub use eval_file::{EvalLogReader, EvalLogWriter, LogFinish, SampleKey, Samples, sample_member, unflushed_path, write_eval_file};
pub use ids::{log_file_name, now_utc, now_utc_seconds, short_uuid};
pub use log::{
    EvalConfig, EvalDataset, EvalLog, EvalMetric, EvalPlan, EvalPlanStep, EvalResults, EvalRevision, EvalSampleReductions, EvalSampleScore, EvalScore, EvalScorer, EvalSpec, EvalStats, EvalStatus,
    LOG_SCHEMA_VERSION,
};
pub use message::{
    AssistantMessage, ChatMessage, Content, ContentDocument, ContentImage, ContentReasoning, ContentText, Extra, MessageContent, SystemMessage, ToolCall, ToolCallContent, ToolCallError, ToolMessage,
    UserMessage,
};
pub use output::{ChatCompletionChoice, ModelOutput, ModelUsage, StopReason};
pub use sample::{EvalError, EvalSample, EvalSampleLimit, EvalSampleSummary, Input, SampleId, Target};
pub use score::{Score, ScoreValue};
pub use transcript::{At, Events, ModelCall, Start, ToolRun, Transcript, attachment_key};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{path}: {source}")]
    Io { path: PathBuf, source: std::io::Error },
    #[error("zip: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("{member}: {source}")]
    Member {
        /// The member name, or the file for a `.json` log.
        member: String,
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("the log has no {0}")]
    MissingMember(String),
    #[error("not an Inspect log: no header.json or _journal/start.json")]
    NotALog,
    #[error("sample {id} epoch {epoch} is already in the log")]
    DuplicateSample { id: String, epoch: u32 },
    #[error("{0}: not an Inspect log file (.eval or .json)")]
    UnknownFormat(PathBuf),
}

impl Error {
    fn io(path: &Path, source: std::io::Error) -> Self {
        Self::Io { path: path.to_path_buf(), source }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Reads an optional field that Inspect writes as `null` when unset and older versions leave out,
/// as `Some(None)` for `null` (a missing one is `None`, through `#[serde(default)]`), so a round
/// trip writes back what it read. Pair with `skip_serializing_if = "Option::is_none"`.
fn nullable<'de, D, T>(d: D) -> std::result::Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de>,
{
    <Option<T> as serde::Deserialize>::deserialize(d).map(Some)
}

/// Read a log (`.eval` or `.json`). With `header_only` the samples are skipped (a `.json` log is
/// still parsed whole, as Inspect does).
pub fn read_eval_log(path: impl AsRef<Path>, header_only: bool) -> Result<EvalLog> {
    let path = path.as_ref();
    match path.extension().and_then(|e| e.to_str()) {
        Some("eval") => EvalLogReader::open(path)?.read(header_only),
        Some("json") => {
            let bytes = fs::read(path).map_err(|e| Error::io(path, e))?;
            let mut log: EvalLog = json::from_slice(&bytes).map_err(|e| Error::Member { member: path.display().to_string(), source: Box::new(e) })?;
            if header_only {
                log.samples = None;
            }
            Ok(log)
        }
        _ => Err(Error::UnknownFormat(path.to_path_buf())),
    }
}

pub fn write_eval_log(path: impl AsRef<Path>, log: &EvalLog) -> Result<()> {
    let path = path.as_ref();
    match path.extension().and_then(|e| e.to_str()) {
        Some("eval") => write_eval_file(path, log),
        Some("json") => {
            let bytes = json::to_vec_pretty(log).map_err(|e| Error::Member { member: path.display().to_string(), source: Box::new(e) })?;
            fs::write(path, bytes).map_err(|e| Error::io(path, e))
        }
        _ => Err(Error::UnknownFormat(path.to_path_buf())),
    }
}

/// Whether a file called `name` is a log, as Inspect's `list_eval_logs` tells: every `.eval`
/// file, and a `.json` file whose name starts with a timestamp (`2026-12-15T…`).
pub fn is_log_name(name: &str) -> bool {
    let b = name.as_bytes();
    let stamped = b.len() > 19 && b[4] == b'-' && b[10] == b'T' && b[..4].iter().all(u8::is_ascii_digit);
    name.ends_with(".eval") || (name.ends_with(".json") && stamped)
}

/// The logs under `dir` (recursively), newest first by modification time, as Inspect's
/// `list_eval_logs`: the files [`is_log_name`] takes.
pub fn list_eval_logs(dir: impl AsRef<Path>) -> Result<Vec<PathBuf>> {
    fn is_log(path: &Path) -> bool {
        path.file_name().and_then(|n| n.to_str()).is_some_and(is_log_name)
    }
    fn walk(dir: &Path, out: &mut Vec<(std::time::SystemTime, PathBuf)>) -> Result<()> {
        for entry in fs::read_dir(dir).map_err(|e| Error::io(dir, e))? {
            let path = entry.map_err(|e| Error::io(dir, e))?.path();
            if path.is_dir() {
                walk(&path, out)?;
            } else if is_log(&path) {
                let modified = fs::metadata(&path).and_then(|m| m.modified()).map_err(|e| Error::io(&path, e))?;
                out.push((modified, path));
            }
        }
        Ok(())
    }
    let mut logs = Vec::new();
    walk(dir.as_ref(), &mut logs)?;
    logs.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    Ok(logs.into_iter().map(|(_, p)| p).collect())
}

#[cfg(test)]
mod tests {
    #[test]
    fn log_names_are_eval_files_and_stamped_json() {
        for (name, log) in [
            ("x.eval", true),
            ("2026-12-15T11-20-05+00-00_mirage_abc.json", true),
            ("2026-12-15T.json", false),
            ("results.json", false),
            ("2026-12-15T11-20-05_mirage.txt", false),
            ("é-é-é-é-é-é-é-é-é-é.json", false),
        ] {
            assert_eq!(super::is_log_name(name), log, "{name}");
        }
    }
}
