//! What every command shares: its error type (and exit codes).

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use mirage_core::{Live, WebLive};

/// `Usage` exits 2, as clap's own usage errors do; `Fail` exits 1.
#[derive(Debug)]
pub enum CliError {
    Usage(String),
    Fail(String),
    Quiet(u8),
}

impl CliError {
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

pub fn live_web(offline: bool) -> CliResult<Option<Arc<dyn Live>>> {
    if offline {
        return Ok(None);
    }
    Ok(Some(Arc::new(WebLive::from_env().map_err(fail)?)))
}

pub fn existing_path(s: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(s);
    if path.exists() { Ok(path) } else { Err(format!("Path '{s}' does not exist.")) }
}

pub fn existing_dir(s: &str) -> Result<PathBuf, String> {
    let path = existing_path(s)?;
    if path.is_dir() { Ok(path) } else { Err(format!("Directory '{s}' is a file.")) }
}

pub fn file_name(path: &str) -> String {
    Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}
