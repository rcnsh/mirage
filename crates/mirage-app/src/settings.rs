//! The app's settings (`<mirage home>/settings.toml`) and its two API keys (the macOS Keychain,
//! through Rune's credentials API; never the file). The Settings table in the app's README lists
//! them with their defaults.

use std::path::{Path, PathBuf};

use mirage_core::{Search, SearchProvider};
use serde::{Deserialize, Serialize};

/// The Keychain service both keys live under.
pub const KEYCHAIN_SERVICE: &str = "mirage";
/// The Keychain account of the Anthropic API key.
pub const ANTHROPIC_ACCOUNT: &str = "anthropic-api-key";
/// The Keychain account of the Brave Search API key (the same one `mirage record` reads).
pub const BRAVE_ACCOUNT: &str = "brave-search-api-key";

/// The gateway's and proxy's default ports.
pub const DEFAULT_PORT: u16 = 8790;
pub const DEFAULT_PROXY_PORT: u16 = 8791;

/// What closing the window does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OnClose {
    /// Hide the window; the gateway keeps running in the menu bar.
    #[default]
    KeepRunning,
    /// Quit Mirage.
    Quit,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    pub on_close: OnClose,
    /// Show the Dock icon while the window is closed.
    pub dock_while_closed: bool,
    /// What the person asked for; the OS login item is the truth, and Settings shows that.
    pub open_at_login: bool,
}

