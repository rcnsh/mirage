//! The app's settings (`<mirage home>/settings.toml`) and its API keys (the platform's credential
//! store, `mirage_core::os::KEY_STORE`, through Rune's credentials API; never the file). The Settings table in the app's README lists
//! them with their defaults.

use std::path::{Path, PathBuf};

use mirage_core::os::KEY_SERVICE;
use mirage_core::{Search, SearchProvider};
use serde::{Deserialize, Serialize};

pub const ANTHROPIC_ACCOUNT: &str = "anthropic-api-key";

/// The gateway's and proxy's default ports.
pub const DEFAULT_PORT: u16 = 8790;
pub const DEFAULT_PROXY_PORT: u16 = 8791;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OnClose {
    /// Hide the window; the gateway keeps running in the menu bar.
    #[default]
    KeepRunning,
    Quit,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    pub on_close: OnClose,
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
    /// What answers a search the snapshot lacks. One that needs a key applies only while its key
    /// is set; without one, search stays keyless (see [`Settings::search`]).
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
        EvalSettings { judge: mirage_eval::DEFAULT_JUDGE.into(), epochs: 1, max_connections: 8 }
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
        mirage_core::os::write_atomic(&path, text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))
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
    /// The search live recording uses: the chosen one when it needs no key or its key is in
    /// `keys`, else keyless. A chosen search with no key (removed, or not readable) never leaves
    /// search broken.
    pub fn search(&self, keys: &Keys) -> Search {
        let chosen = self.web.search;
        match KeyKind::for_search(chosen) {
            None => chosen.with_key(None),
            Some(kind) => match keys.get(kind) {
                Some(key) => chosen.with_key(Some(key.to_owned())),
                None => Search::Keyless,
            },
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

/// One search the app offers, as Settings lists it and a recording names it. Adding a search
/// provider takes its `mirage_core::SearchProvider` variant (with its key, if it needs one), a
/// [`KeyKind`] variant when it needs a key, and one entry here; the Settings list, its key field,
/// the note on matching indexes, About and the recording's first line all read from here.
pub struct SearchChoice {
    pub provider: SearchProvider,
    /// Its name in the list and on About.
    pub name: &'static str,
    /// Its name in a sentence ("Searching with the Brave Search API.").
    pub in_a_sentence: &'static str,
    /// What it takes to set up and what it costs.
    pub setup: &'static str,
    /// Where to get its key, and what signing up asks for.
    pub get_key: Option<(&'static str, &'static str)>,
    /// The assistant whose own web search uses the same index, and how we know.
    pub same_index_as: Option<(&'static str, &'static str)>,
}

pub const SEARCHES: [SearchChoice; 3] = [
    SearchChoice {
        provider: SearchProvider::Keyless,
        name: "Yahoo",
        in_a_sentence: "Yahoo without a key (its results page)",
        setup: "No key. Reads Yahoo's results page, so it can be rate-limited.",
        get_key: None,
        same_index_as: None,
    },
    SearchChoice {
        provider: SearchProvider::Brave,
        name: "Brave Search API",
        in_a_sentence: "the Brave Search API",
        setup: "Needs a key. About 1,000 free searches a month, then $5 per 1,000.",
        get_key: Some(("https://api-dashboard.search.brave.com/", "Sign-up asks for a card, even for the free monthly credit.")),
        same_index_as: Some(("Claude's web search", "Anthropic lists Brave Search as a subprocessor for Claude's web search.")),
    },
    SearchChoice {
        provider: SearchProvider::Serper,
        name: "Google (via Serper)",
        in_a_sentence: "Google through Serper",
        setup: "Needs a key. 2,500 free searches to start, then about $1 per 1,000.",
        get_key: Some(("https://serper.dev/api-key", "Sign-up needs no card for the free searches.")),
        same_index_as: Some(("Gemini's search", "Google documents that Gemini grounds its answers in Google Search.")),
    },
];

pub fn search_choice(p: SearchProvider) -> &'static SearchChoice {
    SEARCHES.iter().find(|c| c.provider == p).expect("every provider has a choice")
}

/// Where a key was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeySource {
    /// The credential store, where Settings saves it.
    Store,
    /// The shell's environment (`BRAVE_API_KEY`, ...), which Settings can't remove.
    Env,
}

/// Every key found, by kind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keys {
    found: [Option<(String, KeySource)>; KeyKind::ALL.len()],
    /// Why the credential store couldn't be read, if it couldn't.
    pub error: Option<String>,
}

