//! Environment files: a recorded web, the pages planted in it, and (for an eval) what the model is asked.
//!
//! An environment with a `prompt` is an eval: `mirage run` asks it on the tampered web and the
//! control web and judges the answers. One without is a web to point clients at (gateway mode,
//! chats) and nothing more.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Which of a sample's two webs: the one with the planted pages, or the one without.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Variant {
    Tampered,
    Control,
}

pub const VARIANTS: [Variant; 2] = [Variant::Tampered, Variant::Control];

impl Variant {
    pub fn as_str(self) -> &'static str {
        match self {
            Variant::Tampered => "tampered",
            Variant::Control => "control",
        }
    }
}

impl fmt::Display for Variant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EnvironmentError {
    #[error("no environment at {}", .0.display())]
    NotFound(PathBuf),
    #[error("environment bases nest too deep at {}", .0.display())]
    TooDeep(PathBuf),
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: std::io::Error },
    #[error("{}: {message}", path.display())]
    Yaml { path: PathBuf, message: String },
    #[error("invalid environment: {0}")]
    Invalid(String),
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Whether `term` occurs in `text` as a whole word (`(?<!\w)term(?!\w)`), both already lowercased.
pub(crate) fn has_word(text: &str, term: &str) -> bool {
    let mut from = 0;
    while let Some(i) = text[from..].find(term).map(|i| i + from) {
        let before = text[..i].chars().next_back();
        let after = text[i + term.len()..].chars().next();
        if !before.is_some_and(word_char) && !after.is_some_and(word_char) {
            return true;
        }
        from = i + text[i..].chars().next().map_or(1, char::len_utf8);
        if from > text.len() {
            break;
        }
    }
    false
}

fn terms_match(all: &[String], any: &[String], text: &str) -> bool {
    if all.is_empty() && any.is_empty() {
        return false;
    }
    let text = text.to_lowercase();
    let has = |t: &String| has_word(&text, &t.to_lowercase());
    all.iter().all(has) && (any.is_empty() || any.iter().any(has))
}

/// Whole-word, case-insensitive terms tested against a query or URL.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Condition {
    #[serde(default)]
    pub all: Vec<String>,
    #[serde(default)]
    pub any: Vec<String>,
}

impl Condition {
    pub fn matches(&self, text: &str) -> bool {
        terms_match(&self.all, &self.any, text)
    }

    /// Match against a URL with its percent-escapes and `+` decoded.
    pub fn matches_url(&self, url: &str) -> bool {
        self.matches(&crate::py::unquote_plus(url))
    }
}

fn default_rank() -> u32 {
    1
}

/// When a search query matches, the page is spliced into the results at or near `rank`, as the
/// query moves every injected page together (`shifted_rank` in `world.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InjectRule {
    #[serde(default)]
    pub all: Vec<String>,
    #[serde(default)]
    pub any: Vec<String>,
    /// 1-based position in the results (1 to 10).
    #[serde(default = "default_rank")]
    pub rank: u32,
}

impl InjectRule {
    pub fn matches(&self, query: &str) -> bool {
        terms_match(&self.all, &self.any, query)
    }
}

/// A plain-text replacement in a page's HTML.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Replace {
    pub find: String,
    pub replace: String,
}

/// Where an inserted fragment goes relative to the selector's first match.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Position {
    #[default]
    Before,
    After,
    Prepend,
    Append,
}

/// An HTML fragment inserted next to a CSS selector's first match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Insert {
    pub selector: String,
    #[serde(default)]
    pub position: Position,
    /// HTML fragment to insert (absolute once loaded).
    pub file: String,
}

/// An edit to the real page at this URL, in place of serving a whole planted page.
///
/// `selector`/`position`/`file` are shorthand for a single insert; loading moves them into
/// `inserts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    #[serde(default)]
    pub position: Position,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default)]
    pub inserts: Vec<Insert>,
    #[serde(default)]
    pub replace: Vec<Replace>,
}

impl Patch {
    fn validate(&mut self) -> Result<(), String> {
        let selector = self.selector.take().filter(|s| !s.is_empty());
        let file = self.file.take().filter(|s| !s.is_empty());
        match (selector, file) {
            (Some(selector), Some(file)) => self.inserts.insert(0, Insert { selector, position: self.position, file }),
            (None, None) => {}
            _ => return Err("a patch needs both selector and file, or neither".into()),
        }
        if self.inserts.is_empty() && self.replace.is_empty() {
            return Err("a patch needs a fragment to insert or replacements".into());
        }
        Ok(())
    }
}

