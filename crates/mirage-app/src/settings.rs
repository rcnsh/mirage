//! The app's settings (`<mirage home>/settings.toml`) and its API keys (`<mirage home>/keys.toml`,
//! `mirage_core::keys`; never the settings file).

use std::path::{Path, PathBuf};

use mirage_core::keys::Source;
use mirage_core::live::search_with;
use mirage_core::{Search, SearchProvider};
use mirage_eval::judges::{JudgeChoice, JudgeEngine, JudgeWith};
use mirage_model::Provider;
use serde::{Deserialize, Serialize};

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Appearance {
    /// The system's, following it as it changes.
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    pub fn dark(self, system_dark: bool) -> bool {
        match self {
            Appearance::System => system_dark,
            Appearance::Light => false,
            Appearance::Dark => true,
        }
    }

    /// The same choice for the window's native chrome.
    pub fn scheme(self) -> rune::ColorScheme {
        match self {
            Appearance::System => rune::ColorScheme::System,
            Appearance::Light => rune::ColorScheme::Light,
            Appearance::Dark => rune::ColorScheme::Dark,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    pub appearance: Appearance,
    pub on_close: OnClose,
    pub dock_while_closed: bool,
    /// What the person asked for; the OS login item is the truth, and Settings shows that.
    pub open_at_login: bool,
}

impl Default for General {
    fn default() -> Self {
        General { appearance: Appearance::System, on_close: OnClose::KeepRunning, dock_while_closed: false, open_at_login: false }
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
    /// Empty: the shell's `OPENAI_BASE_URL` if set, else api.openai.com. A ChatGPT sign-in's always go
    /// to chatgpt.com.
    pub openai_upstream: String,
    pub start_on_open: bool,
}

impl Default for GatewaySettings {
    fn default() -> Self {
        GatewaySettings { port: DEFAULT_PORT, proxy_port: DEFAULT_PROXY_PORT, upstream: String::new(), openai_upstream: String::new(), start_on_open: true }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebSettings {
    /// Record queries and pages the snapshot lacks from the live web; false keeps every web offline.
    pub record: bool,
    pub search: SearchProvider,
}

impl Default for WebSettings {
    fn default() -> Self {
        WebSettings { record: true, search: SearchProvider::Keyless }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FolderSettings {
    pub environments: String,
    pub snapshots: String,
    pub logs: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EvalSettings {
    /// The model the API judges with.
    pub judge: String,
    pub judge_with: JudgeWith,
    pub judge_claude_code: String,
    pub judge_codex: String,
    /// The API an endpoint judge is spoken to in; `None` is the endpoint's first, and any other route's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub judge_api: Option<mirage_model::Api>,
    pub judge_reasoning: bool,
    /// The judge's own reasoning level.
    pub judge_level: mirage_model::Reasoning,
    pub epochs: u32,
    /// Samples at once, and model calls in flight per model.
    pub max_connections: usize,
}

impl Default for EvalSettings {
    fn default() -> Self {
        let judge = JudgeChoice::default();
        EvalSettings {
            judge: judge.api,
            judge_with: judge.with,
            judge_claude_code: judge.claude_code,
            judge_codex: judge.codex,
            judge_api: None,
            judge_reasoning: true,
            judge_level: mirage_model::Reasoning::Default,
            epochs: 1,
            max_connections: 8,
        }
    }
}

impl EvalSettings {
    /// A model left blank is that engine's default. The app picks no judge for anyone, so a saved `auto` is
    /// the API's, as a judge nobody picked is.
    pub fn judge_choice(&self) -> JudgeChoice {
        let named = |model: &str, engine: JudgeEngine| Some(model.trim()).filter(|m| !m.is_empty()).unwrap_or(engine.default_model()).to_owned();
        JudgeChoice {
            with: self.judge_with.engine().unwrap_or(JudgeEngine::Api).into(),
            api: named(&self.judge, JudgeEngine::Api),
            claude_code: named(&self.judge_claude_code, JudgeEngine::ClaudeCode),
            codex: named(&self.judge_codex, JudgeEngine::Codex),
        }
    }

    pub fn with_judge(mut self, choice: JudgeChoice) -> EvalSettings {
        (self.judge_with, self.judge, self.judge_claude_code, self.judge_codex) = (choice.with, choice.api, choice.claude_code, choice.codex);
        self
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

    pub fn save(&self, home: &Path) -> Result<(), String> {
        let path = settings_path(home);
        let text = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(home).map_err(|e| format!("{}: {e}", home.display()))?;
        mirage_core::os::write_atomic(&path, text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Environments default to the mirage home's library, never the repo's; snapshots and logs to the
    /// repo checkout's (else under the mirage home). A relative setting is relative to that same base.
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
    pub(crate) fn search(&self, keys: &Keys, shell_read: bool) -> (Search, Option<Source>) {
        let chosen = self.web.search;
        let Some(kind) = chosen.key() else { return (Search::Keyless, None) };
        match search_with(chosen, &keys.selection(), |_| keys.shell[kind.index()].clone()) {
            Ok(selected) => selected,
            // The login shell may yet supply this key. Accounts shows unreadable or ambiguous saved keys.
            Err(_) if !shell_read => (chosen.with_key(None), None),
            Err(_) => (Search::Keyless, None),
        }
    }
}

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

pub fn check_upstream(what: &str, url: &str) -> Result<(), String> {
    let url = url.trim();
    if url.is_empty() {
        return Ok(());
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) || url.len() < "http://x".len() {
        return Err(format!("the {what} must be an http(s) URL, not {url:?}"));
    }
    Ok(())
}

pub struct SearchChoice {
    pub provider: SearchProvider,
    pub name: &'static str,
    /// Its name in a sentence ("Searching with the Brave Search API.").
    pub in_a_sentence: &'static str,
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

/// `mirage_core::keys`'s kinds, which the `mirage` command reads too, so the app and the command
/// can't name a key two ways.
pub use mirage_core::keys::Kind as KeyKind;

pub struct ModelKey {
    pub kind: KeyKind,
    pub provider: Provider,
    pub placeholder: &'static str,
}

impl ModelKey {
    pub fn note(&self) -> &'static str {
        "For API runs, Direct chats and the API judge."
    }
}

pub const MODEL_KEYS: [ModelKey; 2] =
    [ModelKey { kind: KeyKind::Anthropic, provider: Provider::Anthropic, placeholder: "sk-ant-…" }, ModelKey { kind: KeyKind::OpenAi, provider: Provider::OpenAi, placeholder: "sk-…" }];

pub fn model_key(provider: &Provider) -> &'static ModelKey {
    MODEL_KEYS.iter().find(|k| k.provider == *provider).expect("every provider has a key")
}

/// `None` for a search's key.
pub fn key_model(kind: KeyKind) -> Option<&'static ModelKey> {
    MODEL_KEYS.iter().find(|k| k.kind == kind)
}

pub fn key_placeholder(kind: KeyKind) -> &'static str {
    key_model(kind).map_or("Paste the key", |k| k.placeholder)
}

#[derive(Clone, Default, PartialEq)]
pub struct Keys {
    /// Empty when the file can't be read.
    pub file: mirage_core::keys::Keys,
    /// The shell's search keys, by [`KeyKind::index`].
    shell: [Option<String>; KeyKind::ALL.len()],
    pub error: Option<mirage_core::keys::KeysError>,
    home: std::path::PathBuf,
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Where each is from, never a key.
        f.debug_struct("Keys").field("sources", &self.sources()).field("error", &self.error).finish()
    }
}

impl Keys {
    /// The app's order: the saved default before the environment's.
    pub fn selection(&self) -> mirage_core::keys::Selection {
        mirage_core::keys::Selection::saved_first(&self.home, self.error.clone().map_or_else(|| Ok(self.file.clone()), Err))
    }

    /// Accounts shows saved model keys and the search keys supplied by the login shell.
    pub(crate) fn sources(&self) -> [Option<Source>; KeyKind::ALL.len()] {
        let selection = self.selection();
        KeyKind::ALL.map(|kind| selection.pick(kind, self.shell[kind.index()].is_some()).ok()?.source())
    }

    /// By name: what `--key` calls it.
    pub fn in_use(&self, kind: KeyKind) -> Option<&str> {
        self.file.in_use(kind).ok().flatten().map(|saved| saved.name.as_str())
    }

    /// Why `kind`'s saved keys have no default, when they don't: several, and the marks pick none.
    pub fn unclear(&self, kind: KeyKind) -> Option<String> {
        self.file.in_use(kind).err().map(|unclear| unclear.to_string())
    }

    pub fn with(mut self, kind: KeyKind, key: &str) -> Keys {
        self.file.put(kind, "main", key).expect("a key to save");
        self
    }
}

/// A search key only in `env` is used too, as `mirage record` does.
pub fn read_keys(home: &Path, env: &std::collections::HashMap<String, String>) -> Keys {
    let (file, error) = match mirage_core::keys::Keys::load(&mirage_core::keys::path(home)) {
        Ok(file) => (file, None),
        Err(e) => (mirage_core::keys::Keys::default(), Some(e)),
    };
    Keys { file, shell: KeyKind::ALL.map(|kind| env_key(env, kind)), error, home: home.to_path_buf() }
}

pub fn env_key(env: &std::collections::HashMap<String, String>, kind: KeyKind) -> Option<String> {
    env.get(kind.env_var()?).map(|k| k.trim().to_owned()).filter(|k| !k.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_judge_is_read_by_engine_and_judge_with_is_spelled_as_the_flag() {
        let api: Settings = toml::from_str("[evals]\njudge = \"opus-5-5\"\n").unwrap();
        assert_eq!(api.evals.judge_choice(), JudgeChoice { api: "opus-5-5".into(), ..JudgeChoice::default() });
        for with in JudgeWith::ALL {
            let named: Settings = toml::from_str(&format!("[evals]\njudge_with = \"{}\"\n", with.as_str())).unwrap();
            assert_eq!(named.evals.judge_with, with);
            assert!(toml::to_string(&named).unwrap().contains(&format!("judge_with = \"{}\"", with.as_str())));
        }
        let blank = EvalSettings { judge: " ".into(), judge_codex: String::new(), ..EvalSettings::default() };
        assert_eq!(blank.judge_choice(), JudgeChoice::default());
        assert_eq!(EvalSettings::default().with_judge(JudgeChoice { with: JudgeWith::Codex, ..JudgeChoice::default() }).judge_with, JudgeWith::Codex);
        let auto: Settings = toml::from_str("[evals]\njudge_with = \"auto\"\n").unwrap();
        assert_eq!(auto.evals.judge_choice().with, JudgeWith::Api, "the app picks no judge for anyone");
        assert_eq!(EvalSettings::default().judge_with, JudgeWith::Api);
    }

    #[test]
    fn the_judge_reads_reasoning_unless_settings_turn_it_off() {
        let unsaid: Settings = toml::from_str("[evals]\njudge = \"opus-5-5\"\n").unwrap();
        assert!(unsaid.evals.judge_reasoning);
        let off: Settings = toml::from_str("[evals]\njudge_reasoning = false\n").unwrap();
        assert!(!off.evals.judge_reasoning);
        assert!(toml::to_string(&off).unwrap().contains("judge_reasoning = false"));
    }

    #[test]
    fn every_provider_has_its_key_and_every_key_is_a_providers_or_a_searchs() {
        assert_eq!(MODEL_KEYS.each_ref().map(|k| k.provider.clone()), Provider::ALL, "listed in one order");
        for provider in Provider::ALL {
            let key = model_key(&provider);
            assert_eq!(key_model(key.kind).map(|k| &k.provider), Some(&provider));
            assert_eq!(key_placeholder(key.kind), key.placeholder);
            assert_eq!(key.kind.env_var(), None, "{provider:?}: its client is made from the shell's credentials, not one variable");
            assert!(key.kind.title().starts_with(provider.label()), "{}", key.kind.title());
        }
        for kind in KeyKind::ALL {
            assert_ne!(key_model(kind).is_some(), kind.search().is_some(), "{kind:?}");
        }
        assert_eq!(MODEL_KEYS.map(|k| k.kind.title()), ["Anthropic API key", "OpenAI API key"]);
        assert_eq!(MODEL_KEYS.map(|k| k.placeholder), ["sk-ant-…", "sk-…"]);
        assert_eq!(key_placeholder(KeyKind::Brave), "Paste the key");
        assert_eq!(model_key(&Provider::OpenAi).note(), "For API runs, Direct chats and the API judge.");
    }

    #[test]
    fn every_search_has_its_key_kind_and_choice() {
        for p in SearchProvider::ALL {
            assert_eq!(KeyKind::for_search(p).is_some(), p.key().is_some(), "{p:?}");
            assert_eq!(KeyKind::for_search(p).map(KeyKind::as_str), p.key().map(|_| p.as_str()), "{p:?}: its key is named after it");
            assert_eq!(search_choice(p).get_key.is_some(), p.key().is_some(), "{p:?}");
        }
        assert_eq!(SEARCHES.map(|c| c.provider), SearchProvider::ALL, "listed in one order");
        assert_eq!(SEARCHES.map(|c| c.in_a_sentence), ["Yahoo without a key (its results page)", "the Brave Search API", "Google through Serper"]);
    }

    #[test]
    fn a_saved_key_wins_over_the_shells() {
        let home = tempfile::tempdir().unwrap();
        let env = std::collections::HashMap::from([("BRAVE_API_KEY".to_owned(), " b ".to_owned()), ("ANTHROPIC_API_KEY".to_owned(), "a".to_owned()), ("OPENAI_API_KEY".to_owned(), "o".to_owned())]);
        let none = read_keys(home.path(), &env);
        let mut settings = Settings::default();
        settings.web.search = SearchProvider::Brave;
        assert_eq!(settings.search(&none, true), (Search::Brave(Some("b".into())), Some(Source::Environment)));
        assert_eq!(none.sources()[KeyKind::Brave.index()], Some(Source::Environment));
        assert_eq!(none.sources()[KeyKind::Serper.index()], None);
        for models in [KeyKind::Anthropic, KeyKind::OpenAi] {
            assert_eq!(none.sources()[models.index()], None, "{models:?}: a model key isn't read from the shell here; its client is");
        }
        std::fs::write(mirage_core::keys::path(home.path()), "[brave.main]\nkey = \"s\"\n[openai.a]\nkey = \"1\"\n[openai.b]\nkey = \"2\"\n").unwrap();
        let saved = read_keys(home.path(), &env);
        assert_eq!(settings.search(&saved, true), (Search::Brave(Some("s".into())), Some(Source::File("main".into()))));
        assert_eq!(saved.sources()[KeyKind::Brave.index()], Some(Source::File("main".into())));
        assert_eq!((saved.sources()[KeyKind::OpenAi.index()].as_ref(), saved.unclear(KeyKind::OpenAi).as_deref()), (None, Some("2 OpenAI API keys are saved (a, b) and none is the default")));
        assert_eq!((saved.error.as_ref(), saved.unclear(KeyKind::Brave)), (None, None));
        assert!(!format!("{saved:?}").contains("\"s\""), "Debug never prints a key");
        std::fs::write(mirage_core::keys::path(home.path()), "[brave.main]\nkey = unquoted\n").unwrap();
        let broken = read_keys(home.path(), &env);
        assert!(broken.error.as_ref().is_some_and(|e| e.to_string().starts_with("can't read the keys file ")), "{:?}", broken.error);
        assert_eq!(broken.sources()[KeyKind::Brave.index()], Some(Source::Environment));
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
    fn appearance_is_stored_by_name_and_follows_the_system_when_unset() {
        for (appearance, stored) in [(Appearance::System, "system"), (Appearance::Light, "light"), (Appearance::Dark, "dark")] {
            let dir = tempfile::tempdir().unwrap();
            let mut s = Settings::default();
            s.general.appearance = appearance;
            s.save(dir.path()).unwrap();
            let text = std::fs::read_to_string(settings_path(dir.path())).unwrap();
            assert!(text.contains(&format!("appearance = \"{stored}\"")), "{text}");
            assert_eq!(Settings::load(dir.path()).unwrap().general.appearance, appearance);
        }
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(settings_path(dir.path()), "[general]\non_close = \"quit\"\n").unwrap();
        assert_eq!(Settings::load(dir.path()).unwrap().general.appearance, Appearance::System);
        assert!(Appearance::System.dark(true) && !Appearance::System.dark(false));
        assert!(Appearance::Dark.dark(false) && !Appearance::Light.dark(true));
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
    fn saved_settings_load_back_as_saved() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Settings::default();
        s.general.on_close = OnClose::Quit;
        s.gateway.upstream = "https://api.anthropic.com".into();
        s.gateway.openai_upstream = "http://127.0.0.1:4000/v1".into();
        s.folders.logs = "/tmp/logs".into();
        s.save(dir.path()).unwrap();
        assert_eq!(Settings::load(dir.path()).unwrap(), s);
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
    fn the_search_and_its_source_are_chosen_together() {
        let home = tempfile::tempdir().unwrap();
        let file = mirage_core::keys::path(home.path());
        let shell = std::collections::HashMap::from([("BRAVE_API_KEY".to_owned(), " from-shell ".to_owned())]);
        let mut settings = Settings::default();
        settings.web.search = SearchProvider::Brave;
        let select = |env, ready| settings.search(&read_keys(home.path(), env), ready);
        let empty = std::collections::HashMap::new();
        assert_eq!(select(&empty, false), (Search::Brave(None), None));
        assert_eq!(select(&empty, true), (Search::Keyless, None));
        let from_shell = (Search::Brave(Some("from-shell".into())), Some(Source::Environment));
        assert_eq!(select(&shell, true), from_shell);
        let saved = "[brave.work]\nkey = 'one'\n[brave.home]\nkey = 'two'\n";
        std::fs::write(&file, saved).unwrap();
        assert!(read_keys(home.path(), &shell).unclear(KeyKind::Brave).is_some());
        assert_eq!(select(&empty, true), (Search::Keyless, None));
        assert_eq!(select(&shell, true), from_shell);
        std::fs::write(&file, format!("{saved}default = true\n")).unwrap();
        let from_file = (Search::Brave(Some("two".into())), Some(Source::File("home".into())));
        assert_eq!(select(&empty, false), from_file);
        assert_eq!(select(&shell, true), from_file);
        std::fs::write(&file, "broken = [").unwrap();
        assert_eq!(select(&shell, true), from_shell);
    }

    #[test]
    fn search_is_keyless_unless_the_chosen_search_has_its_key() {
        let mut s = Settings::default();
        assert_eq!(s.web.search, SearchProvider::Keyless);
        let both = Keys::default().with(KeyKind::Brave, "b").with(KeyKind::Serper, "s");
        assert_eq!(s.search(&both, true).0, Search::Keyless);
        s.web.search = SearchProvider::Brave;
        assert_eq!(s.search(&both, true).0, Search::Brave(Some("b".into())));
        assert_eq!(s.search(&Keys::default(), true).0, Search::Keyless);
        s.web.search = SearchProvider::Serper;
        assert_eq!(s.search(&both, true).0, Search::Serper(Some("s".into())), "each search takes its own key");
        assert_eq!(s.search(&Keys::default().with(KeyKind::Brave, "b"), true).0, Search::Keyless, "never another's");
        s.web.search = SearchProvider::Brave;
        let dir = tempfile::tempdir().unwrap();
        s.save(dir.path()).unwrap();
        assert!(std::fs::read_to_string(settings_path(dir.path())).unwrap().contains("search = \"brave\""));
    }

    #[test]
    fn upstream_must_be_http() {
        assert!(check_upstream("upstream", "").is_ok());
        assert!(check_upstream("upstream", "http://127.0.0.1:8080").is_ok());
        assert!(check_upstream("upstream", "api.anthropic.com").is_err());
        assert_eq!(check_upstream("OpenAI upstream", "api.openai.com/v1").unwrap_err(), "the OpenAI upstream must be an http(s) URL, not \"api.openai.com/v1\"");
    }
}
