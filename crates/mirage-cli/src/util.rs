//! What every command shares: its error type (and exit codes).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use mirage_core::{Live, WebLive};

/// Why a command failed: a usage problem (exit 2, like click's `UsageError`) or a failure (exit 1,
/// like `ClickException`).
#[derive(Debug)]
pub enum CliError {
    Usage(String),
    Fail(String),
    /// Exit with this code; the command has said why.
    Quiet(u8),
}

impl CliError {
    /// A usage error about one option, as click's `BadParameter` words it.
    pub fn bad_param(param: &str, message: impl std::fmt::Display) -> Self {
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

/// clap's check for a path argument that must exist (click's `Path(exists=True)`).
pub fn existing_path(s: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(s);
    if path.exists() { Ok(path) } else { Err(format!("Path '{s}' does not exist.")) }
}

/// The same for a directory (click's `Path(exists=True, file_okay=False)`).
pub fn existing_dir(s: &str) -> Result<PathBuf, String> {
    let path = existing_path(s)?;
    if path.is_dir() { Ok(path) } else { Err(format!("Directory '{s}' is a file.")) }
}

/// `path` made absolute, symlinks resolved (Python's `Path.resolve()`).
pub fn resolve(path: &Path) -> PathBuf {
    mirage_gateway::home::resolve(path)
}

/// The last part of a path (Python's `Path(p).name`).
pub fn file_name(path: &str) -> String {
    Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

pub fn env() -> HashMap<String, String> {
    mirage_gateway::home::process_env()
}

pub fn which(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        return Path::new(program).is_file().then(|| PathBuf::from(program));
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths).map(|dir| dir.join(program)).find(|p| is_executable(p))
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}