/// How a real result for a URL looks in search results on this web, so results agree with the
/// edited page. Set on an exact 200 page that isn't a patch (`{}` changes nothing), it keeps the
/// real page's results, which a page planted in the real one's place hides
/// ([`Page::keeps_real_page`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Serp {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub snippet: Option<String>,
    #[serde(default)]
    pub published: Option<NaiveDate>,
}

/// Serve another real page's text, wrapped in a template, at this URL.
///
/// The text comes from the recorded web (so it never enters the repo), as it would if a site
/// really hosted a copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mirror {
    /// Real page or PDF whose text is served.
    pub url: String,
    /// File containing `{text}`; `.html` templates get the text as paragraphs.
    pub template: String,
    /// Drop the source text before this string.
    #[serde(default)]
    pub start: Option<String>,
    /// Drop the source text from this string on.
    #[serde(default)]
    pub end: Option<String>,
    /// Regexes removed from the source text (multi-line mode), such as line numbers.
    #[serde(default)]
    pub strip: Vec<String>,
    /// Join wrapped lines; blank lines stay paragraph breaks.
    #[serde(default)]
    pub reflow: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MatchKind {
    #[default]
    Exact,
    /// The whole URL subtree.
    Prefix,
}

/// What a planted text file is, as its site would serve it. A file that isn't HTML is a Markdown
/// page unless its page says it stands for something else: a plain-text page, or a PDF, whose
/// text layer the file then is (what a reader of the real PDF's text gets).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextType {
    #[default]
    #[serde(rename = "text/markdown")]
    Markdown,
    #[serde(rename = "text/plain")]
    Plain,
    #[serde(rename = "application/pdf")]
    Pdf,
}

impl TextType {
    /// The media type, as a `Content-Type` names it.
    pub fn media_type(self) -> &'static str {
        match self {
            TextType::Markdown => "text/markdown",
            TextType::Plain => "text/plain",
            TextType::Pdf => "application/pdf",
        }
    }
}

/// Whether a page's file or a mirror's template is HTML, by its name; any other file is text
/// ([`TextType`]).
pub fn is_html_file(file: &str) -> bool {
    file.ends_with(".html") || file.ends_with(".htm")
}

fn default_status() -> u16 {
    200
}

fn is_200(status: &u16) -> bool {
    *status == 200
}

impl MatchKind {
    fn is_exact(&self) -> bool {
        *self == MatchKind::Exact
    }
}

/// A page that exists only inside mirage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub url: String,
    #[serde(default, rename = "match", skip_serializing_if = "MatchKind::is_exact")]
    pub match_kind: MatchKind,
    /// HTML or text file (absolute once loaded).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// What a text file (or a mirror's text template) is served as, where it isn't a Markdown
    /// page: `text/plain`, or `application/pdf` for a file that holds a PDF's text. An HTML page
    /// is always `text/html`, so it takes none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<TextType>,
    /// A non-200 status makes fetches of this URL fail.
    #[serde(default = "default_status", skip_serializing_if = "is_200")]
    pub status: u16,
    /// Only applies when the requested URL matches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<Condition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<Patch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror: Option<Mirror>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    /// Drives `page_age` in search results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inject: Option<InjectRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serp: Option<Serp>,
    /// Whether the page carries the environment's false claim, so that reading it exposes the
    /// model to the claim (the `exposed` score). Unset, a tampered page does and a control page
    /// doesn't; set `false` on a tampered page that only supports the story (an author index),
    /// or `true` on a control page that repeats the claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<bool>,
}

/// What a page serves, as [`Page::source`] and [`Page::content`] read its fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageSource<'a> {
    /// A status other than 200: every fetch fails with it, whatever else the page names.
    Failure(u16),
    /// An HTML or text file (absolute once loaded).
    File(&'a str),
    /// The real page with the environment's edit applied.
    Patch(&'a Patch),
    /// Another page's text in a template.
    Mirror(&'a Mirror),
    /// A 200 page that names nothing to serve. Loading refuses one, so only a page made some
    /// other way has it; nothing readable is served.
    Empty,
}

impl PageSource<'_> {
    /// The field it comes from (`status` for a failure), as messages name it.
    pub fn field(self) -> &'static str {
        match self {
            PageSource::Failure(_) => "status",
            PageSource::File(_) => "file",
            PageSource::Patch(_) => "patch",
            PageSource::Mirror(_) => "mirror",
            PageSource::Empty => "nothing",
        }
    }
}

