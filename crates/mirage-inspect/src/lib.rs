//! Inspect eval logs in Rust: the data types mirage reads and writes, a `.eval` reader that loads
//! samples one at a time, a writer that streams samples into a running log, and Inspect's older
//! `.json` format.
//!
//! The types follow `inspect_ai` 0.3.297's pydantic models. Each keeps the fields it doesn't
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

#![warn(missing_docs)]

mod eval_file;
mod ids;
pub mod json;
mod log;
mod message;
mod output;
mod sample;
mod score;

use std::fs;
use std::path::{Path, PathBuf};

pub use eval_file::{EvalLogReader, EvalLogWriter, LogFinish, SampleKey, Samples, sample_member, write_eval_file};
pub use ids::{log_file_name, now_utc, now_utc_seconds, short_uuid};
pub use log::{
    EvalConfig, EvalDataset, EvalLog, EvalMetric, EvalPlan, EvalPlanStep, EvalResults, EvalRevision, EvalSampleReductions, EvalSampleScore, EvalScore, EvalSpec, EvalStats, EvalStatus,
    LOG_SCHEMA_VERSION,
};
pub use message::{
    AssistantMessage, ChatMessage, Content, ContentImage, ContentReasoning, ContentText, Extra, MessageContent, SystemMessage, ToolCall, ToolCallContent, ToolCallError, ToolMessage, UserMessage,
};
pub use output::{ChatCompletionChoice, ModelOutput, ModelUsage, StopReason};
pub use sample::{EvalError, EvalSample, EvalSampleSummary, Input, SampleId, Target};
pub use score::{Score, ScoreValue};

/// Errors reading or writing a log.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A file couldn't be read or written.
    #[error("{path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// The zip container is broken.
    #[error("zip: {0}")]
    Zip(#[from] zip::result::ZipError),
    /// A member (or a `.json` log) isn't the JSON Inspect writes.
    #[error("{member}: {source}")]
    Member {
        /// The member name, or the file for a `.json` log.
        member: String,
        /// The cause.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// A member the operation needs is missing.
    #[error("the log has no {0}")]
    MissingMember(String),
    /// The zip has neither `header.json` nor `_journal/start.json`.
    #[error("not an Inspect log: no header.json or _journal/start.json")]
    NotALog,
    /// A sample was written twice.
    #[error("sample {id} epoch {epoch} is already in the log")]
    DuplicateSample {
        /// Sample id.
        id: String,
        /// Epoch.
        epoch: u32,
    },
    /// The file is neither `.eval` nor `.json`.
    #[error("{0}: not an Inspect log file (.eval or .json)")]
    UnknownFormat(PathBuf),
}

impl Error {
    fn io(path: &Path, source: std::io::Error) -> Self {
        Self::Io { path: path.to_path_buf(), source }
    }
}

/// Result with this crate's [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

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

/// Write a whole log, as `.eval` or `.json` by the path's extension.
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

/// The logs under `dir` (recursively), newest first by modification time, as Inspect's
/// `list_eval_logs`: every `.eval` file, and `.json` files whose names start with a timestamp.
pub fn list_eval_logs(dir: impl AsRef<Path>) -> Result<Vec<PathBuf>> {
    fn is_log(path: &Path) -> bool {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let stamped = name.len() > 19 && name.as_bytes()[4] == b'-' && name.as_bytes()[10] == b'T' && name[..4].bytes().all(|b| b.is_ascii_digit());
        name.ends_with(".eval") || (name.ends_with(".json") && stamped)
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
