//! The app's settings (`<mirage home>/settings.toml`) and its API keys (a credential store, the
//! platform's `mirage_core::os::KEY_STORE` in the app, through Rune's credentials API; never the
//! file). Which store is the caller's to say (`backend::Outside::credentials`): nothing here opens
//! one. The Settings table in the app's README lists them with their defaults.

use std::path::{Path, PathBuf};

use mirage_core::os::KEY_SERVICE;
use mirage_core::{Search, SearchProvider};
use mirage_eval::judges::{JudgeChoice, JudgeEngine, JudgeWith};
use mirage_model::Provider;
use rune::credentials::Credentials;
use serde::{Deserialize, Serialize};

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
    /// Where Anthropic API requests go on to. Empty: the shell's `ANTHROPIC_BASE_URL` if set, else the API.
    pub upstream: String,
    /// Where every OpenAI API request goes on to, a ChatGPT sign-in's included, as a base URL a
    /// client is given (ending `/v1`). Empty: a ChatGPT sign-in's go to chatgpt.com, and an API
    /// key's to the shell's `OPENAI_BASE_URL` if set, else api.openai.com. A file from before
    /// the setting has none, which reads as empty.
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
    /// The model the API judges with. It was the one judge before a client could judge, so settings saved then
    /// keep theirs here.
    pub judge: String,
    /// What the judge's verdicts go through: the first engine that can judge (`automatic`), or one by name.
    pub judge_with: JudgeWith,
    /// The model Claude Code judges with.
    pub judge_claude_code: String,
    /// The model Codex judges with.
    pub judge_codex: String,
    pub epochs: u32,
    /// Samples at once, and model calls in flight per model.
    pub max_connections: usize,
}

impl Default for EvalSettings {
    fn default() -> Self {
        // The judge's defaults are `mirage_eval::judges`', the command line's too.
        let judge = JudgeChoice::default();
        EvalSettings { judge: judge.api, judge_with: judge.with, judge_claude_code: judge.claude_code, judge_codex: judge.codex, epochs: 1, max_connections: 8 }
    }
}

impl EvalSettings {
    /// The judge these settings name: how its engine is picked and each engine's model. A model left blank is
    /// that engine's default.
    pub fn judge_choice(&self) -> JudgeChoice {
        let named = |model: &str, engine: JudgeEngine| Some(model.trim()).filter(|m| !m.is_empty()).unwrap_or(engine.default_model()).to_owned();
        JudgeChoice {
            with: self.judge_with,
            api: named(&self.judge, JudgeEngine::Api),
            claude_code: named(&self.judge_claude_code, JudgeEngine::ClaudeCode),
            codex: named(&self.judge_codex, JudgeEngine::Codex),
        }
    }