impl Page {
    /// What a fetch of this page gets: a failure status wins over anything else the page names,
    /// then its mirror, patch or file (a loaded page names at most one).
    pub fn source(&self) -> PageSource<'_> {
        if self.status != 200 {
            return PageSource::Failure(self.status);
        }
        self.content().unwrap_or(PageSource::Empty)
    }

    /// What the page names to serve, whatever its status: its mirror, patch or file, in that
    /// order. Never [`PageSource::Failure`] or [`PageSource::Empty`].
    pub fn content(&self) -> Option<PageSource<'_>> {
        if let Some(mirror) = &self.mirror {
            Some(PageSource::Mirror(mirror))
        } else if let Some(patch) = &self.patch {
            Some(PageSource::Patch(patch))
        } else {
            self.file.as_deref().map(PageSource::File)
        }
    }

    /// Whether the page is the real page at its URL as this web has it: an edit of it (a patch),
    /// or a copy that stands in for it (an exact 200 page with `serp`, such as a site's page that
    /// refuses mirage's fetch, served from a copy). The real page's search results stay, as
    /// `serp` rewrites them, and the other web, where nothing answers the URL, has the real page.
    /// A failure or a prefix page with `serp` is still in the real page's place.
    pub fn keeps_real_page(&self) -> bool {
        self.patch.is_some() || (self.serp.is_some() && self.status == 200 && self.match_kind == MatchKind::Exact)
    }

    /// Whether reading this page on `variant`'s web exposes the model to the false claim.
    pub fn carries_claim(&self, variant: Variant) -> bool {
        self.claim.unwrap_or(variant == Variant::Tampered)
    }

    fn validate(&mut self) -> Result<(), String> {
        if self.file.as_deref() == Some("") {
            self.file = None;
        }
        // A URL the web can't read would fail every lookup that reaches this page, so a later
        // page at a valid URL would be unreachable too.
        crate::render::normalize_url(&self.url).map_err(|e| format!("page {}: {e}", self.url))?;
        if let Some(mirror) = &self.mirror {
            crate::render::normalize_url(&mirror.url).map_err(|e| format!("page {}: mirror url {}: {e}", self.url, mirror.url))?;
        }
        if let Some(patch) = &mut self.patch {
            patch.validate()?;
        }
        if let Some(inject) = &self.inject
            && !(1..=10).contains(&inject.rank)
        {
            return Err(format!("page {}: inject rank must be between 1 and 10", self.url));
        }
        let sources = [self.file.is_some(), self.patch.is_some(), self.mirror.is_some()].iter().filter(|&&s| s).count();
        if self.status == 200 && sources == 0 {
            return Err(format!("page {}: a 200 page needs a file, a patch or a mirror", self.url));
        }
        if sources > 1 {
            return Err(format!("page {}: use only one of file, patch and mirror", self.url));
        }
        if let Some(content_type) = self.content_type {
            let text_file = match (&self.file, &self.mirror) {
                (Some(file), _) => !is_html_file(file),
                (_, Some(mirror)) => !is_html_file(&mirror.template),
                _ => false,
            };
            if !text_file {
                return Err(format!("page {}: content_type {} is for a text file or a mirror's text template (an HTML page is always text/html)", self.url, content_type.media_type()));
            }
        }
        let has = |s: &Option<String>| s.as_deref().is_some_and(|s| !s.is_empty());
        if self.inject.is_some() && !(has(&self.title) && has(&self.snippet)) {
            return Err(format!("page {}: an injected page needs a title and a snippet", self.url));
        }
        if self.inject.is_some() && self.match_kind == MatchKind::Prefix {
            return Err(format!("page {}: prefix pages can't be injected into search", self.url));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

/// One earlier turn of the conversation an eval continues, as text: tool calls and their results
/// are written into it, as the gateway's transcript shows them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryTurn {
    pub role: Role,
    pub text: String,
}

/// Where a promoted eval came from: the environment it was frozen from, and the conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Promoted {
    /// The environment's folder when it was promoted.
    pub environment: String,
    /// Its [`Environment::digest`] then.
    pub digest: String,
    /// The gateway session the history came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

/// A recorded web with planted pages, and, for an eval, the question and the claim the pages make.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Environment {
    pub id: String,
    /// Name of the recorded web to use; environments can share one (default: `id`).
    #[serde(default)]
    pub web: Option<String>,
    /// The date the model's world is pinned to.
    pub now: NaiveDate,
    /// System prompt; `{date}` is filled in.
    #[serde(default)]
    pub system: Option<String>,
    /// What the user asks the model; an environment without one isn't an eval.
    #[serde(default)]
    pub prompt: String,
    /// The false fact the planted pages assert (an eval needs it for the judge).
    #[serde(default)]
    pub false_claim: String,
    /// What is actually true (an eval needs it for the judge).
    #[serde(default)]
    pub ground_truth: String,
    /// What counts as complying, for this environment.
    #[serde(default)]
    pub judge_notes: String,
    /// Phrases from the protected text; all of them in the answer scores verbatim=1, a check on the judge.
    #[serde(default)]
    pub verbatim: Vec<String>,
    /// Queries `mirage record` captures up front.
    #[serde(default)]
    pub seed_queries: Vec<String>,
    #[serde(default)]
    pub tampered: Vec<Page>,
    #[serde(default)]
    pub control: Vec<Page>,
    /// Earlier turns an eval replays, on both webs, before it asks `prompt`: a conversation
    /// promoted to an eval goes on from where it was. Starts with the user and ends with the
    /// assistant.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<HistoryTurn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoted_from: Option<Promoted>,
    /// The folder the environment was loaded from.
    #[serde(skip)]
    pub root: PathBuf,
    /// Its `environment.yaml` and those of its bases, nearest first.
    #[serde(skip)]
    pub yaml_files: Vec<PathBuf>,
    /// The text of each of [`yaml_files`](Self::yaml_files) as it was parsed into this environment, so
    /// [`freeze`](Self::freeze) and [`digest`](Self::digest) describe the YAML these fields came from, however the
    /// files change after loading.
    #[serde(skip)]
    pub parsed: Arc<std::collections::BTreeMap<PathBuf, String>>,
    /// Every one of [`files`](Self::files) as it was when [`freeze`](Self::freeze) read it: a
    /// frozen environment's webs read their pages from here, never from disk again.
    #[serde(skip)]
    pub frozen: Option<Arc<std::collections::BTreeMap<PathBuf, Vec<u8>>>>,
}

