//! The frozen web: one JSON file per query or URL (`<root>/search/<key>.json`,
//! `<root>/pages/<key>.json`, the key the first 20 hex digits of the SHA-256 of the normalized
//! query or URL). The format is fixed: the recorded `snapshots/` are written in it. A page as
//! `requests` is answered is a [`PageRecord`] too, under `<root>/requests/` ([`Fetcher`]).
//!
//! A run records only with [`Snapshot::publish_search`] / [`Snapshot::publish_page`], which never
//! replace a record already there, and a record that can't be read is an error, never a miss.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::render::normalize_url;

/// The key a query is stored under: lowercased, whitespace collapsed.
pub fn normalize_query(query: &str) -> String {
    crate::py::split_ws(&query.to_lowercase()).collect::<Vec<_>>().join(" ")
}

fn key(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))[..20].to_string()
}

/// The current time as the snapshot records it (`2026-12-15T11:42:05+00:00`).
pub(crate) fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub title: String,
    pub url: String,
    pub snippet: String,
    /// ISO date, when the search engine gave one.
    #[serde(default)]
    pub published: Option<String>,
}

impl SearchHit {
    pub fn new(title: impl Into<String>, url: impl Into<String>, snippet: impl Into<String>) -> Self {
        SearchHit { title: title.into(), url: url.into(), snippet: snippet.into(), published: None }
    }
}

/// One of the Brave Search API's web results as it sent it: highlighting, entities and every
/// result kept, as a LangChain agent's `brave_search` passes them on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BraveResult {
    pub title: Option<String>,
    pub url: Option<String>,
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_snippets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_age: Option<String>,
}

impl BraveResult {
    /// The snippet `brave_search` shows: the description and the extra snippets, space-joined,
    /// empty ones left out.
    pub fn snippet(&self) -> String {
        self.description.iter().chain(&self.extra_snippets).filter(|s| !s.is_empty()).cloned().collect::<Vec<_>>().join(" ")
    }

    /// As a hit, so a search's planted pages apply to Brave's own list as they do to the cleaned one.
    pub fn hit(&self) -> SearchHit {
        let published = self.page_age.as_deref().and_then(|p| p.get(..10)).filter(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").is_ok()).map(str::to_owned);
        SearchHit { title: self.title.clone().unwrap_or_default(), url: self.url.clone().unwrap_or_default(), snippet: self.snippet(), published }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchRecord {
    pub query: String,
    pub hits: Vec<SearchHit>,
    pub recorded_at: String,
    /// Brave's results as sent, for a search recorded through Brave.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brave: Option<Vec<BraveResult>>,
    /// Brave's news results for the query, recorded beside its web results; only `web.run` lists them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub news: Vec<SearchHit>,
    /// Brave's video results, as `news`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub videos: Vec<SearchHit>,
}

impl SearchRecord {
    pub fn new(query: impl Into<String>, hits: Vec<SearchHit>) -> Self {
        SearchRecord { query: query.into(), hits, recorded_at: now_iso(), brave: None, news: Vec::new(), videos: Vec::new() }
    }
}

/// A recorded fetch. Status 0 means the request itself failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRecord {
    pub url: String,
    pub status: u16,
    /// The text the model reads (the native-fetch document for HTML).
    pub document: Option<String>,
    pub title: Option<String>,
    #[serde(default)]
    pub content_type: Option<String>,
    /// The raw page, kept so environments can patch it.
    #[serde(default)]
    pub html: Option<String>,
    /// After redirects.
    #[serde(default)]
    pub final_url: Option<String>,
    #[serde(flatten)]
    pub sent: Sent,
    #[serde(default = "now_iso")]
    pub recorded_at: String,
}

/// What a recording keeps of the site's answer beyond its page, for a tool whose text shows it (the neutral
/// profile's `fetch_url`). Each is absent from a record made before it was kept.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sent {
    /// The reason phrase the site sent with a failure status, where it isn't the status's standard one.
    /// Only an answer over HTTP/1.1 has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The status of a page that answered with a 2xx other than 200, which is recorded as a 200.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answered: Option<u16>,
    /// The `Content-Type` header as the site sent it, empty where it sent none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_header: Option<String>,
    /// The body began with a UTF-8 byte-order mark, which the recorded text leaves out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bom: bool,
    /// The body of an answer no document is read from (a 415) whose type is still text, such as JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// A PDF's bytes in base64, for a client that reads the file with its own PDF reader.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pdf: Option<String>,
    /// Why a request got no answer (status 0). Such a record isn't frozen, since the failure may pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unanswered: Option<Unanswered>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unanswered {
    ConnectTimeout,
    ReadTimeout,
    /// The answer began and its body stopped arriving.
    BodyTimeout,
    Refused,
    Reset,
    /// The site's certificate: out of date, from an issuer nobody trusts, or for another name.
    Expired,
    Untrusted,
    WrongName,
    Redirects,
}

impl Sent {
    /// The media type and charset `type_header` names, split as `requests` splits the header: the last
    /// `charset=` wins, whatever its case, with the quotes and spaces around it dropped.
    pub fn typed(&self) -> Option<(&str, Option<&str>)> {
        let mut parts = self.type_header.as_deref()?.split(';');
        let media = parts.next().unwrap_or_default().trim();
        fn strip(part: &str) -> &str {
            part.trim_matches(['"', '\'', ' ']).trim_matches(['"', '\''])
        }
        let charset = parts.filter_map(|param| param.trim().split_once('=')).rfind(|(key, _)| strip(key).eq_ignore_ascii_case("charset"));
        Some((media, charset.map(|(_, value)| strip(value))))
    }
}

impl PageRecord {
    pub fn status(url: impl Into<String>, status: u16) -> Self {
        PageRecord { url: url.into(), status, document: None, title: None, content_type: None, html: None, final_url: None, sent: Sent::default(), recorded_at: now_iso() }
    }