impl Keys {
    pub fn get(&self, kind: KeyKind) -> Option<&str> {
        self.found[kind.index()].as_ref().map(|(key, _)| key.as_str())
    }

    pub fn source(&self, kind: KeyKind) -> Option<KeySource> {
        self.found[kind.index()].as_ref().map(|(_, source)| *source)
    }

    /// Sets one key (or clears it), with where it came from.
    pub fn set(&mut self, kind: KeyKind, found: Option<(String, KeySource)>) {
        self.found[kind.index()] = found;
    }

    /// These keys with `kind` set to `key`, from the credential store.
    pub fn with(mut self, kind: KeyKind, key: &str) -> Keys {
        self.set(kind, Some((key.to_owned(), KeySource::Store)));
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Anthropic,
    Brave,
    Serper,
}

impl KeyKind {
    pub const ALL: [KeyKind; 3] = [KeyKind::Anthropic, KeyKind::Brave, KeyKind::Serper];

    /// The search whose key this is; `None` for the Anthropic key.
    pub fn search(self) -> Option<SearchProvider> {
        match self {
            KeyKind::Anthropic => None,
            KeyKind::Brave => Some(SearchProvider::Brave),
            KeyKind::Serper => Some(SearchProvider::Serper),
        }
    }

    /// The key a search needs, if it needs one.
    pub fn for_search(p: SearchProvider) -> Option<KeyKind> {
        KeyKind::ALL.into_iter().find(|k| k.search() == Some(p))
    }

    /// Its place in [`ALL`](KeyKind::ALL).
    pub fn index(self) -> usize {
        KeyKind::ALL.iter().position(|k| *k == self).expect("every key kind is in ALL")
    }

    fn search_key(self) -> Option<mirage_core::live::SearchKey> {
        self.search()?.key()
    }

    /// The credential store account; a search key's is the one `mirage record` reads.
    pub fn account(self) -> &'static str {
        self.search_key().map_or(ANTHROPIC_ACCOUNT, |k| k.account)
    }

    /// The environment variable that supplies a search key when the credential store has none, as
    /// `mirage record` reads it.
    pub fn env_var(self) -> Option<&'static str> {
        self.search_key().map(|k| k.env)
    }

    /// The name in the keys of this key's elements (`settings-<slug>-key`): its search's name,
    /// or `anthropic`.
    pub fn slug(self) -> &'static str {
        self.search().map_or("anthropic", SearchProvider::as_str)
    }

    pub fn title(self) -> &'static str {
        self.search_key().map_or("Anthropic API key", |k| k.name)
    }
}

/// Reads every key from the credential store (blocking; it may show a system prompt). A search key only in
/// `env` (`BRAVE_API_KEY`, `SERPER_API_KEY`) is used too, as `mirage record` does.
pub fn read_keys(env: &std::collections::HashMap<String, String>) -> Keys {
    let store = rune::credentials::Credentials::system();
    let mut keys = Keys::default();
    let mut read = |kind: KeyKind| match store.read_account(KEY_SERVICE, kind.account()) {
        Ok(found) => found.and_then(|c| String::from_utf8(c.secret().to_vec()).ok()).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
        Err(e) => {
            keys.error = Some(format!("{}: {e}", mirage_core::os::KEY_STORE));
            None
        }
    };
    let found: Vec<(KeyKind, Option<String>)> = KeyKind::ALL.iter().map(|&kind| (kind, read(kind))).collect();
    for (kind, value) in found {
        keys.set(kind, found_key(env, kind, value));
    }
    keys
}

/// One account of service [`KEY_SERVICE`] from the credential store, for the `mirage` command this
/// executable doubles as (`mirage_core::live::set_key_reader`): it then reads search keys where
/// the app saved them on every platform.
pub fn stored_key(account: &str) -> Option<String> {
    let found = rune::credentials::Credentials::system().read_account(KEY_SERVICE, account).ok()??;
    String::from_utf8(found.secret().to_vec()).ok()
}

/// A key as it is found: `stored` (from the credential store) when there is one, else a search
/// key in `env`, as `mirage record` reads them.
pub fn found_key(env: &std::collections::HashMap<String, String>, kind: KeyKind, stored: Option<String>) -> Option<(String, KeySource)> {
    match stored {
        Some(key) => Some((key, KeySource::Store)),
        None => env_key(env, kind).map(|key| (key, KeySource::Env)),
    }
}

