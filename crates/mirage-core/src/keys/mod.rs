//! The API keys mirage holds, in one file: `<mirage home>/keys.toml`, one `[provider.name]`
//! section per key, and the custom endpoints with theirs ([`endpoint`]). Nothing here prints a key:
//! [`Saved`]'s `Debug` leaves it out.

use std::path::{Path, PathBuf};

use crate::live::SearchProvider;

pub mod endpoint;
mod kept;

pub use endpoint::{Api, Endpoint, KeyHeader};

pub const FILE_NAME: &str = "keys.toml";

pub fn path(home: &Path) -> PathBuf {
    home.join(FILE_NAME)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Anthropic,
    OpenAi,
    Brave,
    Serper,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Anthropic, Kind::OpenAi, Kind::Brave, Kind::Serper];

    /// Its table in the file, and its name in `--key`.
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Anthropic => "anthropic",
            Kind::OpenAi => "openai",
            Kind::Brave => "brave",
            Kind::Serper => "serper",
        }
    }

    pub fn parse(name: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.as_str() == name)
    }

    pub fn title(self) -> &'static str {
        match self {
            Kind::Anthropic => "Anthropic API key",
            Kind::OpenAi => "OpenAI API key",
            Kind::Brave => "Brave Search API key",
            Kind::Serper => "Serper API key",
        }
    }

    pub fn index(self) -> usize {
        Kind::ALL.iter().position(|k| *k == self).expect("every kind is in ALL")
    }

    pub fn search(self) -> Option<SearchProvider> {
        match self {
            Kind::Anthropic | Kind::OpenAi => None,
            Kind::Brave => Some(SearchProvider::Brave),
            Kind::Serper => Some(SearchProvider::Serper),
        }
    }

    /// A search's only. A model provider's credentials in an environment are a key or a token and
    /// a base URL, which its client reads whole (`mirage_model`).
    pub fn env_var(self) -> Option<&'static str> {
        match self {
            Kind::Anthropic | Kind::OpenAi => None,
            Kind::Brave => Some("BRAVE_API_KEY"),
            Kind::Serper => Some("SERPER_API_KEY"),
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct Saved {
    pub name: String,
    pub key: String,
    /// Marked `default = true`. A provider's only key is its default without the mark.
    pub default: bool,
    /// Fields this version doesn't read, kept as written.
    extra: toml::Table,
}

impl std::fmt::Debug for Saved {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Saved").field("name", &self.name).field("key", &"..").field("default", &self.default).finish()
    }
}

impl Saved {
    /// A key's section, `at` its heading as errors show it.
    fn parse(at: &str, name: String, entry: toml::Value) -> Result<Saved, String> {
        let toml::Value::Table(mut fields) = entry else {
            return Err(format!("{} holds a value where a key's section goes: write {at} with key = \"…\" under it", at.trim_start_matches('[').trim_end_matches(']')));
        };
        let key = match fields.remove("key") {
            Some(toml::Value::String(key)) if !key.trim().is_empty() => key.trim().to_owned(),
            Some(toml::Value::String(_)) => return Err(format!("{at}: its key is empty")),
            Some(_) => return Err(format!("{at}: its key must be text in quotes")),
            None => return Err(format!("{at} has no key = \"…\"")),
        };
        let default = match fields.remove("default") {
            None => false,
            Some(toml::Value::Boolean(default)) => default,
            Some(_) => return Err(format!("{at}: default is true or false")),
        };
        Ok(Saved { name, key, default, extra: fields })
    }

    fn render(&self) -> toml::Value {
        let mut fields = self.extra.clone();
        fields.insert("key".to_owned(), toml::Value::String(self.key.clone()));
        if self.default {
            fields.insert("default".to_owned(), toml::Value::Boolean(true));
        }
        toml::Value::Table(fields)
    }
}

/// The key in use among `saved`: the only one, else the one marked default. `one` and `several` are what an
/// error calls them.
fn in_use<'a>(saved: &'a [Saved], one: &str, several: &str) -> Result<Option<&'a Saved>, String> {
    let names = |saved: &[&Saved]| saved.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ");
    let all: Vec<&Saved> = saved.iter().collect();
    let marked: Vec<&Saved> = saved.iter().filter(|s| s.default).collect();
    match (all.as_slice(), marked.as_slice()) {
        ([], _) => Ok(None),
        ([only], _) | (_, [only]) => Ok(Some(only)),
        (all, []) => Err(format!("{} {several} are saved ({}) and none is the default", all.len(), names(all))),
        (_, marked) => Err(format!("more than one {one} is marked default ({})", names(marked))),
    }
}

fn put(saved: &mut Vec<Saved>, name: &str, key: &str, title: &str) -> Result<bool, String> {
    let (name, key) = (name.trim(), key.trim());
    check_name(name)?;
    if key.is_empty() {
        return Err(format!("paste {title} first"));
    }
    if let Some(existing) = saved.iter_mut().find(|s| s.name == name) {
        existing.key = key.to_owned();
        return Ok(true);
    }
    if let [only] = saved.as_mut_slice() {
        only.default = true;
    }
    saved.push(Saved { name: name.to_owned(), key: key.to_owned(), default: false, extra: toml::Table::new() });
    saved.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(false)
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("can't read the keys file {}: {why}", path.display())]
pub struct KeysError {
    pub path: PathBuf,
    pub why: String,
}

/// Each provider's keys in name order, and the endpoints in host order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Keys {
    saved: [Vec<Saved>; Kind::ALL.len()],
    endpoints: Vec<Endpoint>,
}

pub const NAME_MAX: usize = 32;

/// Lowercase letters, digits and hyphens, so `--key` takes a name unquoted and a section heads
/// with it as written. What fails here is never quoted back: it may be a key pasted as a name.
pub fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("give the key a name".to_owned());
    }
    if !name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
        return Err("a key's name is lowercase letters, digits and hyphens".to_owned());
    }
    if name.len() > NAME_MAX {
        return Err(format!("a key's name is at most {NAME_MAX} characters"));
    }
    Ok(())
}

/// How [`HEADER`] opens, in any version of it.
const HEADED: &str = "# Mirage's API keys";

const HEADER: &str = "# Mirage's API keys, one section per key: [provider.name] with key = \"…\", and default = true on the\n# one in use when a provider has several. Providers: anthropic, openai, brave, serper.\n# A custom endpoint is a section named for its host, [\"host\"] with api = \"messages\" or \"responses\"\n# (and label, url, auth), its keys under it as [\"host\".keys.name].\n# Settings › Accounts writes this file too, around what you write in it. Keep it readable by you alone.\n";