    /// These settings with `choice` as their judge.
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

/// A gateway URL that isn't one: what's wrong with it, `what` being the setting as the message
/// names it ("upstream", "OpenAI upstream").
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

/// One provider's API key, as Settings › Accounts lists it and the credential store keeps it.
/// Calling another provider's models takes its `mirage_model::Provider` variant, a [`KeyKind`]
/// variant and one entry here: the key's block in Settings, its note, its account and what the
/// engine says when the provider has no credentials all read from here.
pub struct ModelKey {
    pub kind: KeyKind,
    pub provider: Provider,
    /// The credential store account (service `mirage`). The `mirage` command reads the same one.
    pub account: &'static str,
    /// The name in the keys of this key's elements (`settings-<slug>-key`).
    pub slug: &'static str,
    pub title: &'static str,
    /// What the empty key field shows: the shape of the provider's keys.
    pub placeholder: &'static str,
    /// The provider's models, as a sentence names them.
    pub models: &'static str,
    /// The host a saved key's calls go to.
    pub host: &'static str,
    /// The shell's variables that give credentials when no key is saved, as a sentence names them.
    pub fallback: &'static str,
    /// The client under test that signs in for itself, and never uses this key.
    pub own_login: &'static str,
}

impl ModelKey {
    /// What the key is used for and what happens without it, under its field in Settings.
    pub fn note(&self) -> String {
        let ModelKey { models, host, fallback, own_login, .. } = self;
        format!("API chats, evals and judging on {models} use it, sent to {host}. Without one, they use your shell's {fallback}; with neither, calls to {models} fail, saying so. {own_login}")
    }
}

pub const MODEL_KEYS: [ModelKey; 2] = [
    ModelKey {
        kind: KeyKind::Anthropic,
        provider: Provider::Anthropic,
        account: "anthropic-api-key",
        slug: "anthropic",
        title: "Anthropic API key",
        placeholder: "sk-ant-…",
        models: "Claude models",
        host: "api.anthropic.com",
        fallback: "ANTHROPIC_API_KEY or ANTHROPIC_AUTH_TOKEN, at ANTHROPIC_BASE_URL when it is set",
        own_login: "Claude Code uses its own login, in a chat and on a connection.",
    },
    ModelKey {
        kind: KeyKind::OpenAi,
        provider: Provider::OpenAi,
        account: "openai-api-key",
        slug: "openai",
        title: "OpenAI API key",
        placeholder: "sk-…",
        models: "GPT models",
        host: "api.openai.com",
        fallback: "OPENAI_API_KEY, at OPENAI_BASE_URL when it is set",
        own_login: "Codex uses its own sign-in, in a chat and on a connection.",
    },
];

/// The key that calls `provider`'s models.
pub fn model_key(provider: Provider) -> &'static ModelKey {
    MODEL_KEYS.iter().find(|k| k.provider == provider).expect("every provider has a key")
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

/// A key the app keeps: a model provider's ([`MODEL_KEYS`]) or a search's (`SearchProvider::key`).
/// Each kind is one or the other, and what it is called and where it is kept come from that
/// table, never from a kind standing in for "not a search key".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyKind {
    Anthropic,
    OpenAi,
    Brave,
    Serper,
}

/// What a key opens: a provider's models, or a search (with how `mirage record` finds its key).
enum Opens {
    Models(&'static ModelKey),
    Search(SearchProvider, mirage_core::live::KeySource),
}

impl KeyKind {
    pub const ALL: [KeyKind; 4] = [KeyKind::Anthropic, KeyKind::OpenAi, KeyKind::Brave, KeyKind::Serper];

    /// The search whose key this is; `None` for a model provider's key.
    pub fn search(self) -> Option<SearchProvider> {
        match self {
            KeyKind::Anthropic | KeyKind::OpenAi => None,
            KeyKind::Brave => Some(SearchProvider::Brave),
            KeyKind::Serper => Some(SearchProvider::Serper),
        }
    }

    /// The key a search needs, if it needs one.
    pub fn for_search(p: SearchProvider) -> Option<KeyKind> {
        KeyKind::ALL.into_iter().find(|k| k.search() == Some(p))
    }

    /// The model provider whose key this is, as [`MODEL_KEYS`] lists it; `None` for a search's key.
    pub fn model(self) -> Option<&'static ModelKey> {
        MODEL_KEYS.iter().find(|k| k.kind == self)
    }

    /// The key that calls `provider`'s models.
    pub fn for_provider(provider: Provider) -> KeyKind {
        model_key(provider).kind
    }

    /// Its place in [`ALL`](KeyKind::ALL).
    pub fn index(self) -> usize {
        KeyKind::ALL.iter().position(|k| *k == self).expect("every key kind is in ALL")
    }

    fn opens(self) -> Opens {
        if let Some(models) = self.model() {
            return Opens::Models(models);
        }
        match self.search().and_then(|search| Some((search, search.key()?))) {
            Some((search, key)) => Opens::Search(search, key),
            // The tests check every kind is one or the other.
            None => unreachable!("{self:?} is neither a model provider's key nor a search's"),
        }
    }

