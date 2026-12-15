//! Where mirage keeps its state (`MIRAGE_HOME`), the control token, and the default upstream.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// The Anthropic API.
pub const API_URL: &str = "https://api.anthropic.com";

/// The process environment as a map, for the functions here that read it.
pub fn process_env() -> HashMap<String, String> {
    std::env::vars().collect()
}

/// `path` made absolute with symlinks in its existing part resolved, as Python's
/// `Path.resolve()` does for a path that may not exist yet.
pub fn resolve(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut existing = absolute.as_path();
    let mut rest = Vec::new();
    loop {
        if let Ok(real) = existing.canonicalize() {
            return rest.iter().rev().fold(real, |p, part| p.join(part));
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                existing = parent;
            }
            _ => return absolute,
        }
    }
}

/// Where mirage keeps its token and CA: `MIRAGE_HOME`, else `~/.mirage`.
///
/// Absolute, because paths under it (the CA) are handed to clients running in other directories.
pub fn mirage_home(env: &HashMap<String, String>) -> PathBuf {
    let home = || env.get("HOME").map(PathBuf::from).or_else(std::env::home_dir).unwrap_or_default();
    let path = match env.get("MIRAGE_HOME").filter(|v| !v.is_empty()) {
        Some(v) if v == "~" => home(),
        Some(v) => match v.strip_prefix("~/") {
            Some(rest) => home().join(rest),
            None => PathBuf::from(v),
        },
        None => home().join(".mirage"),
    };
    resolve(&path)
}

/// The token file under a mirage home.
pub fn token_path(home: &Path) -> PathBuf {
    home.join("token")
}

/// A new random control token (24 random bytes, URL-safe base64).
pub fn new_token() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 24]>())
}

/// The control API token: `MIRAGE_TOKEN`, else `<home>/token`. With `create`, a missing or
/// empty token file gets a new token, written so concurrent starts all end up with the same one.
pub fn load_token(home: &Path, env: &HashMap<String, String>, create: bool) -> std::io::Result<Option<String>> {
    if let Some(token) = env.get("MIRAGE_TOKEN").map(|t| t.trim()).filter(|t| !t.is_empty()) {
        return Ok(Some(token.to_string()));
    }
    let path = token_path(home);
    if let Ok(text) = std::fs::read_to_string(&path)
        && !text.trim().is_empty()
    {
        return Ok(Some(text.trim().to_string()));
    }
    if !create {
        return Ok(None);
    }
    std::fs::create_dir_all(home)?;
    install_token(&path, &new_token()).map(Some)
}

/// Write `token` to `path` unless another process got there first, and return the winner.
///
/// A private temp file is hard-linked into place: the link is atomic and fails if the file
/// exists, so every process ends up with the winning token.
fn install_token(path: &Path, token: &str) -> std::io::Result<String> {
    let tmp = path.with_file_name(format!(".token.{}.{}", std::process::id(), hex::encode(rand::random::<[u8; 4]>())));
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(&tmp)?.write_all(token.as_bytes())?;
        match std::fs::hard_link(&tmp, path) {
            Ok(()) => Ok(token.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let winner = std::fs::read_to_string(path)?.trim().to_string();
                if !winner.is_empty() {
                    return Ok(winner);
                }
                std::fs::rename(&tmp, path)?; // an empty file is no token: take its place
                Ok(token.to_string())
            }
            Err(e) => Err(e),
        }
    })();
    let _ = std::fs::remove_file(&tmp);
    result
}

/// Where the gateway sends requests unless told: the endpoint the shell's credentials are for.
///
/// Claude Code turns and gateway clients started from this shell carry its `ANTHROPIC_*`
/// credentials, and a local proxy's token is no good at the API (401). The shell's base URL is
/// skipped when it is the gateway itself (a shell set up by `mirage gateway env`), which would loop.
pub fn default_upstream(env: &HashMap<String, String>, own_port: u16) -> String {
    let base = env.get("ANTHROPIC_BASE_URL").map(|b| b.trim().trim_end_matches('/')).unwrap_or_default();
    if base.is_empty() {
        return API_URL.into();
    }
    if let Ok(url) = mirage_core::urls::urlsplit(base, "")
        && url.port().ok().flatten() == Some(own_port)
        && url.hostname().is_some_and(|h| matches!(h.as_str(), "127.0.0.1" | "localhost" | "::1" | "0.0.0.0"))
    {
        return API_URL.into();
    }
    base.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_losing_concurrent_start_adopts_the_winning_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = token_path(dir.path());
        std::fs::write(&path, "winner").unwrap(); // another process made it after our check
        assert_eq!(install_token(&path, "loser").unwrap(), "winner");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path()).unwrap().filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().starts_with(".token.")).collect();
        assert!(leftovers.is_empty());
    }
}