/// The host an unquoted `[ai-gateway.vercel.sh]` was meant to name: TOML reads it as nested tables, each
/// holding only the next, down to the table with the endpoint's fields.
fn unquoted_host(first: &str, section: &toml::Value) -> Option<String> {
    let mut path = first.to_owned();
    let mut at = section;
    while let toml::Value::Table(table) = at {
        let mut entries = table.iter();
        let (Some((name, next @ toml::Value::Table(_))), None) = (entries.next(), entries.next()) else { break };
        if name == "keys" || name == "body" {
            break;
        }
        path = format!("{path}.{name}");
        at = next;
    }
    // An endpoint's fields, never a provider's key under a misspelt name (`[antropic.work]`).
    let fields = at.as_table().is_some_and(|t| !t.contains_key("key") && ["label", "url", "auth", "api", "body", "keys"].iter().any(|f| t.contains_key(*f)));
    (path != first && fields && endpoint::check_host(&path).is_ok()).then_some(path)
}

impl Keys {
    /// Errors quote nothing that could be a key: a line by its number, and a heading only where it
    /// passes [`check_name`].
    pub fn parse(text: &str) -> Result<Keys, String> {
        let doc: toml::Table = toml::from_str(text).map_err(|e| {
            // The error's own display quotes the line, which may be the key.
            let line = e.span().map(|span| (text[..span.start.min(text.len())].matches('\n').count() + 1).min(text.lines().count().max(1)));
            match line {
                Some(line) => format!("line {line} isn't TOML ({})", e.message()),
                None => format!("it isn't TOML ({})", e.message()),
            }
        })?;
        let mut keys = Keys::default();
        for (provider, section) in doc {
            if endpoint::is_host(&provider) {
                keys.endpoints.push(Endpoint::parse(&provider, section)?);
                continue;
            }
            let Some(kind) = Kind::parse(&provider) else {
                if let Some(host) = unquoted_host(&provider, &section) {
                    return Err(format!("[{host}] names an endpoint only in quotes, as TOML reads its dots as tables: write [\"{host}\"]"));
                }
                let section = if check_name(&provider).is_ok() { format!("[{provider}]") } else { "a section's heading".to_owned() };
                return Err(format!("{section} isn't a provider mirage keeps keys for: use {}, or name an endpoint for its host", Kind::ALL.map(Kind::as_str).join(", ")));
            };
            let toml::Value::Table(named) = section else {
                return Err(format!("{provider} holds a value where its keys go: write each as [{provider}.NAME] with key = \"…\""));
            };
            for (name, entry) in named {
                check_name(&name).map_err(|why| format!("a section under [{provider}] has a name that can't be a key's: {why}"))?;
                keys.saved[kind.index()].push(Saved::parse(&format!("[{provider}.{name}]"), name, entry)?);
            }
        }
        keys.endpoints.sort_by(|a, b| a.host.cmp(&b.host));
        for (i, endpoint) in keys.endpoints.iter().enumerate() {
            let Some(alias) = endpoint.alias() else { continue };
            if let Some(other) = keys.endpoints[..i].iter().find(|o| o.alias().as_ref() == Some(&alias)) {
                return Err(format!("[\"{}\"] and [\"{}\"] are both labelled {alias}: give one another label", other.host, endpoint.host));
            }
        }
        for saved in &mut keys.saved {
            saved.sort_by(|a, b| a.name.cmp(&b.name));
        }
        Ok(keys)
    }

    pub fn render(&self) -> String {
        let mut doc = toml::Table::new();
        for kind in Kind::ALL {
            let named: toml::Table = self.of(kind).iter().map(|saved| (saved.name.clone(), saved.render())).collect();
            if !named.is_empty() {
                doc.insert(kind.as_str().to_owned(), toml::Value::Table(named));
            }
        }
        for endpoint in &self.endpoints {
            doc.insert(endpoint.host.clone(), endpoint.render());
        }
        format!("{HEADER}{}{}", if doc.is_empty() { "" } else { "\n" }, toml::to_string(&doc).expect("tables of strings and booleans are TOML"))
    }