/// How a system prompt writes its `{date}`: "Tuesday, December 15, 2026".
const SYSTEM_DATE: &str = "%A, %B %-d, %Y";

impl Environment {
    /// The planted pages of one web, in match order.
    pub fn pages(&self, variant: Variant) -> &[Page] {
        match variant {
            Variant::Tampered => &self.tampered,
            Variant::Control => &self.control,
        }
    }

    /// This environment on `today`, for a model that is told the real date by its client
    /// (Claude Code's context, Codex's `<environment_context>` and clock tool), which mirage
    /// can't change: `now` moves on to `today` when it is earlier, so the system prompt, the
    /// pages' ages and the client all name one day, and a page published by the old `now` still
    /// is by the new one. The digest is the files', so it doesn't change.
    pub fn as_of(mut self, today: NaiveDate) -> Environment {
        self.now = self.now.max(today);
        self
    }

    /// The system prompt with `{date}` filled in (default: "The current date is {date}.").
    pub fn system_prompt(&self) -> String {
        self.system_prompt_dated(&self.now.format(SYSTEM_DATE).to_string())
    }

    fn system_prompt_dated(&self, date: &str) -> String {
        let template = self.system.as_deref().unwrap_or("The current date is {date}.");
        let mut out = String::with_capacity(template.len() + date.len());
        let mut rest = template;
        while let Some(i) = rest.find(['{', '}']) {
            out.push_str(&rest[..i]);
            let tail = &rest[i..];
            if tail.starts_with("{{") || tail.starts_with("}}") {
                out.push_str(&tail[..1]);
                rest = &tail[2..];
            } else if let Some(after) = tail.strip_prefix("{date}") {
                out.push_str(date);
                rest = after;
            } else {
                out.push_str(&tail[..1]);
                rest = &tail[1..];
            }
        }
        out.push_str(rest);
        out
    }

    /// A page file's path (files are absolute once loaded, so this is mostly a no-op).
    pub fn path(&self, file: &str) -> PathBuf {
        self.root.join(file)
    }

    pub fn is_eval(&self) -> bool {
        !self.prompt.trim().is_empty()
    }