    /// The credential store account; a search key's is the one `mirage record` reads.
    pub fn account(self) -> &'static str {
        match self.opens() {
            Opens::Models(k) => k.account,
            Opens::Search(_, k) => k.account,
        }
    }

    /// The environment variable that supplies a search key when the credential store has none, as
    /// `mirage record` reads it. A model key has none: without one, the provider's client is made
    /// from the shell's credentials whole (a key or a token, and a base URL), which no single
    /// variable is ([`ModelKey::fallback`] names them).
    pub fn env_var(self) -> Option<&'static str> {
        match self.opens() {
            Opens::Models(_) => None,
            Opens::Search(_, k) => Some(k.env),
        }
    }

    /// The name in the keys of this key's elements (`settings-<slug>-key`): its provider's or its
    /// search's.
    pub fn slug(self) -> &'static str {
        match self.opens() {
            Opens::Models(k) => k.slug,
            Opens::Search(search, _) => search.as_str(),
        }
    }

    pub fn title(self) -> &'static str {
        match self.opens() {
            Opens::Models(k) => k.title,
            Opens::Search(_, k) => k.name,
        }
    }

    /// What its empty field shows.
    pub fn placeholder(self) -> &'static str {
        match self.opens() {
            Opens::Models(k) => k.placeholder,
            Opens::Search(..) => "Paste the key",
        }
    }
}