impl Default for General {
    fn default() -> Self {
        General { on_close: OnClose::KeepRunning, dock_while_closed: false, open_at_login: false }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GatewaySettings {
    pub port: u16,
    /// 0 turns the proxy off.
    pub proxy_port: u16,
    /// Empty: the shell's `ANTHROPIC_BASE_URL` if set, else the API.
    pub upstream: String,
    pub start_on_open: bool,
}

impl Default for GatewaySettings {
    fn default() -> Self {
        GatewaySettings { port: DEFAULT_PORT, proxy_port: DEFAULT_PROXY_PORT, upstream: String::new(), start_on_open: true }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebSettings {
    /// Record queries and pages the snapshot lacks from the live web; false keeps every web offline.
    pub record: bool,
    /// What answers a search the snapshot lacks. Brave applies only while its key is set; without
    /// one, search stays keyless (see [`Settings::search`]).
    pub search: SearchProvider,
}

impl Default for WebSettings {
    fn default() -> Self {
        WebSettings { record: true, search: SearchProvider::Keyless }
    }
}

/// Folders; an empty one means the default (see [`Settings::folders`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FolderSettings {
    /// Settings saved before environments replaced scenarios call it `scenarios`.
    #[serde(alias = "scenarios")]
    pub environments: String,
    pub snapshots: String,
    pub logs: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EvalSettings {
    pub judge: String,
    pub epochs: u32,
    /// Samples at once, and model calls in flight per model.
    pub max_connections: usize,
}

impl Default for EvalSettings {
    fn default() -> Self {
        EvalSettings { judge: "sonnet-5-5".into(), epochs: 1, max_connections: 8 }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub general: General,
    pub gateway: GatewaySettings,
    pub web: WebSettings,
    pub folders: FolderSettings,
    pub evals: EvalSettings,
}

/// The three folders, resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folders {
    pub environments: PathBuf,
    pub snapshots: PathBuf,
    pub logs: PathBuf,
}

/// The settings file under a mirage home.
pub fn settings_path(home: &Path) -> PathBuf {
    home.join("settings.toml")
}

impl Settings {
    /// The file's settings; a missing file gives the defaults, an unreadable one its error.
    pub fn load(home: &Path) -> Result<Settings, String> {
        let path = settings_path(home);
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Writes the file atomically.
    pub fn save(&self, home: &Path) -> Result<(), String> {
        let path = settings_path(home);
        let text = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(home).map_err(|e| format!("{}: {e}", home.display()))?;
        let tmp = home.join(format!(".settings.toml.{}", std::process::id()));
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The folders, with an empty setting replaced by the default. Environments default to the
    /// mirage home's own library, never the repo checkout's (the app writes to its library, and
    /// the repo's set is public); snapshots and logs default to the repo checkout's folder (or,
    /// with no checkout found, one under the mirage home). A relative setting is relative to
    /// that same base.
    pub fn folders(&self, repo: Option<&Path>, home: &Path) -> Folders {
        let base = repo.map(Path::to_path_buf).unwrap_or_else(|| home.to_path_buf());
        let pick = |set: &str, name: &str, base: &Path| {
            let set = set.trim();
            if set.is_empty() {
                return base.join(name);
            }
            let p = expand_home(set);
            if p.is_absolute() { p } else { base.join(p) }
        };
        Folders { environments: pick(&self.folders.environments, "environments", home), snapshots: pick(&self.folders.snapshots, "snapshots", &base), logs: pick(&self.folders.logs, "logs", &base) }
    }
}

impl Settings {
    /// The search live recording uses: Brave when it's chosen and `brave_key` is set, else
    /// keyless. A chosen Brave with no key (removed, or not readable) never leaves search broken.
    pub fn search(&self, brave_key: Option<&str>) -> Search {
        match (self.web.search, brave_key) {
            (SearchProvider::Brave, Some(key)) => Search::Brave(Some(key.to_owned())),
            _ => Search::Keyless,
        }
    }
}

/// `~/x` as an absolute path.
pub fn expand_home(path: &str) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => std::env::home_dir().map(|h| h.join(rest)).unwrap_or_else(|| PathBuf::from(path)),
        None if path == "~" => std::env::home_dir().unwrap_or_else(|| PathBuf::from(path)),
        None => PathBuf::from(path),
    }
}

/// The repo checkout the app runs from: `MIRAGE_REPO`, else the nearest folder above the
/// executable or the working directory that holds `environments/` and this crate.
pub fn find_repo() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("MIRAGE_REPO").map(PathBuf::from).filter(|d| d.is_dir()) {
        return Some(dir);
    }
    let starts = [std::env::current_exe().ok(), std::env::current_dir().ok()];
    starts.into_iter().flatten().find_map(|start| start.ancestors().find(|d| is_repo(d)).map(Path::to_path_buf))
}

fn is_repo(dir: &Path) -> bool {
    dir.join("environments").is_dir() && dir.join("crates").join("mirage-app").is_dir()
}

/// A gateway URL that isn't one: what's wrong with it.
pub fn check_upstream(url: &str) -> Result<(), String> {
    let url = url.trim();
    if url.is_empty() {
        return Ok(());
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) || url.len() < "http://x".len() {
        return Err(format!("the upstream must be an http(s) URL, not {url:?}"));
    }
    Ok(())
}

/// The two API keys and where each came from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keys {
    pub anthropic: Option<String>,
    pub brave: Option<String>,
    /// The Brave key came from `BRAVE_API_KEY`, not the Keychain.
    pub brave_from_env: bool,
    /// Why the Keychain couldn't be read, if it couldn't.
    pub error: Option<String>,
}

/// Which key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Anthropic,
    Brave,
}

impl KeyKind {
    pub fn account(self) -> &'static str {
        match self {
            KeyKind::Anthropic => ANTHROPIC_ACCOUNT,
            KeyKind::Brave => BRAVE_ACCOUNT,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            KeyKind::Anthropic => "Anthropic API key",
            KeyKind::Brave => "Brave Search API key",
        }
    }
}

/// Reads both keys from the Keychain (blocking; it may show a system prompt). A Brave key only in
/// `env`'s `BRAVE_API_KEY` is used too, as `mirage record` does.
pub fn read_keys(env: &std::collections::HashMap<String, String>) -> Keys {
    let store = rune::credentials::Credentials::system();
    let mut keys = Keys::default();
    let mut read = |kind: KeyKind| match store.read_account(KEYCHAIN_SERVICE, kind.account()) {
        Ok(found) => found.and_then(|c| String::from_utf8(c.secret().to_vec()).ok()).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
        Err(e) => {
            keys.error = Some(format!("the Keychain: {e}"));
            None
        }
    };
    let anthropic = read(KeyKind::Anthropic);
    let brave = read(KeyKind::Brave);
    keys.anthropic = anthropic;
    keys.brave = brave;
    if keys.brave.is_none()
        && let Some(k) = env.get("BRAVE_API_KEY").map(|k| k.trim().to_owned()).filter(|k| !k.is_empty())
    {
        keys.brave = Some(k);
        keys.brave_from_env = true;
    }
    keys
}