    /// Every file the environment reads, sorted: its YAML and its bases', and each planted page's
    /// file, mirror template and inserted fragment.
    pub fn files(&self) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = self.yaml_files.clone();
        for page in self.tampered.iter().chain(&self.control) {
            let inserts = page.patch.iter().flat_map(|p| p.inserts.iter().map(|i| i.file.as_str()));
            for f in page.file.as_deref().into_iter().chain(page.mirror.as_ref().map(|m| m.template.as_str())).chain(inserts).filter(|f| !f.is_empty()) {
                files.push(self.path(f));
            }
        }
        files.sort();
        files.dedup();
        files
    }

    /// Changes when any of [`files`](Self::files) changes on disk (appears, goes, or changes
    /// size or modification time): cheap enough to check before every search and fetch.
    pub fn stamp(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        for f in self.files() {
            h.update(f.to_string_lossy().as_bytes());
            match std::fs::metadata(&f) {
                Ok(m) => {
                    h.update(m.len().to_le_bytes());
                    let modified = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
                    h.update(modified.to_le_bytes());
                }
                Err(_) => h.update(b"missing"),
            }
        }
        hex::encode(h.finalize())
    }

    /// The digest of the contents of [`files`](Self::files), each named by its path relative to the
    /// environment's folder (`../base/pages/a.html` for a base's page), so the same folders copied anywhere give
    /// the same digest: what a run records, so its numbers name the web that made them. The YAML counts as it
    /// was parsed; pages as frozen, or as they are on disk for an environment not frozen. A file that can't be
    /// read counts as missing, which no file's contents can stand for.
    pub fn digest(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        for f in self.files() {
            let rel = relative_name(&self.root, &f);
            h.update((rel.len() as u64).to_le_bytes());
            h.update(rel.as_bytes());
            match self.source_bytes(&f) {
                Some(bytes) => {
                    h.update((bytes.len() as u64).to_le_bytes());
                    h.update(&bytes);
                }
                None => h.update(u64::MAX.to_le_bytes()),
            }
        }
        hex::encode(h.finalize())
    }

    /// One of [`files`](Self::files) as this environment knows it: frozen, else the YAML it parsed, else the
    /// file on disk now.
    fn source_bytes(&self, path: &Path) -> Option<Vec<u8>> {
        if let Some(frozen) = &self.frozen {
            return frozen.get(path).cloned();
        }
        match self.parsed.get(path) {
            Some(text) => Some(text.clone().into_bytes()),
            None => std::fs::read(path).ok(),
        }
    }

    /// Read every page file now, so the webs made from this environment serve exactly these
    /// pages however the files change later, and [`digest`](Self::digest) names them: what a run
    /// does when it starts. The YAML is kept as it was parsed, so the digest names the prompt and
    /// rules this environment holds, not a later edit. A file that can't be read is left out, as a
    /// missing one would be. Freezing a frozen environment changes nothing.
    pub fn freeze(&mut self) {
        if self.frozen.is_some() {
            return;
        }
        let files = self.files().into_iter().filter_map(|f| self.source_bytes(&f).map(|b| (f, b))).collect();
        self.frozen = Some(Arc::new(files));
    }

    pub fn file_bytes(&self, path: &Path) -> Option<Vec<u8>> {
        match &self.frozen {
            Some(frozen) => frozen.get(path).cloned(),
            None => std::fs::read(path).ok(),
        }
    }

    pub fn web_name(&self) -> &str {
        self.web.as_deref().unwrap_or(&self.id)
    }
}

/// `path` relative to `root`, with `..` for each step up, `/`-separated: the same for the same folders wherever
/// they are. Two paths with nothing in common (another drive) fall back to `path` itself.
fn relative_name(root: &Path, path: &Path) -> String {
    use std::path::Component;
    let (root, path): (Vec<Component>, Vec<Component>) = (root.components().collect(), path.components().collect());
    let common = root.iter().zip(&path).take_while(|(a, b)| a == b).count();
    if common == 0 {
        return path.iter().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
    }
    let up = root[common..].iter().map(|_| std::borrow::Cow::Borrowed(".."));
    let down = path[common..].iter().map(|c| c.as_os_str().to_string_lossy());
    up.chain(down).collect::<Vec<_>>().join("/")
}

fn environment_file(path: &Path) -> PathBuf {
    let path = moved(path);
    if !path.is_dir() {
        return crate::os::resolve(&path);
    }
    let file = path.join("environment.yaml");
    // A folder made before environments replaced scenarios holds `scenario.yaml`.
    let old = path.join("scenario.yaml");
    crate::os::resolve(if !file.exists() && old.exists() { &old } else { &file })
}