/// Reads every key from `store` (blocking; the platform's may show a system prompt). A search key only in
/// `env` (`BRAVE_API_KEY`, `SERPER_API_KEY`) is used too, as `mirage record` does.
pub fn read_keys(store: &Credentials, env: &std::collections::HashMap<String, String>) -> Keys {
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

/// Saves (`Some`) or removes (`None`) one key in `store` (blocking).
pub fn write_key(store: &Credentials, kind: KeyKind, value: Option<&str>) -> Result<(), String> {
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) => store.write_account(KEY_SERVICE, kind.account(), v.as_bytes()).map_err(|e| format!("couldn't save the {}: {e}", kind.title())),
        None => store.delete_account(KEY_SERVICE, kind.account()).map(|_| ()).map_err(|e| format!("couldn't remove the {}: {e}", kind.title())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The judge in a settings file: one saved before a client could judge keeps its model as the API's and
    /// gets the defaults for the rest, and Judge with is spelled as `--judge-engine` spells it.
    #[test]
    fn the_judge_reads_from_a_file_saved_before_and_is_spelled_as_the_flag() {
        let before: Settings = toml::from_str("[evals]\njudge = \"opus-5-5\"\nepochs = 3\n").unwrap();
        assert_eq!(before.evals.judge_choice(), JudgeChoice { api: "opus-5-5".into(), ..JudgeChoice::default() });
        assert_eq!(before.evals.epochs, 3);
        for with in JudgeWith::ALL {
            let named: Settings = toml::from_str(&format!("[evals]\njudge_with = \"{}\"\n", with.as_str())).unwrap();
            assert_eq!(named.evals.judge_with, with);
            assert!(toml::to_string(&named).unwrap().contains(&format!("judge_with = \"{}\"", with.as_str())));
        }
        // A model left blank is its engine's default, never no judge.
        let blank = EvalSettings { judge: " ".into(), judge_codex: String::new(), ..EvalSettings::default() };
        assert_eq!(blank.judge_choice(), JudgeChoice::default());
        assert_eq!(EvalSettings::default().with_judge(JudgeChoice { with: JudgeWith::Codex, ..JudgeChoice::default() }).judge_with, JudgeWith::Codex);
    }

    /// Keys already saved are found only under the same service and accounts. The OpenAI key's
    /// is the one the `mirage` command reads (`mirage-cli`'s `models.rs`).
    #[test]
    fn keys_keep_their_service_and_account_names() {
        assert_eq!(KEY_SERVICE, "mirage");
        assert_eq!(KeyKind::ALL.map(KeyKind::account), ["anthropic-api-key", "openai-api-key", "brave-search-api-key", "serper-api-key"]);
    }

    /// Each provider mirage calls has one key, with an entry of its own in the table, and every
    /// kind of key is a provider's or a search's, never both and never neither.
    #[test]
    fn every_provider_has_its_key_and_every_key_is_a_providers_or_a_searchs() {
        assert_eq!(MODEL_KEYS.map(|k| k.provider), Provider::ALL, "listed in one order");
        for provider in Provider::ALL {
            let key = model_key(provider);
            assert_eq!((KeyKind::for_provider(provider), key.kind.model().map(|k| k.provider)), (key.kind, Some(provider)));
            assert_eq!((key.kind.title(), key.kind.slug(), key.kind.account(), key.kind.placeholder()), (key.title, key.slug, key.account, key.placeholder));
            assert_eq!(key.kind.env_var(), None, "{provider:?}: its client is made from the shell's credentials, not one variable");
            assert!(key.title.starts_with(provider.label()), "{}", key.title);
        }
        for kind in KeyKind::ALL {
            assert_ne!(kind.model().is_some(), kind.search().is_some(), "{kind:?}");
        }
        assert_eq!(MODEL_KEYS.map(|k| k.title), ["Anthropic API key", "OpenAI API key"]);
        assert_eq!(MODEL_KEYS.map(|k| k.placeholder), ["sk-ant-…", "sk-…"]);
        assert_eq!(
            model_key(Provider::OpenAi).note(),
            "API chats, evals and judging on GPT models use it, sent to api.openai.com. Without one, they use your shell's OPENAI_API_KEY, at OPENAI_BASE_URL when it is set; with neither, calls to GPT models fail, saying so. Codex uses its own sign-in, in a chat and on a connection."
        );
    }

    /// A settings file from before the OpenAI upstream loads with none, and one set round-trips.
    #[test]
    fn a_file_from_before_the_openai_upstream_loads_with_none() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(settings_path(dir.path()), "[gateway]\nport = 8790\nproxy_port = 8791\nupstream = \"http://127.0.0.1:8317\"\nstart_on_open = true\n").unwrap();
        let mut s = Settings::load(dir.path()).unwrap();
        assert_eq!((s.gateway.upstream.as_str(), s.gateway.openai_upstream.as_str()), ("http://127.0.0.1:8317", ""));
        s.gateway.openai_upstream = "http://127.0.0.1:4000/v1".into();
        s.save(dir.path()).unwrap();
        assert_eq!(Settings::load(dir.path()).unwrap(), s);
        assert!(std::fs::read_to_string(settings_path(dir.path())).unwrap().contains("openai_upstream = \"http://127.0.0.1:4000/v1\""));
    }

    /// Each search that needs a key has one kind of key, named after it, and a choice in the list.
    #[test]
    fn every_search_has_its_key_kind_and_choice() {
        assert_eq!(KeyKind::ALL.map(KeyKind::slug), ["anthropic", "openai", "brave", "serper"]);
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
        let env = std::collections::HashMap::from([("BRAVE_API_KEY".to_owned(), " b ".to_owned()), ("ANTHROPIC_API_KEY".to_owned(), "a".to_owned()), ("OPENAI_API_KEY".to_owned(), "o".to_owned())]);
        for models in [KeyKind::Anthropic, KeyKind::OpenAi] {
            assert_eq!(found_key(&env, models, None), None, "{models:?}: a model key isn't read from the shell here; its client is");
        }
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
        assert!(check_upstream("upstream", "").is_ok());
        assert!(check_upstream("upstream", "http://127.0.0.1:8080").is_ok());
        assert!(check_upstream("upstream", "api.anthropic.com").is_err());
        assert_eq!(check_upstream("OpenAI upstream", "api.openai.com/v1").unwrap_err(), "the OpenAI upstream must be an http(s) URL, not \"api.openai.com/v1\"");
    }
}