/// Saves (`Some`) or removes (`None`) one key in the Keychain (blocking).
pub fn write_key(kind: KeyKind, value: Option<&str>) -> Result<(), String> {
    let store = rune::credentials::Credentials::system();
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => store.write_account(KEYCHAIN_SERVICE, kind.account(), v.as_bytes()).map_err(|e| format!("couldn't save the {}: {e}", kind.title())),
        None => store.delete_account(KEYCHAIN_SERVICE, kind.account()).map(|_| ()).map_err(|e| format!("couldn't remove the {}: {e}", kind.title())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_is_the_defaults_and_a_partial_one_fills_in() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Settings::load(dir.path()).unwrap(), Settings::default());
        std::fs::write(settings_path(dir.path()), "[gateway]\nport = 9000\n").unwrap();
        let s = Settings::load(dir.path()).unwrap();
        assert_eq!(s.gateway.port, 9000);
        assert_eq!(s.gateway.proxy_port, DEFAULT_PROXY_PORT);
        assert_eq!(s.evals, EvalSettings::default());
    }

    #[test]
    fn settings_round_trip_through_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Settings::default();
        s.general.on_close = OnClose::Quit;
        s.gateway.upstream = "https://api.anthropic.com".into();
        s.folders.logs = "/tmp/logs".into();
        s.save(dir.path()).unwrap();
        assert_eq!(Settings::load(dir.path()).unwrap(), s);
        let text = std::fs::read_to_string(settings_path(dir.path())).unwrap();
        assert!(text.contains("on_close = \"quit\""), "{text}");
    }

    #[test]
    fn an_unreadable_file_is_an_error_not_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(settings_path(dir.path()), "[gateway]\nport = \"x\"\n").unwrap();
        assert!(Settings::load(dir.path()).is_err());
    }

    #[test]
    fn empty_folders_are_the_repos_and_relative_ones_sit_in_it() {
        let mut s = Settings::default();
        let f = s.folders(Some(Path::new("/repo")), Path::new("/home/.mirage"));
        assert_eq!(f.environments, PathBuf::from("/home/.mirage/environments"), "never the repo's");
        assert_eq!(f.logs, PathBuf::from("/repo/logs"));
        s.folders.snapshots = "/data/snaps".into();
        s.folders.logs = "out/logs".into();
        let f = s.folders(None, Path::new("/home/.mirage"));
        assert_eq!(f.snapshots, PathBuf::from("/data/snaps"));
        assert_eq!(f.logs, PathBuf::from("/home/.mirage/out/logs"));
        assert_eq!(f.environments, PathBuf::from("/home/.mirage/environments"));
    }

    #[test]
    fn search_is_keyless_unless_brave_has_a_key() {
        let mut s = Settings::default();
        assert_eq!(s.web.search, SearchProvider::Keyless);
        assert_eq!(s.search(Some("k")), Search::Keyless);
        s.web.search = SearchProvider::Brave;
        assert_eq!(s.search(Some("k")), Search::Brave(Some("k".into())));
        assert_eq!(s.search(None), Search::Keyless);
        let dir = tempfile::tempdir().unwrap();
        s.save(dir.path()).unwrap();
        assert!(std::fs::read_to_string(settings_path(dir.path())).unwrap().contains("search = \"brave\""));
        // A file from before the setting existed searches without a key.
        std::fs::write(settings_path(dir.path()), "[web]\nrecord = true\n").unwrap();
        assert_eq!(Settings::load(dir.path()).unwrap().web.search, SearchProvider::Keyless);
    }

    #[test]
    fn upstream_must_be_http() {
        assert!(check_upstream("").is_ok());
        assert!(check_upstream("http://127.0.0.1:8080").is_ok());
        assert!(check_upstream("api.anthropic.com").is_err());
    }
}