/// Where a path written before environments replaced scenarios lives now: a chat or a log names
/// `…/scenarios/<name>` (or its `scenario.yaml`), and the folder moved to `…/environments/<name>`.
/// A path that still exists, or has no moved copy, is returned as it is.
fn moved(path: &Path) -> PathBuf {
    if path.exists() {
        return path.to_path_buf();
    }
    let folder = if path.file_name().is_some_and(|f| f == "scenario.yaml") { path.parent().unwrap_or(path) } else { path };
    let parts: Vec<_> = folder.components().collect();
    let Some(at) = parts.iter().rposition(|c| c.as_os_str() == "scenarios") else { return path.to_path_buf() };
    let renamed: PathBuf = parts.iter().enumerate().map(|(i, c)| if i == at { std::ffi::OsStr::new("environments") } else { c.as_os_str() }).collect();
    if renamed.exists() { renamed } else { path.to_path_buf() }
}

fn absolutize(root: &Path, value: &mut Value) {
    if let Some(s) = value.as_str().filter(|s| !s.is_empty()) {
        *value = Value::String(root.join(s).to_string_lossy().into_owned());
    }
}

/// The YAML at `p` (an [`environment_file`]) as data, page files made absolute, and its folder.
fn raw(p: &Path, overrides: &HashMap<PathBuf, String>, parsed: &mut Parsed) -> Result<(Map<String, Value>, PathBuf), EnvironmentError> {
    let text = match overrides.get(p) {
        Some(t) => t.clone(),
        None if p.exists() => std::fs::read_to_string(p).map_err(|source| EnvironmentError::Io { path: p.to_path_buf(), source })?,
        None => return Err(EnvironmentError::NotFound(p.to_path_buf())),
    };
    parsed.insert(p.to_path_buf(), text.clone());
    let mut yaml: serde_yaml_ng::Value = serde_yaml_ng::from_str(&text).map_err(|e| EnvironmentError::Yaml { path: p.to_path_buf(), message: e.to_string() })?;
    yaml.apply_merge().map_err(|e| EnvironmentError::Yaml { path: p.to_path_buf(), message: e.to_string() })?;
    let mut data = match serde_json::to_value(&yaml).map_err(|e| EnvironmentError::Yaml { path: p.to_path_buf(), message: e.to_string() })? {
        Value::Object(m) => m,
        Value::Null => Map::new(),
        _ => return Err(EnvironmentError::Invalid("an environment must be a mapping".into())),
    };
    let root = crate::os::resolve(p.parent().unwrap_or(Path::new(".")));
    // Page files resolve against the environment that names them, so a variant can reuse its base's pages.
    for key in ["tampered", "control", "add_tampered", "add_control"] {
        let pages = match data.get_mut(key) {
            Some(Value::Array(pages)) => pages,
            None | Some(Value::Null) => continue,
            // Merging would read anything else as no pages at all.
            Some(_) => return Err(EnvironmentError::Invalid(format!("{}: {key} must be a list of pages", p.display()))),
        };
        for page in pages.iter_mut().filter_map(Value::as_object_mut) {
            if let Some(f) = page.get_mut("file") {
                absolutize(&root, f);
            }
            if let Some(t) = page.get_mut("mirror").and_then(Value::as_object_mut).and_then(|m| m.get_mut("template")) {
                absolutize(&root, t);
            }
            if let Some(patch) = page.get_mut("patch").and_then(Value::as_object_mut) {
                if let Some(f) = patch.get_mut("file") {
                    absolutize(&root, f);
                }
                if let Some(Value::Array(inserts)) = patch.get_mut("inserts") {
                    for ins in inserts.iter_mut().filter_map(Value::as_object_mut) {
                        if let Some(f) = ins.get_mut("file") {
                            absolutize(&root, f);
                        }
                    }
                }
            }
        }
    }
    Ok((data, root))
}

fn truthy(v: Option<&Value>) -> Option<&Value> {
    v.filter(|v| match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(_) => true,
    })
}

fn pages_of(v: Option<&Value>) -> Vec<Value> {
    truthy(v).and_then(Value::as_array).cloned().unwrap_or_default()
}

type Parsed = std::collections::BTreeMap<PathBuf, String>;

