//! Where mirage keeps its state: `MIRAGE_HOME`, else `~/.mirage`.

use std::collections::HashMap;
use std::path::PathBuf;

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
    crate::os::resolve(&path)
}