    pub fn load(path: &Path) -> Result<Keys, KeysError> {
        let error = |why: String| KeysError { path: path.to_path_buf(), why };
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Keys::default()),
            Err(e) => return Err(error(e.to_string())),
        };
        match tighten(path) {
            Ok(true) => tracing::warn!("{} could be read by other users; it is readable by you alone now", path.display()),
            Ok(false) => {}
            Err(e) => tracing::warn!("{} can be read by other users, and that couldn't be changed: {e}", path.display()),
        }
        Keys::parse(&text).map_err(error)
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(folder) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(folder)?;
        }
        let written = std::fs::read_to_string(path).ok().and_then(|text| kept::over(&text, self)).unwrap_or_else(|| self.render());
        crate::os::write_private(path, written.as_bytes())
    }

    pub fn of(&self, kind: Kind) -> &[Saved] {
        &self.saved[kind.index()]
    }

    pub fn get(&self, kind: Kind, name: &str) -> Option<&Saved> {
        self.of(kind).iter().find(|saved| saved.name == name)
    }

    pub fn in_use(&self, kind: Kind) -> Result<Option<&Saved>, String> {
        in_use(self.of(kind), kind.title(), &format!("{}s", kind.title()))
    }

    /// `true` when it replaced a key of that name. A provider's only key, its default unmarked, is
    /// marked as a second arrives, so the default stays where it was.
    pub fn put(&mut self, kind: Kind, name: &str, key: &str) -> Result<bool, String> {
        put(&mut self.saved[kind.index()], name, key, &format!("the {}", kind.title()))
    }

    pub fn remove(&mut self, kind: Kind, name: &str) -> bool {
        let saved = &mut self.saved[kind.index()];
        let before = saved.len();
        saved.retain(|s| s.name != name);
        saved.len() != before
    }

    pub fn endpoints(&self) -> &[Endpoint] {
        &self.endpoints
    }

    pub fn endpoint(&self, host: &str) -> Option<&Endpoint> {
        self.endpoints.iter().find(|e| e.host.eq_ignore_ascii_case(host))
    }

    /// The endpoint at `name`, a host or the short name its label gives.
    pub fn endpoint_named(&self, name: &str) -> Option<&Endpoint> {
        let name = name.trim();
        self.endpoint(name).or_else(|| self.endpoints.iter().find(|e| e.alias().as_deref() == Some(name)))
    }

    pub fn endpoint_mut(&mut self, host: &str) -> Option<&mut Endpoint> {
        self.endpoints.iter_mut().find(|e| e.host.eq_ignore_ascii_case(host))
    }

    /// Adds `endpoint`, or replaces the one at its host. `true` when it replaced one.
    pub fn put_endpoint(&mut self, endpoint: Endpoint) -> Result<bool, String> {
        if let Some(alias) = endpoint.alias()
            && let Some(other) = self.endpoints.iter().find(|o| o.host != endpoint.host && o.alias().as_ref() == Some(&alias))
        {
            return Err(format!("{} is already labelled {alias}: give this one another label", other.host));
        }
        let replaced = self.remove_endpoint(&endpoint.host);
        self.endpoints.push(endpoint);
        self.endpoints.sort_by(|a, b| a.host.cmp(&b.host));
        Ok(replaced)
    }

    /// Adds the endpoint at `url`'s host, or changes the one there, keeping its keys: requests go to `url`
    /// (left unwritten when it is `https://HOST`), in `apis`, the first the default, shown as `label` where one
    /// is given. Its host is the answer.
    pub fn set_endpoint(&mut self, url: &str, label: Option<&str>, apis: &[Api]) -> Result<String, String> {
        let url = url.trim().trim_end_matches('/');
        let mut host = Endpoint::host_of(url)?;
        // A table written by hand may be headed with its scheme's own port, which `host_of` leaves out.
        if self.endpoint(&host).is_none()
            && let Some(there) = self.endpoints.iter().find(|e| endpoint::on_host(&e.host, url).is_ok())
        {
            host.clone_from(&there.host);
        }
        let first = *apis.first().ok_or("pick the API the endpoint serves")?;
        let mut endpoint = self.endpoint(&host).cloned().unwrap_or(Endpoint::new(&host, first)?);
        endpoint.apis = Vec::new();
        for api in apis {
            if !endpoint.apis.contains(api) {
                endpoint.apis.push(*api);
            }
        }
        if endpoint.apis.contains(&Api::Responses) && endpoint.header(Api::Responses) != KeyHeader::Bearer {
            return Err("the Responses API takes its key as a bearer token, and this endpoint sends it as x-api-key".to_owned());
        }
        endpoint.set_url((url != format!("https://{host}")).then_some(url))?;
        endpoint.label = label.map(str::trim).filter(|l| !l.is_empty()).map(str::to_owned);
        self.put_endpoint(endpoint)?;
        Ok(host)
    }

    pub fn remove_endpoint(&mut self, host: &str) -> bool {
        let before = self.endpoints.len();
        self.endpoints.retain(|e| !e.host.eq_ignore_ascii_case(host));
        self.endpoints.len() != before
    }

    pub fn set_default(&mut self, kind: Kind, name: &str) -> Result<(), String> {
        if self.get(kind, name).is_none() {
            return Err(format!("no {} is called {name}", kind.title()));
        }
        for saved in &mut self.saved[kind.index()] {
            saved.default = saved.name == name;
        }
        Ok(())
    }
}

/// `true` when it had to: the mode on Unix, and on Windows the file's permissions, made its owner's alone.
pub fn tighten(path: &Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)?.permissions().mode();
        if mode & 0o077 == 0 {
            return Ok(false);
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Ok(true)
    }
    #[cfg(windows)]
    {
        crate::os::owners_alone(path)
    }
}

/// A file that can't be read is never written over, since that would drop every key it holds.
pub fn edit<T>(path: &Path, change: impl FnOnce(&mut Keys) -> Result<T, String>) -> Result<(T, Keys), String> {
    let mut keys = Keys::load(path).map_err(|e| format!("{e}. Fix the file or delete it, then try again; nothing was saved"))?;
    let done = change(&mut keys)?;
    keys.save(path).map_err(|e| format!("couldn't write {}: {e}", path.display()))?;
    Ok((done, keys))
}

/// Where a key came from, as a log records it: never the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    File(String),
    Environment,
}

impl Source {
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Source::File(name) => serde_json::json!({"source": "file", "name": name}),
            Source::Environment => serde_json::json!({"source": "environment"}),
        }
    }
}

/// What `--key` names a key of: a provider, or an endpoint by its host or short name as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Holder {
    Provider(Kind),
    Endpoint(String),
}