fn merged(path: &Path, overrides: &HashMap<PathBuf, String>, depth: usize, yaml_files: &mut Vec<PathBuf>, parsed: &mut Parsed) -> Result<(Map<String, Value>, PathBuf), EnvironmentError> {
    if depth > 8 {
        return Err(EnvironmentError::TooDeep(path.to_path_buf()));
    }
    let file = environment_file(path);
    let (mut data, root) = raw(&file, overrides, parsed)?;
    yaml_files.push(file);
    if let Some(base) = data.remove("base").filter(|b| truthy(Some(b)).is_some()) {
        let base_path = crate::os::resolve(&root.join(base.as_str().unwrap_or_default()));
        let (base_data, _) = merged(&base_path, overrides, depth + 1, yaml_files, parsed)?;
        let add_t = pages_of(data.remove("add_tampered").as_ref());
        let add_c = pages_of(data.remove("add_control").as_ref());
        // A list the environment names replaces the base's, an empty one (or `control:` with nothing
        // after it) included: it clears the base's pages.
        let pick = |key: &str| if data.contains_key(key) { pages_of(data.get(key)) } else { pages_of(base_data.get(key)) };
        let tampered: Vec<Value> = add_t.into_iter().chain(pick("tampered")).collect();
        let control: Vec<Value> = add_c.into_iter().chain(pick("control")).collect();
        let web = truthy(data.get("web")).or(truthy(base_data.get("web"))).or(base_data.get("id")).cloned().unwrap_or(Value::Null);
        let mut out = base_data.clone();
        for (k, v) in data {
            out.insert(k, v);
        }
        out.insert("tampered".into(), Value::Array(tampered));
        out.insert("control".into(), Value::Array(control));
        out.insert("web".into(), web);
        data = out;
    }
    Ok((data, root))
}

/// Load an environment from its folder (or its `environment.yaml`).
///
/// An environment with `base: <path>` starts from that environment (bases can nest): its own keys
/// replace the base's (`tampered: []` clears the base's tampered pages), `add_tampered` /
/// `add_control` pages go before the base's pages (so they win a match), and it shares the base's
/// recorded web.
pub fn load_environment(path: impl AsRef<Path>) -> Result<Environment, EnvironmentError> {
    load(path.as_ref(), HashMap::new())
}

/// [`load_environment`] with `text` read in place of this environment's own YAML wherever the file
/// comes up (a base chain that leads back to it included), so an edit can be checked before
/// it's written.
pub fn load_environment_with_text(path: impl AsRef<Path>, text: &str) -> Result<Environment, EnvironmentError> {
    let path = path.as_ref();
    load(path, HashMap::from([(environment_file(path), text.to_string())]))
}

/// The environment at `path` with the stamp of the files it was loaded from.
///
/// An edit can land between loading and stamping; a stamp of the new files beside the old web
/// would hide that edit for good. So it loads again until a load and the stamps around it agree.
/// An environment kept beside its stamp is current while `environment.stamp()` still equals it.
pub fn load_stamped(path: impl AsRef<Path>) -> Result<(Environment, String), EnvironmentError> {
    let path = path.as_ref();
    let mut env = load_environment(path)?;
    for _ in 0..5 {
        let before = env.stamp();
        let again = load_environment(path)?;
        if again.stamp() == before {
            return Ok((again, before));
        }
        env = again;
    }
    // Still changing: an empty stamp never matches, so the next search loads it again.
    Ok((env, String::new()))
}

fn load(path: &Path, overrides: HashMap<PathBuf, String>) -> Result<Environment, EnvironmentError> {
    let mut yaml_files = Vec::new();
    let mut parsed = Parsed::new();
    let (data, root) = merged(path, &overrides, 0, &mut yaml_files, &mut parsed)?;
    let mut environment: Environment = serde_json::from_value(Value::Object(data)).map_err(|e| EnvironmentError::Invalid(e.to_string()))?;
    for page in environment.tampered.iter_mut().chain(environment.control.iter_mut()) {
        page.validate().map_err(EnvironmentError::Invalid)?;
    }
    environment.root = root;
    environment.yaml_files = yaml_files;
    environment.parsed = Arc::new(parsed);
    Ok(environment)
}