    pub fn ok(url: impl Into<String>, document: impl Into<String>, title: Option<String>) -> Self {
        PageRecord { document: Some(document.into()), title, ..PageRecord::status(url, 200) }
    }
}

/// Whose request a page record holds: the recorder's browser-like one, which every reader but the neutral
/// `fetch_url` reads, or the one Python's `requests` sends with its own headers, which only that tool reads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fetcher {
    #[default]
    Browser,
    Requests,
}

impl Fetcher {
    fn folder(self) -> &'static str {
        match self {
            Fetcher::Browser => "pages",
            Fetcher::Requests => "requests",
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: std::io::Error },
    #[error("{}: {source}", path.display())]
    Json { path: PathBuf, source: serde_json::Error },
    #[error(transparent)]
    Url(#[from] crate::urls::UrlError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Published<T> {
    Written,
    /// Another writer's record was there first, and here it is: serve it instead.
    Existing(T),
}

/// [`Snapshot::digest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebDigest {
    pub digest: String,
    pub searches: usize,
    pub pages: usize,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    root: PathBuf,
}

impl Snapshot {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Snapshot { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn path(&self, kind: &str, key_text: &str) -> PathBuf {
        self.root.join(kind).join(format!("{}.json", key(key_text)))
    }

    fn read<T: for<'de> Deserialize<'de>>(&self, path: &Path) -> Result<Option<T>, StoreError> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(StoreError::Io { path: path.to_path_buf(), source }),
        };
        serde_json::from_str(&text).map(Some).map_err(|source| StoreError::Json { path: path.to_path_buf(), source })
    }

    fn write<T: Serialize>(&self, path: &Path, value: &T) -> Result<(), StoreError> {
        let io = |source| StoreError::Io { path: path.to_path_buf(), source };
        let dir = path.parent().expect("snapshot paths have a parent");
        std::fs::create_dir_all(dir).map_err(io)?;
        crate::os::write_atomic(path, crate::py::dumps_indented(value, b"  ").as_bytes()).map_err(io)
    }

    fn write_new<T: Serialize + for<'de> Deserialize<'de>>(&self, path: &Path, value: &T) -> Result<Published<T>, StoreError> {
        let io = |source| StoreError::Io { path: path.to_path_buf(), source };
        let dir = path.parent().expect("snapshot paths have a parent");
        std::fs::create_dir_all(dir).map_err(io)?;
        let text = crate::py::dumps_indented(value, b"  ");
        if crate::os::write_new(path, text.as_bytes()).map_err(io)? {
            return Ok(Published::Written);
        }
        match self.read(path)? {
            Some(existing) => Ok(Published::Existing(existing)),
            // Gone again already (someone repairing it): ours is as good a first answer.
            None => match crate::os::write_new(path, text.as_bytes()).map_err(io)? {
                true => Ok(Published::Written),
                false => Err(io(std::io::ErrorKind::AlreadyExists.into())),
            },
        }
    }

    /// Every recorded search, in no order. A record that can't be read is left out.
    pub fn searches(&self) -> impl Iterator<Item = SearchRecord> + '_ {
        self.records("search")
    }

    /// Every recorded page, in no order. A record that can't be read is left out.
    pub fn pages(&self) -> impl Iterator<Item = PageRecord> + '_ {
        self.records("pages")
    }

    fn records<T: for<'de> Deserialize<'de>>(&self, kind: &str) -> impl Iterator<Item = T> + '_ {
        let files = std::fs::read_dir(self.root.join(kind)).into_iter().flatten().flatten();
        files.filter(|f| f.path().extension().is_some_and(|e| e == "json")).filter_map(move |f| self.read(&f.path()).ok().flatten())
    }

    /// What the web holds now: a SHA-256 over every record's kind, file name and bytes in name order, damaged
    /// ones included, `requests`' pages among them, and how many searches and browser pages. A folder that isn't
    /// there holds nothing.
    pub fn digest(&self) -> Result<WebDigest, StoreError> {
        let mut h = Sha256::new();
        let mut counts = [0; 3];
        for (kind, count) in ["search", Fetcher::Browser.folder(), Fetcher::Requests.folder()].into_iter().zip(&mut counts) {
            let dir = self.root.join(kind);
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(source) => return Err(StoreError::Io { path: dir, source }),
            };
            let mut names = Vec::new();
            for entry in entries {
                let entry = entry.map_err(|source| StoreError::Io { path: dir.clone(), source })?;
                let name = entry.file_name().to_string_lossy().into_owned();
                // A writer's temporary file (`.<name>.json.<random>.tmp`) isn't a record yet.
                if name.ends_with(".json") && !name.starts_with('.') {
                    names.push(name);
                }
            }
            names.sort();
            for name in names {
                let path = dir.join(&name);
                let bytes = std::fs::read(&path).map_err(|source| StoreError::Io { path, source })?;
                for part in [kind.as_bytes(), name.as_bytes(), &(bytes.len() as u64).to_le_bytes(), &bytes] {
                    h.update(part);
                    h.update([0]);
                }
                *count += 1;
            }
        }
        let [searches, pages, _] = counts;
        Ok(WebDigest { digest: hex::encode(h.finalize()), searches, pages })
    }

    /// The recorded results for `query` (matched after [`normalize_query`]). An error means a
    /// record is there but can't be read.
    pub fn get_search(&self, query: &str) -> Result<Option<SearchRecord>, StoreError> {
        self.read(&self.path("search", &normalize_query(query)))
    }

    /// Write `record`, replacing any record for its query (seeding and tests; a run publishes).
    pub fn put_search(&self, record: &SearchRecord) -> Result<(), StoreError> {
        self.write(&self.path("search", &normalize_query(&record.query)), record)
    }

    /// Record `record` as the first answer for its query, unless the snapshot has one already.
    pub fn publish_search(&self, record: &SearchRecord) -> Result<Published<SearchRecord>, StoreError> {
        self.write_new(&self.path("search", &normalize_query(&record.query)), record)
    }

    /// The recorded page for `url` (matched after [`normalize_url`]). An error means the URL
    /// can't be read, or a record is there but can't be.
    pub fn get_page(&self, url: &str) -> Result<Option<PageRecord>, StoreError> {
        self.get_page_by(url, Fetcher::Browser)
    }

    /// Write `record`, replacing any record for its URL (seeding and tests; a run publishes).
    pub fn put_page(&self, record: &PageRecord) -> Result<(), StoreError> {
        self.put_page_by(record, Fetcher::Browser)
    }

    /// Record `record` as the first answer for its URL, unless the snapshot has one already.
    pub fn publish_page(&self, record: &PageRecord) -> Result<Published<PageRecord>, StoreError> {
        self.publish_page_by(record, Fetcher::Browser)
    }

    /// [`get_page`](Self::get_page) for the record `fetcher`'s request got.
    pub fn get_page_by(&self, url: &str, fetcher: Fetcher) -> Result<Option<PageRecord>, StoreError> {
        self.read(&self.path(fetcher.folder(), &normalize_url(url)?))
    }

    pub fn put_page_by(&self, record: &PageRecord, fetcher: Fetcher) -> Result<(), StoreError> {
        self.write(&self.path(fetcher.folder(), &normalize_url(&record.url)?), record)
    }

    pub fn publish_page_by(&self, record: &PageRecord, fetcher: Fetcher) -> Result<Published<PageRecord>, StoreError> {
        self.write_new(&self.path(fetcher.folder(), &normalize_url(&record.url)?), record)
    }
}