/// A search key from `env`, when it's set and not blank.
pub fn env_key(env: &std::collections::HashMap<String, String>, kind: KeyKind) -> Option<String> {
    env.get(kind.env_var()?).map(|k| k.trim().to_owned()).filter(|k| !k.is_empty())
}

/// Saves (`Some`) or removes (`None`) one key in the credential store (blocking).
pub fn write_key(kind: KeyKind, value: Option<&str>) -> Result<(), String> {
    let store = rune::credentials::Credentials::system();
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => store.write_account(KEY_SERVICE, kind.account(), v.as_bytes()).map_err(|e| format!("couldn't save the {}: {e}", kind.title())),
        None => store.delete_account(KEY_SERVICE, kind.account()).map(|_| ()).map_err(|e| format!("couldn't remove the {}: {e}", kind.title())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keys already saved are found only under the same service and accounts.
    #[test]
    fn keys_keep_their_service_and_account_names() {
        assert_eq!(KEY_SERVICE, "mirage");
        assert_eq!(KeyKind::ALL.map(KeyKind::account), ["anthropic-api-key", "brave-search-api-key", "serper-api-key"]);
    }

    /// Each search that needs a key has one kind of key, named after it, and a choice in the list.
    #[test]
    fn every_search_has_its_key_kind_and_choice() {
        assert_eq!(KeyKind::ALL.map(KeyKind::slug), ["anthropic", "brave", "serper"]);
        for p in SearchProvider::ALL {
            assert_eq!(KeyKind::for_search(p).is_some(), p.key().is_some(), "{p:?}");
            assert_eq!(search_choice(p).get_key.is_some(), p.key().is_some(), "{p:?}");
        }
        assert_eq!(SEARCHES.map(|c| c.provider), SearchProvider::ALL, "listed in one order");
        assert_eq!(SEARCHES.map(|c| c.in_a_sentence), ["Yahoo without a key (its results page)", "the Brave Search API", "Google through Serper"]);
    }

    /// A key in the credential store wins over the shell's; the shell's is used when there's none.
    #[test]
    fn a_stored_key_wins_over_the_shells() {
        let env = std::collections::HashMap::from([("BRAVE_API_KEY".to_owned(), " b ".to_owned())]);
        assert_eq!(found_key(&env, KeyKind::Brave, Some("s".into())), Some(("s".into(), KeySource::Store)));
        assert_eq!(found_key(&env, KeyKind::Brave, None), Some(("b".into(), KeySource::Env)));
        assert_eq!(found_key(&env, KeyKind::Anthropic, None), None, "the Anthropic key isn't read from here");
        let mut keys = Keys::default();
        keys.set(KeyKind::Brave, found_key(&env, KeyKind::Brave, None));
        assert_eq!((keys.get(KeyKind::Brave), keys.source(KeyKind::Brave), keys.get(KeyKind::Serper)), (Some("b"), Some(KeySource::Env), None));
    }

    /// Settings saved when environments were called scenarios name the folder `scenarios`.
    #[test]
    fn a_scenarios_folder_loads_as_the_environments_folder() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(settings_path(dir.path()), "[folders]\nscenarios = \"x\"\n").unwrap();
        assert_eq!(Settings::load(dir.path()).unwrap().folders.environments, "x");
    }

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
    fn on_close_is_stored_by_name() {
        for (on_close, stored) in [(OnClose::KeepRunning, "keep-running"), (OnClose::Quit, "quit")] {
            let dir = tempfile::tempdir().unwrap();
            let mut s = Settings::default();
            s.general.on_close = on_close;
            s.save(dir.path()).unwrap();
            let text = std::fs::read_to_string(settings_path(dir.path())).unwrap();
            assert!(text.contains(&format!("on_close = \"{stored}\"")), "{text}");
            assert_eq!(Settings::load(dir.path()).unwrap().general.on_close, on_close);
        }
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
        let both = Keys::default().with(KeyKind::Brave, "b").with(KeyKind::Serper, "s");
        assert_eq!(s.search(&both), Search::Keyless);
        s.web.search = SearchProvider::Brave;
        assert_eq!(s.search(&both), Search::Brave(Some("b".into())));
        assert_eq!(s.search(&Keys::default()), Search::Keyless);
        s.web.search = SearchProvider::Serper;
        assert_eq!(s.search(&both), Search::Serper(Some("s".into())), "each search takes its own key");
        assert_eq!(s.search(&Keys::default().with(KeyKind::Brave, "b")), Search::Keyless, "never another's");
        s.web.search = SearchProvider::Brave;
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