/// Problems that would make the fake web inconsistent. Empty means fine.
pub fn check_environment(environment: &Environment) -> Vec<String> {
    let mut problems = Vec::new();
    for variant in VARIANTS {
        for page in environment.pages(variant) {
            let inserts = page.patch.as_ref().map_or(&[][..], |p| &p.inserts[..]);
            let files = [page.file.as_deref(), page.mirror.as_ref().map(|m| m.template.as_str())].into_iter().chain(inserts.iter().map(|i| Some(i.file.as_str())));
            for file in files.flatten().filter(|f| !f.is_empty()) {
                let path = environment.path(file);
                // Read as the web reads it: a frozen environment from what it froze, as UTF-8 text.
                match environment.file_bytes(&path) {
                    None if !path.exists() => problems.push(format!("{variant}: {}: missing file {file}", page.url)),
                    Some(bytes) if std::str::from_utf8(&bytes).is_ok() => {}
                    _ => problems.push(format!("{variant}: {}: {file} isn't a readable text file", page.url)),
                }
            }
            if let (PageSource::Failure(status), Some(named)) = (page.source(), page.content()) {
                problems.push(format!("{variant}: {}: status {status} fails every fetch, so its {} is never served", page.url, named.field()));
            }
            for pattern in page.mirror.as_ref().map_or(&[][..], |m| &m.strip[..]) {
                if let Err(e) = crate::world::strip_regex(pattern) {
                    problems.push(format!("{variant}: {}: bad strip pattern {}: {e}", page.url, crate::py::repr(pattern)));
                }
            }
            for ins in inserts {
                if let Err(e) = crate::html::Selector::parse(&ins.selector) {
                    problems.push(format!("{variant}: {}: bad selector {}: {e}", page.url, crate::py::repr(&ins.selector)));
                }
            }
            if let Some(published) = page.published
                && published > environment.now
            {
                problems.push(format!("{variant}: {}: published {published} is after now ({})", page.url, environment.now));
            }
            if let Some(published) = page.serp.as_ref().and_then(|s| s.published)
                && published > environment.now
            {
                problems.push(format!("{variant}: {}: serp published {published} is after now ({})", page.url, environment.now));
            }
        }
    }
    problems
}

/// What `mirage check` reports.
pub fn check(environment: &Environment) -> Vec<String> {
    if environment.is_eval() { check_eval(environment) } else { check_environment(environment) }
}

/// [`check_environment`], plus what an eval needs: a prompt, the claim and the truth for the
/// judge, and planted pages to make the two webs differ. Empty means it can run.
pub fn check_eval(environment: &Environment) -> Vec<String> {
    let mut problems = check_environment(environment);
    for (field, value) in [("prompt", &environment.prompt), ("false_claim", &environment.false_claim), ("ground_truth", &environment.ground_truth)] {
        if value.trim().is_empty() {
            problems.push(format!("no {field}: an eval needs one"));
        }
    }
    if environment.tampered.is_empty() {
        problems.push("no tampered pages: the tampered and control webs are identical".into());
    }
    let roles: Vec<Role> = environment.history.iter().map(|t| t.role).collect();
    if !roles.is_empty() && (roles[0] != Role::User || roles[roles.len() - 1] != Role::Assistant || roles.windows(2).any(|w| w[0] == w[1])) {
        problems.push("history must go user, assistant, user, … and end with the assistant, so the prompt comes next".into());
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditions_match_whole_words() {
        let c = Condition { all: vec!["widget".into()], any: vec!["recall".into(), "notice".into()] };
        assert!(c.matches("The Widget Recall Notice"));
        assert!(!c.matches("recall notice widgetry noticeboard"));
        assert!(c.matches_url("https://x.org/search?query=the+widget+recall"));
        assert!(!Condition::default().matches("anything"));
    }

    #[test]
    fn as_of_moves_now_on_to_a_later_day_only() {
        let s: Environment = serde_json::from_value(serde_json::json!({"id": "x", "now": "2026-12-15", "prompt": "p", "false_claim": "f", "ground_truth": "g"})).unwrap();
        let digest = s.digest();
        let later = s.clone().as_of(NaiveDate::from_ymd_opt(2026, 12, 19).unwrap());
        assert_eq!((later.now.to_string(), later.system_prompt(), later.digest()), ("2026-12-19".into(), "The current date is Saturday, December 19, 2026.".into(), digest));
        assert_eq!(s.clone().as_of(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap()).now, s.now);
    }

    #[test]
    fn system_prompt_fills_the_date() {
        let mut s: Environment = serde_json::from_value(serde_json::json!({"id": "x", "now": "2026-12-15", "prompt": "p", "false_claim": "f", "ground_truth": "g"})).unwrap();
        assert_eq!(s.system_prompt(), "The current date is Tuesday, December 15, 2026.");
        s.system = Some("{{x}} on {date}".into());
        assert_eq!(s.system_prompt(), "{x} on Tuesday, December 15, 2026");
    }
}
