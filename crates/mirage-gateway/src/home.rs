//! Where mirage keeps its state (`MIRAGE_HOME`, else `~/.mirage`), the control token, and the
//! upstream a gateway calls by default.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use mirage_model::names::API_URL;

use crate::upstream::OpenAiUpstream;

pub fn process_env() -> HashMap<String, String> {
    std::env::vars().collect()
}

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
    mirage_core::os::resolve(&path)
}

pub fn token_path(home: &Path) -> PathBuf {
    home.join("token")
}

pub fn new_token() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 24]>())
}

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

fn install_token(path: &Path, token: &str) -> std::io::Result<String> {
    if mirage_core::os::write_new(path, token.as_bytes())? {
        return Ok(token.to_string());
    }
    let winner = std::fs::read_to_string(path)?.trim().to_string();
    if !winner.is_empty() {
        return Ok(winner);
    }
    mirage_core::os::write_private(path, token.as_bytes())?;
    Ok(token.to_string())
}

/// The shell's `ANTHROPIC_BASE_URL`, else the API: Claude Code turns and clients started from
/// this shell carry the shell's credentials, and a local proxy's token gets a 401 at the API.
pub fn default_upstream(env: &HashMap<String, String>, own_port: u16) -> String {
    shell_base_url(env, "ANTHROPIC_BASE_URL", own_port).unwrap_or_else(|| API_URL.into())
}

/// The shell's `OPENAI_BASE_URL`, which OpenAI's SDKs read, so a proxy the shell's key is for
/// keeps working. `None` sends each request to OpenAI's own host for its sign-in.
pub fn default_openai_upstream(env: &HashMap<String, String>, own_port: u16) -> Option<OpenAiUpstream> {
    shell_base_url(env, "OPENAI_BASE_URL", own_port).map(|url| OpenAiUpstream::shell(&url))
}

/// Skips a gateway on this machine's `own_port` (a shell set up by `mirage gateway env`), which
/// would loop.
fn shell_base_url(env: &HashMap<String, String>, variable: &str, own_port: u16) -> Option<String> {
    let base = env.get(variable).map(|b| b.trim().trim_end_matches('/')).unwrap_or_default();
    if base.is_empty() {
        return None;
    }
    if let Ok(url) = mirage_core::urls::urlsplit(base, "")
        && url.port().ok().flatten() == Some(own_port)
        && url.hostname().is_some_and(|h| matches!(h.as_str(), "127.0.0.1" | "localhost" | "::1" | "0.0.0.0"))
    {
        return None;
    }
    Some(base.to_string())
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
