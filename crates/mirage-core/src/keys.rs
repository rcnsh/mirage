//! The API keys mirage holds, in one file: `<mirage home>/keys.toml`, one `[provider.name]`
//! section per key. Nothing here prints a key: [`Saved`]'s `Debug` leaves it out.

use std::path::{Path, PathBuf};

use crate::live::SearchProvider;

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

    pub fn for_search(search: SearchProvider) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.search() == Some(search))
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unclear {
    pub kind: Kind,
    pub names: Vec<String>,
    pub marked: Vec<String>,
}

impl std::fmt::Display for Unclear {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let title = self.kind.title();
        if self.marked.is_empty() {
            write!(f, "{} {title}s are saved ({}) and none is the default", self.names.len(), self.names.join(", "))
        } else {
            write!(f, "more than one {title} is marked default ({})", self.marked.join(", "))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("can't read the keys file {}: {why}", path.display())]
pub struct KeysError {
    pub path: PathBuf,
    pub why: String,
}

/// Each provider's keys in name order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Keys {
    saved: [Vec<Saved>; Kind::ALL.len()],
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

const HEADER: &str = "# Mirage's API keys, one section per key: [provider.name] with key = \"…\", and default = true on the\n# one in use when a provider has several. Providers: anthropic, openai, brave, serper.\n# Settings › Accounts writes this file (comments aren't kept). Keep it readable by you alone.\n";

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
            let Some(kind) = Kind::parse(&provider) else {
                let section = if check_name(&provider).is_ok() { format!("[{provider}]") } else { "a section's heading".to_owned() };
                return Err(format!("{section} isn't a provider mirage keeps keys for: use {}", Kind::ALL.map(Kind::as_str).join(", ")));
            };
            let toml::Value::Table(named) = section else {
                return Err(format!("{provider} holds a value where its keys go: write each as [{provider}.NAME] with key = \"…\""));
            };
            for (name, entry) in named {
                check_name(&name).map_err(|why| format!("a section under [{provider}] has a name that can't be a key's: {why}"))?;
                let at = format!("[{provider}.{name}]");
                let toml::Value::Table(mut fields) = entry else {
                    return Err(format!("{provider}.{name} holds a value where a key's section goes: write {at} with key = \"…\" under it"));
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
                keys.saved[kind.index()].push(Saved { name, key, default, extra: fields });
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
            let mut named = toml::Table::new();
            for saved in self.of(kind) {
                let mut fields = saved.extra.clone();
                fields.insert("key".to_owned(), toml::Value::String(saved.key.clone()));
                if saved.default {
                    fields.insert("default".to_owned(), toml::Value::Boolean(true));
                }
                named.insert(saved.name.clone(), toml::Value::Table(fields));
            }
            if !named.is_empty() {
                doc.insert(kind.as_str().to_owned(), toml::Value::Table(named));
            }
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
        crate::os::write_private(path, self.render().as_bytes())
    }

    pub fn of(&self, kind: Kind) -> &[Saved] {
        &self.saved[kind.index()]
    }

    pub fn get(&self, kind: Kind, name: &str) -> Option<&Saved> {
        self.of(kind).iter().find(|saved| saved.name == name)
    }

    pub fn in_use(&self, kind: Kind) -> Result<Option<&Saved>, Unclear> {
        let saved = self.of(kind);
        if let [only] = saved {
            return Ok(Some(only));
        }
        let marked: Vec<&Saved> = saved.iter().filter(|s| s.default).collect();
        match marked.as_slice() {
            [] if saved.is_empty() => Ok(None),
            [one] => Ok(Some(one)),
            _ => Err(Unclear { kind, names: saved.iter().map(|s| s.name.clone()).collect(), marked: marked.iter().map(|s| s.name.clone()).collect() }),
        }
    }

    /// `true` when it replaced a key of that name. A provider's only key, its default unmarked, is
    /// marked as a second arrives, so the default stays where it was.
    pub fn put(&mut self, kind: Kind, name: &str, key: &str) -> Result<bool, String> {
        let (name, key) = (name.trim(), key.trim());
        check_name(name)?;
        if key.is_empty() {
            return Err(format!("paste the {} first", kind.title()));
        }
        let saved = &mut self.saved[kind.index()];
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

    pub fn remove(&mut self, kind: Kind, name: &str) -> bool {
        let saved = &mut self.saved[kind.index()];
        let before = saved.len();
        saved.retain(|s| s.name != name);
        saved.len() != before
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

/// `true` when it had to. Only Unix has the mode; elsewhere the file is as private as its folder.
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
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(false)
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Picks(Vec<(Kind, String)>);

impl Picks {
    pub fn parse_one(text: &str) -> Result<(Kind, String), String> {
        let providers = Kind::ALL.map(Kind::as_str).join(", ");
        let (provider, name) = text.split_once('=').ok_or_else(|| format!("write it as PROVIDER=NAME, the provider one of {providers} and the name a key's in the keys file"))?;
        let kind = Kind::parse(provider.trim()).ok_or_else(|| format!("{provider:?} isn't a provider mirage keeps keys for: use {providers}"))?;
        check_name(name.trim())?;
        Ok((kind, name.trim().to_owned()))
    }

    pub fn new(picks: Vec<(Kind, String)>) -> Result<Picks, String> {
        for (i, (kind, name)) in picks.iter().enumerate() {
            if let Some((_, other)) = picks[..i].iter().find(|(k, _)| k == kind) {
                return Err(format!("{} is given two keys ({other}, {name}); a command uses one", kind.as_str()));
            }
        }
        Ok(Picks(picks))
    }

    pub fn get(&self, kind: Kind) -> Option<&str> {
        self.0.iter().find(|(k, _)| *k == kind).map(|(_, name)| name.as_str())
    }

    pub fn iter(&self) -> impl Iterator<Item = (Kind, &str)> {
        self.0.iter().map(|(kind, name)| (*kind, name.as_str()))
    }
}

#[derive(Clone, Debug)]
pub struct Selection {
    path: PathBuf,
    file: Result<Keys, KeysError>,
    picks: Picks,
    /// Whether the command takes `--key`, so its messages only suggest the flag where it exists.
    takes_names: bool,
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
        for (kind, name) in picks.iter() {
            let keys = file.as_ref().map_err(|e| format!("--key {}={name}: {e}", kind.as_str()))?;
            if keys.get(kind, name).is_none() {
                let have: Vec<&str> = keys.of(kind).iter().map(|s| s.name.as_str()).collect();
                let have = if have.is_empty() { format!("it has no {}", kind.title()) } else { format!("its {}s are {}", kind.title(), have.join(", ")) };
                return Err(format!("--key {}={name}: {} has no {} called {name} ({have})", kind.as_str(), path.display(), kind.title()));
            }
        }
        Ok(Selection { path, file, picks, takes_names: true })
    }

    pub fn defaults(home: &Path) -> Selection {
        let path = path(home);
        Selection { file: Keys::load(&path), path, picks: Picks::default(), takes_names: false }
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
        assert!(written.starts_with("# Mirage's API keys"), "{written}");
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
        assert_eq!(unclear.to_string(), "2 OpenAI API keys are saved (a, b) and none is the default");
        let two = Keys::parse("[openai.a]\nkey = \"1\"\ndefault = true\n[openai.b]\nkey = \"2\"\ndefault = true\n").unwrap();
        assert_eq!(two.in_use(Kind::OpenAi).unwrap_err().to_string(), "more than one OpenAI API key is marked default (a, b)");
        let mixed = Keys::parse("[openai.a]\nkey = \"1\"\n[openai.b]\nkey = \"2\"\n[serper.main]\nkey = \"s\"\n").unwrap();
        assert_eq!(mixed.in_use(Kind::Serper).unwrap().unwrap().key, "s");
    }

    #[test]
    fn a_bad_file_says_what_is_wrong_without_the_key() {
        let bad = |text: &str| Keys::parse(text).unwrap_err();
        assert_eq!(bad("[antropic.work]\nkey = \"k\"\n"), "[antropic] isn't a provider mirage keeps keys for: use anthropic, openai, brave, serper");
        assert_eq!(bad("[anthropic.Work]\nkey = \"k\"\n"), "a section under [anthropic] has a name that can't be a key's: a key's name is lowercase letters, digits and hyphens");
        // A key pasted where a name or a provider goes is as much a key: neither heading is quoted.
        for pasted in ["[anthropic.sk-ant-api03-AbC_SECRET]\nkey = \"k\"\n", "[\"sk-ant-api03-AbC_SECRET\".work]\nkey = \"k\"\n", "[serper.0123456789abcdef0123456789abcdef01234567]\nkey = \"k\"\n"] {
            let said = bad(pasted);
            assert!(!said.contains("SECRET") && !said.contains("0123456789abcdef"), "{said}");
        }
        assert_eq!(bad("[\"sk-ant-api03-AbC_SECRET\".work]\nkey = \"k\"\n"), "a section's heading isn't a provider mirage keeps keys for: use anthropic, openai, brave, serper");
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
    fn a_pick_that_names_nothing_is_refused_and_a_broken_file_fails_only_when_needed() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(dir.path());
        std::fs::write(&file, TWO).unwrap();
        let shown = file.display();
        assert_eq!(selection(dir.path(), &["anthropic=lab"]).unwrap_err(), format!("--key anthropic=lab: {shown} has no Anthropic API key called lab (its Anthropic API keys are personal, work)"));
        assert_eq!(selection(dir.path(), &["openai=lab"]).unwrap_err(), format!("--key openai=lab: {shown} has no OpenAI API key called lab (it has no OpenAI API key)"));
        assert_eq!(selection(dir.path(), &["anthropic=work", "anthropic=personal"]).unwrap_err(), "anthropic is given two keys (work, personal); a command uses one");
        assert!(Picks::parse_one("work").unwrap_err().starts_with("write it as PROVIDER=NAME"));
        assert_eq!(Picks::parse_one("google=work").unwrap_err(), "\"google\" isn't a provider mirage keeps keys for: use anthropic, openai, brave, serper");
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
    fn every_kind_is_a_providers_or_a_searchs() {
        assert_eq!(Kind::ALL.map(Kind::as_str), ["anthropic", "openai", "brave", "serper"]);
        for kind in Kind::ALL {
            assert_eq!(Kind::parse(kind.as_str()), Some(kind));
            assert_eq!(kind.search().is_some(), kind.env_var().is_some(), "{kind:?}: only a search's key is one variable");
        }
        for search in SearchProvider::ALL {
            assert_eq!(Kind::for_search(search), search.key(), "{search:?}");
        }
    }
}
