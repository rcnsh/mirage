//! What every command shares: its error type (and exit codes).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use mirage_core::{Live, WebLive};

/// Why a command failed: a usage problem (exit 2, as clap's own usage errors exit) or a failure
/// (exit 1).
#[derive(Debug)]
pub enum CliError {
    Usage(String),
    Fail(String),
    /// Exit with this code; the command has said why.
    Quiet(u8),
}

impl CliError {
    /// A usage error about one option's value: `Invalid value for '<param>': <message>`.
    pub fn invalid_value(param: &str, message: impl std::fmt::Display) -> Self {
        CliError::Usage(format!("Invalid value for '{param}': {message}"))
    }

    pub fn report(self) -> ExitCode {
        match self {
            CliError::Usage(m) => {
                eprintln!("Error: {m}");
                ExitCode::from(2)
            }
            CliError::Fail(m) => {
                eprintln!("Error: {m}");
                ExitCode::from(1)
            }
            CliError::Quiet(code) => ExitCode::from(code),
        }
    }
}

impl<E: std::error::Error> From<E> for CliError {
    fn from(e: E) -> Self {
        CliError::Fail(e.to_string())
    }
}

pub type CliResult<T = ()> = Result<T, CliError>;

pub fn fail(message: impl std::fmt::Display) -> CliError {
    CliError::Fail(message.to_string())
}

/// The real web for what the snapshot lacks, or none when `offline`. A `MIRAGE_SEARCH` that can't
/// work stops the command here, before it searches.
pub fn live_web(offline: bool) -> CliResult<Option<Arc<dyn Live>>> {
    if offline {
        return Ok(None);
    }
    Ok(Some(Arc::new(WebLive::from_env().map_err(fail)?)))
}

/// clap's check for a path argument that must exist.
pub fn existing_path(s: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(s);
    if path.exists() { Ok(path) } else { Err(format!("Path '{s}' does not exist.")) }
}

/// The same for a directory: an existing path that isn't a file.
pub fn existing_dir(s: &str) -> Result<PathBuf, String> {
    let path = existing_path(s)?;
    if path.is_dir() { Ok(path) } else { Err(format!("Directory '{s}' is a file.")) }
}

/// `path` made absolute, symlinks resolved.
pub fn resolve(path: &Path) -> PathBuf {
    mirage_gateway::home::resolve(path)
}

/// The last part of a path, or nothing for a path that ends in `..` or is a root.
pub fn file_name(path: &str) -> String {
    Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

pub fn env() -> HashMap<String, String> {
    mirage_gateway::home::process_env()
}

/// Where `program` is on this process's `PATH` ([`mirage_core::os::which`]).
pub fn which(program: &str) -> Option<PathBuf> {
    mirage_core::os::which(program, std::env::var_os("PATH").as_deref())
}