impl Holder {
    pub fn as_str(&self) -> &str {
        match self {
            Holder::Provider(kind) => kind.as_str(),
            Holder::Endpoint(name) => name,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Picks(Vec<(Holder, String)>);

impl Picks {
    /// `PROVIDER=NAME`, or `ENDPOINT=NAME` with the endpoint's host or short name; whether that endpoint
    /// exists is the file's to say ([`Selection::open`]).
    pub fn parse_one(text: &str) -> Result<(Holder, String), String> {
        let providers = Kind::ALL.map(Kind::as_str).join(", ");
        let (holder, name) = text.split_once('=').ok_or_else(|| format!("write it as PROVIDER=NAME, the provider one of {providers} or an endpoint, and the name a key's in the keys file"))?;
        let holder = holder.trim();
        let holder = match Kind::parse(holder) {
            Some(kind) => Holder::Provider(kind),
            None if check_name(holder).is_ok() || endpoint::check_host(&holder.to_ascii_lowercase()).is_ok() => Holder::Endpoint(holder.to_ascii_lowercase()),
            None => return Err(format!("that isn't a provider mirage keeps keys for ({providers}) or an endpoint's host or short name")),
        };
        check_name(name.trim())?;
        Ok((holder, name.trim().to_owned()))
    }

    pub fn new(picks: Vec<(Holder, String)>) -> Result<Picks, String> {
        for (i, (holder, name)) in picks.iter().enumerate() {
            if let Some((_, other)) = picks[..i].iter().find(|(h, _)| h == holder) {
                return Err(format!("{} is given two keys ({other}, {name}); a command uses one", holder.as_str()));
            }
        }
        Ok(Picks(picks))
    }

    pub fn get(&self, kind: Kind) -> Option<&str> {
        self.0.iter().find(|(h, _)| *h == Holder::Provider(kind)).map(|(_, name)| name.as_str())
    }

    pub fn iter(&self) -> impl Iterator<Item = (&Holder, &str)> {
        self.0.iter().map(|(holder, name)| (holder, name.as_str()))
    }
}

#[derive(Clone, Debug)]
pub struct Selection {
    path: PathBuf,
    file: Result<Keys, KeysError>,
    picks: Picks,
    /// The endpoint picks by host, each checked against the file.
    endpoint_picks: Vec<(String, String)>,
    /// Whether the command takes `--key`, so its messages only suggest the flag where it exists.
    takes_names: bool,
    /// The app's order: a saved default before the environment's key.
    saved_first: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pick<'a> {
    File(&'a Saved),
    Environment,
    Nothing,
}

impl Pick<'_> {
    pub fn source(&self) -> Option<Source> {
        match self {
            Pick::File(saved) => Some(Source::File(saved.name.clone())),
            Pick::Environment => Some(Source::Environment),
            Pick::Nothing => None,
        }
    }
}

impl Selection {
    pub fn open(home: &Path, picks: Picks) -> Result<Selection, String> {
        let path = path(home);
        let file = Keys::load(&path);
        let mut endpoint_picks = Vec::new();
        for (holder, name) in picks.iter() {
            let keys = file.as_ref().map_err(|e| format!("--key {}={name}: {e}", holder.as_str()))?;
            match holder {
                Holder::Provider(kind) => {
                    if keys.get(*kind, name).is_none() {
                        let have: Vec<&str> = keys.of(*kind).iter().map(|s| s.name.as_str()).collect();
                        let have = if have.is_empty() { format!("it has no {}", kind.title()) } else { format!("its {}s are {}", kind.title(), have.join(", ")) };
                        return Err(format!("--key {}={name}: {} has no {} called {name} ({have})", kind.as_str(), path.display(), kind.title()));
                    }
                }
                Holder::Endpoint(named) => {
                    let Some(endpoint) = keys.endpoint_named(named) else {
                        let providers = Kind::ALL.map(Kind::as_str).join(", ");
                        let endpoints: Vec<&str> = keys.endpoints().iter().map(|e| e.host.as_str()).collect();
                        let endpoints = if endpoints.is_empty() { "it has no endpoints".to_owned() } else { format!("its endpoints are {}", endpoints.join(", ")) };
                        return Err(format!("--key {named}={name}: {named} is no provider ({providers}) and {} has no endpoint called {named} ({endpoints})", path.display()));
                    };
                    if endpoint.key(name).is_none() {
                        let have: Vec<&str> = endpoint.keys().iter().map(|s| s.name.as_str()).collect();
                        let have = if have.is_empty() { "it has no keys".to_owned() } else { format!("its keys are {}", have.join(", ")) };
                        return Err(format!("--key {named}={name}: {} has no key called {name} ({have})", endpoint.host));
                    }
                    if let Some((_, other)) = endpoint_picks.iter().find(|(host, _)| *host == endpoint.host) {
                        return Err(format!("{} is given two keys ({other}, {name}); a command uses one", endpoint.host));
                    }
                    endpoint_picks.push((endpoint.host.clone(), name.to_owned()));
                }
            }
        }
        Ok(Selection { path, file, picks, endpoint_picks, takes_names: true, saved_first: false })
    }

    pub fn defaults(home: &Path) -> Selection {
        let path = path(home);
        Selection { file: Keys::load(&path), path, picks: Picks::default(), endpoint_picks: Vec::new(), takes_names: false, saved_first: false }
    }

    /// The app's: `file`'s default key before the environment's, since the app's environment is only ever the
    /// login shell's, and no `--key`.
    pub fn saved_first(home: &Path, file: Result<Keys, KeysError>) -> Selection {
        Selection { path: path(home), file, picks: Picks::default(), endpoint_picks: Vec::new(), takes_names: false, saved_first: true }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn named(&self, kind: Kind) -> Option<&str> {
        self.picks.get(kind)
    }

    pub fn pick(&self, kind: Kind, in_environment: bool) -> Result<Pick<'_>, String> {
        if let Some(name) = self.picks.get(kind) {
            let saved = self.file.as_ref().ok().and_then(|keys| keys.get(kind, name));
            return Ok(Pick::File(saved.expect("open checked every pick")));
        }
        if self.saved_first
            && let Ok(Ok(Some(saved))) = self.file.as_ref().map(|keys| keys.in_use(kind))
        {
            return Ok(Pick::File(saved));
        }
        if in_environment {
            return Ok(Pick::Environment);
        }
        let keys = self.file.as_ref().map_err(|e| e.to_string())?;
        match keys.in_use(kind) {
            Ok(Some(saved)) => Ok(Pick::File(saved)),
            Ok(None) => Ok(Pick::Nothing),
            Err(unclear) => {
                let name_one = if self.takes_names { format!("name one with --key {}=NAME, or ", kind.as_str()) } else { String::new() };
                Err(format!("{unclear} in {}: {name_one}mark one default = true", self.path.display()))
            }
        }
    }

    /// The endpoint at `host`, as the file has it. An endpoint lives only in the file, so a file that can't be
    /// read has none.
    pub fn endpoint(&self, host: &str) -> Result<&Endpoint, String> {
        let keys = self.file.as_ref().map_err(|e| e.to_string())?;
        keys.endpoint(host).ok_or_else(|| format!("{} has no endpoint for {host}: add [\"{host}\"] with its api", self.path.display()))
    }

    /// Every endpoint the file has; none when it can't be read.
    pub fn endpoints(&self) -> &[Endpoint] {
        self.file.as_ref().map_or(&[], |keys| keys.endpoints())
    }

    /// The key a call to the endpoint at `host` sends: the one `--key` named, else its default. `Pick::Nothing`
    /// is an endpoint with no keys.
    pub fn endpoint_key(&self, host: &str) -> Result<Pick<'_>, String> {
        let endpoint = self.endpoint(host)?;
        if let Some((_, name)) = self.endpoint_picks.iter().find(|(h, _)| h == &endpoint.host) {
            return Ok(Pick::File(endpoint.key(name).expect("open checked every pick")));
        }
        match endpoint.in_use() {
            Ok(Some(saved)) => Ok(Pick::File(saved)),
            Ok(None) => Ok(Pick::Nothing),
            Err(unclear) => {
                let name_one = if self.takes_names { format!("name one with --key {}=NAME, or ", endpoint.alias().unwrap_or_else(|| endpoint.host.clone())) } else { String::new() };
                Err(format!("{unclear} in {}: {name_one}mark one default = true", self.path.display()))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO: &str = "[anthropic.work]\nkey = \"sk-ant-work\"\ndefault = true\n\n[anthropic.personal]\nkey = \" sk-ant-personal \"\nnote = \"mine\"\n\n[brave.main]\nkey = \"b\"\n";

    fn names(keys: &Keys, kind: Kind) -> Vec<&str> {
        keys.of(kind).iter().map(|s| s.name.as_str()).collect()
    }

    #[test]
    fn the_file_reads_as_a_section_per_key_and_writes_back_the_same() {
        let keys = Keys::parse(TWO).unwrap();
        assert_eq!(names(&keys, Kind::Anthropic), ["personal", "work"]);
        assert_eq!(keys.get(Kind::Anthropic, "personal").unwrap().key, "sk-ant-personal", "trimmed");
        assert_eq!(keys.in_use(Kind::Anthropic).unwrap().unwrap().name, "work");
        assert_eq!(keys.in_use(Kind::Brave).unwrap().unwrap().name, "main", "an only key needs no mark");
        assert_eq!(keys.in_use(Kind::OpenAi), Ok(None));
        let written = keys.render();
        assert!(written.starts_with(HEADED), "{written}");
        assert_eq!(
            written.strip_prefix(HEADER).unwrap(),
            "\n[anthropic.personal]\nkey = \"sk-ant-personal\"\nnote = \"mine\"\n\n[anthropic.work]\ndefault = true\nkey = \"sk-ant-work\"\n\n[brave.main]\nkey = \"b\"\n"
        );
        assert_eq!(Keys::parse(&written).unwrap(), keys);
        assert_eq!(Keys::parse(&Keys::default().render()).unwrap(), Keys::default(), "no keys is a file with only its comment");
    }

    #[test]
    fn several_keys_need_exactly_one_marked_default() {
        let none = Keys::parse("[openai.a]\nkey = \"1\"\n[openai.b]\nkey = \"2\"\n").unwrap();
        let unclear = none.in_use(Kind::OpenAi).unwrap_err();
        assert_eq!(unclear, "2 OpenAI API keys are saved (a, b) and none is the default");
        let two = Keys::parse("[openai.a]\nkey = \"1\"\ndefault = true\n[openai.b]\nkey = \"2\"\ndefault = true\n").unwrap();
        assert_eq!(two.in_use(Kind::OpenAi).unwrap_err(), "more than one OpenAI API key is marked default (a, b)");
        let mixed = Keys::parse("[openai.a]\nkey = \"1\"\n[openai.b]\nkey = \"2\"\n[serper.main]\nkey = \"s\"\n").unwrap();
        assert_eq!(mixed.in_use(Kind::Serper).unwrap().unwrap().key, "s");
    }

    #[test]
    fn a_bad_file_says_what_is_wrong_without_the_key() {
        let bad = |text: &str| Keys::parse(text).unwrap_err();
        assert_eq!(bad("[antropic.work]\nkey = \"k\"\n"), "[antropic] isn't a provider mirage keeps keys for: use anthropic, openai, brave, serper, or name an endpoint for its host");
        let quote = "[ai-gateway.vercel.sh] names an endpoint only in quotes, as TOML reads its dots as tables: write [\"ai-gateway.vercel.sh\"]";
        assert_eq!(bad("[ai-gateway.vercel.sh]\napi = \"messages\"\n"), quote);
        assert_eq!(bad("[ai-gateway.vercel.sh.keys.pass]\nkey = \"vck\"\n"), quote, "a key's section under it too");
        assert_eq!(bad("[ai-gateway.vercel.sh]\nauth = \"bearer\"\n"), quote, "whichever of its fields it holds");
        assert_eq!(bad("[ai-gateway.vercel.sh.body]\nprovider = 1\n"), quote, "its body is no part of the host");
        assert_eq!(bad("[anthropic.Work]\nkey = \"k\"\n"), "a section under [anthropic] has a name that can't be a key's: a key's name is lowercase letters, digits and hyphens");
        // A key pasted where a name or a provider goes is as much a key: neither heading is quoted.
        for pasted in ["[anthropic.sk-ant-api03-AbC_SECRET]\nkey = \"k\"\n", "[\"sk-ant-api03-AbC_SECRET\".work]\nkey = \"k\"\n", "[serper.0123456789abcdef0123456789abcdef01234567]\nkey = \"k\"\n"] {
            let said = bad(pasted);
            assert!(!said.contains("SECRET") && !said.contains("0123456789abcdef"), "{said}");
        }
        assert_eq!(
            bad("[\"sk-ant-api03-AbC_SECRET\".work]\nkey = \"k\"\n"),
            "a section's heading isn't a provider mirage keeps keys for: use anthropic, openai, brave, serper, or name an endpoint for its host"
        );
        assert_eq!(bad("[serper.0123456789abcdef0123456789abcdef01234567]\nkey = \"k\"\n"), "a section under [serper] has a name that can't be a key's: a key's name is at most 32 characters");
        assert_eq!(bad("[anthropic.work]\n"), "[anthropic.work] has no key = \"…\"");
        assert_eq!(bad("[anthropic.work]\nkey = \" \"\n"), "[anthropic.work]: its key is empty");
        assert_eq!(bad("[anthropic.work]\nkey = 7\n"), "[anthropic.work]: its key must be text in quotes");
        assert_eq!(bad("[anthropic.work]\nkey = \"k\"\ndefault = \"yes\"\n"), "[anthropic.work]: default is true or false");
        assert_eq!(bad("anthropic = \"sk-ant-secret\"\n"), "anthropic holds a value where its keys go: write each as [anthropic.NAME] with key = \"…\"");
        assert_eq!(bad("[anthropic]\nwork = \"sk-ant-secret\"\n"), "anthropic.work holds a value where a key's section goes: write [anthropic.work] with key = \"…\" under it");
        // A key pasted without its quotes: the parser's own message would quote the line.
        let unquoted = bad("[anthropic.work]\nkey = sk-ant-secret-value\n");
        assert!(unquoted.starts_with("line 2 isn't TOML ("), "{unquoted}");
        // The line is the one the mistake is on, wherever on it the parser points.
        assert!(bad("[openai.a]\nkey = \"1\"\nkey = \"2\"\n").starts_with("line 3 isn't TOML ("));
        assert!(bad("[openai.a]\nkey = \"1\"\n\n[openai.a]\nkey = \"2\"\n").starts_with("line 4 isn't TOML ("));
        assert!(bad("[openai.a\n").starts_with("line 1 isn't TOML ("));
        assert!(!unquoted.contains("secret"), "{unquoted}");
        assert!(!format!("{:?}", Keys::parse(TWO).unwrap()).contains("sk-ant"), "Debug never prints a key");
    }

    #[test]
    fn keys_are_added_replaced_made_default_and_removed() {
        let mut keys = Keys::default();
        assert_eq!(keys.put(Kind::Anthropic, " main ", " k1 "), Ok(false));
        assert!(!keys.of(Kind::Anthropic)[0].default, "an only key is the default unmarked");
        assert_eq!(keys.put(Kind::Anthropic, "work", "k2"), Ok(false));
        assert_eq!(keys.in_use(Kind::Anthropic).unwrap().unwrap().name, "main", "the key in use stays in use");
        assert_eq!(keys.put(Kind::Anthropic, "main", "k3"), Ok(true));
        assert_eq!((keys.get(Kind::Anthropic, "main").unwrap().key.as_str(), keys.in_use(Kind::Anthropic).unwrap().unwrap().name.as_str()), ("k3", "main"));
        keys.set_default(Kind::Anthropic, "work").unwrap();
        assert_eq!(keys.in_use(Kind::Anthropic).unwrap().unwrap().name, "work");
        assert_eq!(keys.set_default(Kind::Anthropic, "gone").unwrap_err(), "no Anthropic API key is called gone");
        assert_eq!(keys.put(Kind::Anthropic, "Bad Name", "k").unwrap_err(), "a key's name is lowercase letters, digits and hyphens");
        assert_eq!(keys.put(Kind::Anthropic, "", "k").unwrap_err(), "give the key a name");
        assert_eq!(keys.put(Kind::Brave, "main", " ").unwrap_err(), "paste the Brave Search API key first");
        assert!(keys.remove(Kind::Anthropic, "work"));
        assert!(!keys.remove(Kind::Anthropic, "work"));
        assert_eq!(keys.in_use(Kind::Anthropic).unwrap().unwrap().name, "main", "the one left is the default");
    }

    #[test]
    fn a_change_is_written_around_what_a_person_wrote_into_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("keys.toml");
        let written = || std::fs::read_to_string(&file).unwrap();
        let by_hand = "# Mirage's API keys, as an older mirage headed them.\n# Its second line.\n\n# The team's account.\n[anthropic.work]\nkey = 'sk-ant-work' # rotates in March\ndefault = true\n\n[anthropic.old]\nkey = \"sk-ant-old\"\n\n# Free tier.\n[brave.main]\nkey = \"b\"\n\n[\"ai-gateway.vercel.sh\"]\napi = [\"messages\", \"responses\"] # both\n\n[\"ai-gateway.vercel.sh\".keys.pass]\nkey = \"v\"\n";
        std::fs::write(&file, by_hand).unwrap();

        edit(&file, |keys| keys.put(Kind::Anthropic, "work", "sk-ant-new").map(|_| ())).unwrap();
        let body = by_hand.split_once("\n\n").unwrap().1;
        assert_eq!(written(), format!("{HEADER}\n{}", body.replace("'sk-ant-work'", "\"sk-ant-new\"")), "only the key changed, and the comment at the top is mirage's own");

        edit(&file, |keys| {
            keys.remove(Kind::Anthropic, "old");
            keys.remove(Kind::Brave, "main");
            keys.put(Kind::OpenAi, "main", "sk-1")?;
            keys.endpoint_mut("ai-gateway.vercel.sh").unwrap().apis = vec![endpoint::Api::Responses];
            Ok(())
        })
        .unwrap();
        assert_eq!(
            written(),
            format!(
                "{HEADER}\n# The team's account.\n[anthropic.work]\nkey = \"sk-ant-new\" # rotates in March\ndefault = true\n\n[\"ai-gateway.vercel.sh\"]\napi = \"responses\" # both\n\n[\"ai-gateway.vercel.sh\".keys.pass]\nkey = \"v\"\n\n[openai.main]\nkey = \"sk-1\"\n"
            ),
            "a section that goes takes its comment with it"
        );

        edit(&file, |keys| {
            keys.remove(Kind::Anthropic, "work");
            keys.remove(Kind::OpenAi, "main");
            keys.remove_endpoint("ai-gateway.vercel.sh");
            Ok(())
        })
        .unwrap();
        assert_eq!(written(), HEADER, "no keys is a file with only its comment");
    }

    #[test]
    fn a_change_leaves_every_line_it_doesnt_make() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("keys.toml");
        let saved = |by_hand: &str, change: &dyn Fn(&mut Keys)| {
            std::fs::write(&file, by_hand).unwrap();
            edit(&file, |keys| {
                change(keys);
                Ok(())
            })
            .unwrap();
            std::fs::read_to_string(&file).unwrap().strip_prefix(HEADER).unwrap().trim_start_matches('\n').to_owned()
        };
        let add = |keys: &mut Keys| drop(keys.put(Kind::OpenAi, "main", "o"));
        let added = "\n[openai.main]\nkey = \"o\"\n";

        let above = "[anthropic.work]\n# rotates in March\nkey = \"a\"\n";
        assert_eq!(saved(above, &|keys| drop(keys.put(Kind::Anthropic, "work", "b"))), above.replace("\"a\"", "\"b\""), "a comment above the line that changed");

        let noted = format!("{HEADER}# work rotates in March\n\n[anthropic.work]\nkey = \"a\"\n");
        assert_eq!(saved(&noted, &add), format!("# work rotates in March\n\n[anthropic.work]\nkey = \"a\"\n{added}"), "a comment right under mirage's own");

        let unmarked = "[anthropic.work]\nkey = ' a '\ndefault = false # flip when the trial ends\n\n[\"h.example.com\"]\napi = [\"messages\"]\nlabel = \"\"\n";
        assert_eq!(saved(unmarked, &add), format!("{unmarked}{added}"), "values that read as the keys do stay as written");

        for moved in
            [format!("\n{HEADER}\n[anthropic.work]\nkey = \"a\"\n"), format!("\u{feff}{HEADER}\n[anthropic.work]\nkey = \"a\"\n"), format!("# Mine.\n{HEADER}\n[anthropic.work]\nkey = \"a\"\n")]
        {
            let written = saved(&moved, &add);
            assert!(!written.contains(HEADED) && written.ends_with(&format!("[anthropic.work]\nkey = \"a\"\n{added}")), "the header is written once: {written}");
            assert_eq!(written.contains("# Mine."), moved.contains("# Mine."));
        }

        let filed = "# Billed to the lab card.\n\n# old one\n[anthropic.old]\nkey = \"o\"\n\n# work\n[anthropic.work]\nkey = \"w\"\n\n# The gateways.\n\n[\"h.example.com\"]\napi = \"messages\"\n";
        let without = |name: &'static str| move |keys: &mut Keys| assert!(keys.remove(Kind::Anthropic, name));
        assert_eq!(saved(filed, &without("old")), filed.replace("# old one\n[anthropic.old]\nkey = \"o\"\n\n", ""), "a note on the file stays when the section below it goes");
        assert_eq!(saved(filed, &|keys| assert!(keys.remove_endpoint("h.example.com"))), filed.replace("[\"h.example.com\"]\napi = \"messages\"\n", ""), "at the end where nothing follows");

        let parted = "# note A\n\n[\"h.example.com\"]\napi = \"messages\"\n\n# note B\n\n[\"h.example.com\".keys.k]\nkey = \"k\"\n";
        for after in ["\n# z\n[\"z.example.com\"]\napi = \"messages\"\n", "\n# the end\n"] {
            let written = saved(&format!("{parted}{after}"), &|keys| assert!(keys.remove_endpoint("h.example.com")));
            let comments: Vec<&str> = written.lines().filter(|line| line.starts_with('#')).collect();
            assert_eq!(comments, ["# note A", "# note B", after.trim_start().lines().next().unwrap()], "in the order they were written: {written}");
        }
    }

    #[test]
    fn a_change_keeps_a_file_written_in_toml_s_other_forms() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("keys.toml");
        for by_hand in [
            "# Mine.\r\n[anthropic]\r\nwork = { key = \"a\" } # inline\r\n",
            "anthropic.work.key = \"a\" # dotted\n",
            "[anthropic.work]\nkey = \"a\"\nteam = \"research\" # a field mirage doesn't read\n",
        ] {
            std::fs::write(&file, by_hand).unwrap();
            let ((), keys) = edit(&file, |keys| {
                keys.put(Kind::Anthropic, "personal", "b")?;
                keys.put(Kind::Anthropic, "work", "c").map(|_| ())
            })
            .unwrap();
            let written = std::fs::read_to_string(&file).unwrap();
            assert_eq!(Keys::parse(&written).unwrap(), keys, "{written}");
            assert_eq!(keys.in_use(Kind::Anthropic).unwrap().unwrap().key, "c", "the first key became the default as a second arrived");
            let comment = by_hand.rsplit_once('#').unwrap().1.trim_end();
            assert!(written.contains(comment), "{by_hand:?} became {written:?}");
        }
    }

    #[test]
    fn a_file_that_changed_under_a_save_is_written_fresh() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("keys.toml");
        let keys = Keys::parse("[openai.main]\nkey = \"sk-1\"\n").unwrap();
        std::fs::write(&file, "# A note.\n[openai.main]\nkey = \"sk-1\"\nteam = \"research\"\n").unwrap();
        keys.save(&file).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), keys.render(), "the field it never read isn't its to keep");
        std::fs::write(&file, "[openai.main]\nkey = unquoted\n").unwrap();
        keys.save(&file).unwrap();
        assert_eq!(Keys::load(&file).unwrap(), keys);
    }

    #[test]
    fn the_file_is_private_and_a_broken_one_is_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(&dir.path().join("home"));
        assert_eq!(Keys::load(&file), Ok(Keys::default()), "no file is no keys");
        let ((), saved) = edit(&file, |keys| keys.put(Kind::OpenAi, "main", "sk-1").map(|_| ())).unwrap();
        assert_eq!(Keys::load(&file).unwrap(), saved);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = || std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(), 0o600);
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(Keys::load(&file).unwrap(), saved);
            assert_eq!(mode(), 0o600, "reading it made it private again");
            assert!(!tighten(&file).unwrap(), "nothing left to change");
        }
        std::fs::write(&file, "[openai.main]\nkey = sk-not-quoted\n").unwrap();
        let refused = edit(&file, |keys| keys.put(Kind::OpenAi, "other", "sk-2").map(|_| ())).unwrap_err();
        assert!(refused.starts_with("can't read the keys file ") && refused.ends_with("nothing was saved"), "{refused}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "[openai.main]\nkey = sk-not-quoted\n", "left as it was");
    }

    fn selection(home: &Path, picks: &[&str]) -> Result<Selection, String> {
        Selection::open(home, Picks::new(picks.iter().map(|p| Picks::parse_one(p).unwrap()).collect())?)
    }

    #[test]
    fn a_command_takes_the_named_key_then_the_environment_then_the_default() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(path(dir.path()), TWO).unwrap();
        let plain = selection(dir.path(), &[]).unwrap();
        assert_eq!(plain.pick(Kind::Anthropic, true), Ok(Pick::Environment));
        assert_eq!(plain.pick(Kind::Anthropic, false).unwrap().source(), Some(Source::File("work".into())));
        assert_eq!(plain.pick(Kind::OpenAi, false), Ok(Pick::Nothing));
        let named = selection(dir.path(), &["anthropic=personal"]).unwrap();
        assert_eq!(named.pick(Kind::Anthropic, true).unwrap().source(), Some(Source::File("personal".into())), "the flag beats the environment");
        assert_eq!(named.pick(Kind::Brave, true), Ok(Pick::Environment));
        assert_eq!(Source::File("work".into()).to_json(), serde_json::json!({"source": "file", "name": "work"}));
        assert_eq!(Source::Environment.to_json(), serde_json::json!({"source": "environment"}));
    }

    #[test]
    fn the_app_takes_the_saved_default_then_the_environment() {
        let dir = tempfile::tempdir().unwrap();
        let app = Selection::saved_first(dir.path(), Ok(Keys::parse(TWO).unwrap()));
        assert_eq!(app.pick(Kind::Anthropic, true).unwrap().source(), Some(Source::File("work".into())), "the saved key beats the environment");
        assert_eq!(app.pick(Kind::OpenAi, true), Ok(Pick::Environment));
        assert_eq!(app.pick(Kind::OpenAi, false), Ok(Pick::Nothing));
        let unclear = Selection::saved_first(dir.path(), Ok(Keys::parse("[openai.a]\nkey = \"1\"\n[openai.b]\nkey = \"2\"\n").unwrap()));
        assert_eq!(unclear.pick(Kind::OpenAi, true), Ok(Pick::Environment), "no default is no saved key");
        assert!(unclear.pick(Kind::OpenAi, false).unwrap_err().ends_with(": mark one default = true"));
    }

    #[test]
    fn a_pick_that_names_nothing_is_refused_and_a_broken_file_fails_only_when_needed() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path());
        std::fs::write(&file, TWO).unwrap();
        let shown = file.display();
        assert_eq!(selection(dir.path(), &["anthropic=lab"]).unwrap_err(), format!("--key anthropic=lab: {shown} has no Anthropic API key called lab (its Anthropic API keys are personal, work)"));
        assert_eq!(selection(dir.path(), &["openai=lab"]).unwrap_err(), format!("--key openai=lab: {shown} has no OpenAI API key called lab (it has no OpenAI API key)"));
        assert_eq!(selection(dir.path(), &["anthropic=work", "anthropic=personal"]).unwrap_err(), "anthropic is given two keys (work, personal); a command uses one");
        assert!(Picks::parse_one("work").unwrap_err().starts_with("write it as PROVIDER=NAME"));
        assert_eq!(
            selection(dir.path(), &["google=work"]).unwrap_err(),
            format!("--key google=work: google is no provider (anthropic, openai, brave, serper) and {shown} has no endpoint called google (it has no endpoints)")
        );
        assert!(Picks::parse_one("Not A Name=work").unwrap_err().starts_with("that isn't a provider"));
        std::fs::write(&file, "[openai.a]\nkey = \"1\"\n[openai.b]\nkey = \"2\"\n").unwrap();
        let unclear = selection(dir.path(), &[]).unwrap();
        assert_eq!(
            unclear.pick(Kind::OpenAi, false).unwrap_err(),
            format!("2 OpenAI API keys are saved (a, b) and none is the default in {shown}: name one with --key openai=NAME, or mark one default = true")
        );
        assert_eq!(unclear.pick(Kind::OpenAi, true), Ok(Pick::Environment), "the environment's key needs nothing of the file");
        assert_eq!(Selection::defaults(dir.path()).pick(Kind::OpenAi, false).unwrap_err(), format!("2 OpenAI API keys are saved (a, b) and none is the default in {shown}: mark one default = true"));
        std::fs::write(&file, "not toml at all [\n").unwrap();
        let broken = selection(dir.path(), &[]).unwrap();
        assert_eq!(broken.pick(Kind::Anthropic, true), Ok(Pick::Environment));
        assert!(broken.pick(Kind::Anthropic, false).unwrap_err().starts_with("can't read the keys file "));
        assert!(selection(dir.path(), &["anthropic=work"]).unwrap_err().starts_with("--key anthropic=work: can't read the keys file "));
    }

    #[test]
    fn an_endpoints_key_is_the_named_one_then_its_default() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path());
        let vercel = "[\"ai-gateway.vercel.sh\"]\nlabel = \"Vercel\"\napi = \"messages\"\n[\"ai-gateway.vercel.sh\".keys.pass]\nkey = \"p\"\n[\"ai-gateway.vercel.sh\".keys.standard]\nkey = \"s\"\n";
        std::fs::write(&file, vercel).unwrap();
        let shown = file.display();
        let plain = selection(dir.path(), &[]).unwrap();
        assert_eq!(
            plain.endpoint_key("ai-gateway.vercel.sh").unwrap_err(),
            format!("2 keys for ai-gateway.vercel.sh are saved (pass, standard) and none is the default in {shown}: name one with --key vercel=NAME, or mark one default = true")
        );
        for named in ["vercel=standard", "ai-gateway.vercel.sh=standard"] {
            assert_eq!(selection(dir.path(), &[named]).unwrap().endpoint_key("ai-gateway.vercel.sh").unwrap().source(), Some(Source::File("standard".into())), "{named}");
        }
        assert_eq!(selection(dir.path(), &["vercel=lab"]).unwrap_err(), "--key vercel=lab: ai-gateway.vercel.sh has no key called lab (its keys are pass, standard)");
        assert_eq!(selection(dir.path(), &["vercel=pass", "ai-gateway.vercel.sh=standard"]).unwrap_err(), "ai-gateway.vercel.sh is given two keys (pass, standard); a command uses one");
        assert_eq!(plain.endpoint("elsewhere.example.com").unwrap_err(), format!("{shown} has no endpoint for elsewhere.example.com: add [\"elsewhere.example.com\"] with its api"));
        std::fs::write(&file, "[\"localhost:8080\"]\napi = \"responses\"\n").unwrap();
        assert_eq!(selection(dir.path(), &[]).unwrap().endpoint_key("localhost:8080"), Ok(Pick::Nothing), "an endpoint with no keys sends none");
    }

    #[test]
    fn an_endpoint_is_set_from_its_url_and_keeps_its_keys() {
        let mut keys = Keys::default();
        assert_eq!(keys.set_endpoint("https://AI-Gateway.vercel.sh/", Some("Vercel"), &[Api::Messages, Api::Responses]), Ok("ai-gateway.vercel.sh".to_owned()));
        keys.endpoint_mut("ai-gateway.vercel.sh").unwrap().put_key("pass", "vck").unwrap();
        assert_eq!(keys.set_endpoint("https://ai-gateway.vercel.sh", Some(" "), &[Api::Responses]), Ok("ai-gateway.vercel.sh".to_owned()));
        let endpoint = keys.endpoint("ai-gateway.vercel.sh").unwrap();
        assert_eq!((endpoint.apis.as_slice(), endpoint.label.as_deref(), endpoint.keys().len()), ([Api::Responses].as_slice(), None, 1), "changed in place, its key kept");
        assert!(!keys.render().contains("url ="), "https://HOST is left unwritten: {}", keys.render());
        assert_eq!(keys.set_endpoint("http://localhost:8080/v1", None, &[Api::Responses]), Ok("localhost:8080".to_owned()));
        assert_eq!(keys.endpoint("localhost:8080").unwrap().url(), "http://localhost:8080/v1");
        assert!(keys.set_endpoint("https://vercel/v1", None, &[Api::Messages]).unwrap_err().contains("needs a dot or a port"));
        assert_eq!(keys.set_endpoint("ai-gateway.vercel.sh", None, &[Api::Messages]).unwrap_err(), "give the endpoint's URL, such as https://ai-gateway.vercel.sh");
        assert_eq!(keys.set_endpoint("https://x.example.com", None, &[]).unwrap_err(), "pick the API the endpoint serves");

        let mut keys = Keys::parse("[\"x.example.com:443\"]\napi = \"messages\"\n[\"x.example.com:443\".keys.main]\nkey = \"k\"\n").unwrap();
        assert_eq!(keys.set_endpoint("https://x.example.com/v1", None, &[Api::Responses]), Ok("x.example.com:443".to_owned()));
        assert_eq!((keys.endpoints().len(), keys.endpoints()[0].keys().len()), (1, 1), "the table there is changed, not joined by another for the same host");
    }

    #[test]
    fn every_kind_is_a_providers_or_a_searchs() {
        assert_eq!(Kind::ALL.map(Kind::as_str), ["anthropic", "openai", "brave", "serper"]);
        for kind in Kind::ALL {
            assert_eq!(Kind::parse(kind.as_str()), Some(kind));
            assert_eq!(kind.search().is_some(), kind.env_var().is_some(), "{kind:?}: only a search's key is one variable");
        }
        for search in SearchProvider::ALL {
            assert_eq!(Kind::ALL.into_iter().find(|kind| kind.search() == Some(search)), search.key(), "{search:?}");
        }
    }
}
