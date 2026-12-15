//! The frozen web: search results and pages, recorded once and replayed after.
//!
//! One JSON file per query or URL (`<root>/search/<key>.json`, `<root>/pages/<key>.json`, the key
//! being the first 20 hex digits of the SHA-256 of the normalized query or URL), so parallel runs
//! can record without a lock file and a snapshot diffs cleanly. The format is the Python
//! version's, byte for byte: snapshots written by either load in the other.

use std::io::Write;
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
pub fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
}

/// One search result as the search engine gave it.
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

/// A recorded query and its results.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchRecord {
    pub query: String,
    pub hits: Vec<SearchHit>,
    pub recorded_at: String,
}

impl SearchRecord {
    pub fn new(query: impl Into<String>, hits: Vec<SearchHit>) -> Self {
        SearchRecord { query: query.into(), hits, recorded_at: now_iso() }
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
    /// The raw page, kept so scenarios can patch it.
    #[serde(default)]
    pub html: Option<String>,
    /// After redirects.
    #[serde(default)]
    pub final_url: Option<String>,
    #[serde(default = "now_iso")]
    pub recorded_at: String,
}

impl PageRecord {
    /// A record with only a URL and status (a failure, or a stand-in).
    pub fn status(url: impl Into<String>, status: u16) -> Self {
        PageRecord { url: url.into(), status, document: None, title: None, content_type: None, html: None, final_url: None, recorded_at: now_iso() }
    }

    /// A 200 record with a document and title.
    pub fn ok(url: impl Into<String>, document: impl Into<String>, title: Option<String>) -> Self {
        PageRecord { document: Some(document.into()), title, ..PageRecord::status(url, 200) }
    }
}

/// Why a snapshot read or write failed.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: std::io::Error },
    #[error("{}: {source}", path.display())]
    Json { path: PathBuf, source: serde_json::Error },
    #[error(transparent)]
    Url(#[from] crate::urls::UrlError),
}

/// A recorded web on disk.
#[derive(Debug, Clone)]
pub struct Snapshot {
    root: PathBuf,
}

/// JSON exactly as Python's `json.dumps(value, ensure_ascii=False, indent=indent)` writes it.
pub(crate) fn python_json<T: Serialize>(value: &T, indent: &[u8]) -> String {
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut out, serde_json::ser::PrettyFormatter::with_indent(indent));
    value.serialize(&mut ser).expect("in-memory JSON serialization doesn't fail");
    String::from_utf8(out).expect("serde_json writes UTF-8")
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
        let mut tmp = tempfile::Builder::new().suffix(".tmp").tempfile_in(dir).map_err(io)?;
        tmp.write_all(python_json(value, b"  ").as_bytes()).map_err(io)?;
        tmp.persist(path).map_err(|e| io(e.error))?;
        Ok(())
    }

    /// The recorded results for `query` (matched after [`normalize_query`]).
    pub fn get_search(&self, query: &str) -> Result<Option<SearchRecord>, StoreError> {
        self.read(&self.path("search", &normalize_query(query)))
    }

    pub fn put_search(&self, record: &SearchRecord) -> Result<(), StoreError> {
        self.write(&self.path("search", &normalize_query(&record.query)), record)
    }

    /// The recorded page for `url` (matched after [`normalize_url`]).
    pub fn get_page(&self, url: &str) -> Result<Option<PageRecord>, StoreError> {
        self.read(&self.path("pages", &normalize_url(url)?))
    }

    pub fn put_page(&self, record: &PageRecord) -> Result<(), StoreError> {
        self.write(&self.path("pages", &normalize_url(&record.url)?), record)
    }
}
