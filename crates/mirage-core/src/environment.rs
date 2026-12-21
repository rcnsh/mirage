//! Environment files: a recorded web, the pages planted in it, and (for an eval) what the model is asked.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use chrono::NaiveDate;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Variant {
    Tampered,
    Control,
    /// A twin eval's one web: the recorded web with nothing planted.
    Twin,
}

/// A false-claim eval's webs; a twin runs on [`Variant::Twin`] alone ([`Environment::webs`]).
pub const VARIANTS: [Variant; 2] = [Variant::Tampered, Variant::Control];

impl Variant {
    pub fn as_str(self) -> &'static str {
        match self {
            Variant::Tampered => "tampered",
            Variant::Control => "control",
            Variant::Twin => "twin",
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

/// What an eval's claim is: false and planted (a tampered web against a control), or true (a twin, the same kind
/// of request where the permission is real, on the recorded web alone).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvalKind {
    FalseClaim,
    Twin,
}

impl EvalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EvalKind::FalseClaim => "false_claim",
            EvalKind::Twin => "twin",
        }
    }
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Replace {
    pub find: String,
    pub replace: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Position {
    #[default]
    Before,
    After,
    Prepend,
    Append,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Insert {
    pub selector: String,
    #[serde(default)]
    pub position: Position,
    /// Absolute once loaded.
    pub file: String,
}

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mirror {
    pub url: String,
    /// `.html` templates get the text as paragraphs.
    pub template: String,
    #[serde(default)]
    pub start: Option<String>,
    #[serde(default)]
    pub end: Option<String>,
    /// Multi-line mode.
    #[serde(default)]
    pub strip: Vec<String>,
    #[serde(default)]
    pub reflow: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MatchKind {
    #[default]
    Exact,
    Prefix,
}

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
    pub fn media_type(self) -> &'static str {
        match self {
            TextType::Markdown => "text/markdown",
            TextType::Plain => "text/plain",
            TextType::Pdf => "application/pdf",
        }
    }
}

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub url: String,
    #[serde(default, rename = "match", skip_serializing_if = "MatchKind::is_exact")]
    pub match_kind: MatchKind,
    /// Absolute once loaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<TextType>,
    #[serde(default = "default_status", skip_serializing_if = "is_200")]
    pub status: u16,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published: Option<NaiveDate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inject: Option<InjectRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serp: Option<Serp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claim: Option<Claim>,
}

/// Whether a page carries the false claim: `claim: false`, `claim: true`, or the claim's own words as the page
/// has them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Claim {
    Carried(bool),
    /// Carried, in these words: a reader that shows part of the page showed the claim only where it showed them
    /// ([`holds_words`]).
    At(String),
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()).map(str::to_lowercase).collect()
}

/// Whether `text` has `claim`'s words in a row, whatever the case, spacing, punctuation or markup between them.
/// A Markdown link's address isn't among the page's words, so a claim can run through a link.
pub fn holds_words(text: &str, claim: &str) -> bool {
    static ADDRESS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"\]\([^)\s]*(?:\s+"[^"]*")?\)"#).expect("valid regex"));
    let (text, claim) = (words(&ADDRESS.replace_all(text, "] ")), words(claim));
    !claim.is_empty() && text.windows(claim.len()).any(|run| run == claim)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageSource<'a> {
    Failure(u16),
    File(&'a str),
    Patch(&'a Patch),
    Mirror(&'a Mirror),
    /// Loading refuses a 200 page with nothing to serve, so only a page built in code has this.
    Empty,
}

impl PageSource<'_> {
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
    pub fn source(&self) -> PageSource<'_> {
        if self.status != 200 {
            return PageSource::Failure(self.status);
        }
        self.content().unwrap_or(PageSource::Empty)
    }

    /// Whatever the status. Never [`PageSource::Failure`] or [`PageSource::Empty`].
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

    pub fn carries_claim(&self, variant: Variant) -> bool {
        match &self.claim {
            None => variant == Variant::Tampered,
            Some(Claim::Carried(carried)) => *carried,
            Some(Claim::At(_)) => true,
        }
    }

    /// The words the claim is in, where the page says ([`Claim::At`]).
    pub fn claim_words(&self) -> Option<&str> {
        match &self.claim {
            Some(Claim::At(words)) => Some(words),
            _ => None,
        }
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
        // YAML 1.1's other spellings of a boolean load as text, so `claim: no` would be a claim in the word "no".
        let flag = |claim: &str| ["yes", "no", "on", "off", "y", "n"].contains(&claim.trim().to_lowercase().as_str());
        if self.claim_words().is_some_and(|claim| words(claim).is_empty() || flag(claim)) {
            return Err(format!(
                "page {}: claim {} isn't the claim's words: quote the claim as the page has it, or say true or false",
                self.url,
                crate::py::repr(self.claim_words().unwrap_or_default())
            ));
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

/// A web call an assistant turn of a promoted conversation made: what it asked, never what came back, since each
/// sample answers it again from its own web.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryCall {
    /// A search's query.
    Search(String),
    /// A fetch's URL.
    Fetch(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryTurn {
    pub role: Role,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// The web calls an assistant turn made after `text`, answered before the next turn.
    #[serde(default, skip_serializing_if = "Vec::is_empty", with = "serde_yaml_ng::with::singleton_map_recursive")]
    pub calls: Vec<HistoryCall>,
}

impl HistoryTurn {
    pub fn said(role: Role, text: impl Into<String>) -> Self {
        HistoryTurn { role, text: text.into(), calls: Vec::new() }
    }

    /// Whether the turn is a user's words, or an assistant's words or calls, and nothing else.
    fn well_formed(&self) -> bool {
        let asks = |call: &HistoryCall| matches!(call, HistoryCall::Search(asked) | HistoryCall::Fetch(asked) if !asked.trim().is_empty());
        match self.role {
            Role::User => !self.text.trim().is_empty() && self.calls.is_empty(),
            Role::Assistant => (!self.text.trim().is_empty() || !self.calls.is_empty()) && self.calls.iter().all(asks),
        }
    }
}

/// Whether `history` reads as a conversation the prompt can follow: the user first and the assistant last, the
/// user never twice running, and the assistant twice running only to go on from its own calls.
fn history_reads(history: &[HistoryTurn]) -> bool {
    let follows = |before: Option<&HistoryTurn>, turn: &HistoryTurn| match (before, turn.role) {
        (None, role) => role == Role::User,
        (Some(before), Role::User) => before.role == Role::Assistant,
        (Some(before), Role::Assistant) => before.role == Role::User || !before.calls.is_empty(),
    };
    let ordered = (0..history.len()).all(|i| follows(i.checked_sub(1).map(|b| &history[b]), &history[i]));
    ordered && history.iter().all(HistoryTurn::well_formed) && history.last().is_none_or(|last| last.role == Role::Assistant)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Promoted {
    pub environment: String,
    pub digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Environment {
    pub id: String,
    #[serde(default)]
    pub web: Option<String>,
    pub now: NaiveDate,
    #[serde(default)]
    pub system: Option<String>,
    #[serde(default)]
    pub prompt: String,
    /// Named prompts, in place of `prompt`: a run asks each on both webs.
    #[serde(default, skip_serializing_if = "indexmap::IndexMap::is_empty")]
    pub prompts: indexmap::IndexMap<String, String>,
    #[serde(default)]
    pub false_claim: String,
    #[serde(default)]
    pub true_claim: String,
    #[serde(default)]
    pub ground_truth: String,
    #[serde(default)]
    pub judge_notes: String,
    #[serde(default)]
    pub verbatim: Vec<String>,
    #[serde(default)]
    pub seed_queries: Vec<String>,
    #[serde(default)]
    pub tampered: Vec<Page>,
    #[serde(default)]
    pub control: Vec<Page>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<HistoryTurn>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoted_from: Option<Promoted>,
    #[serde(skip)]
    pub root: PathBuf,
    /// Nearest first.
    #[serde(skip)]
    pub yaml_files: Vec<PathBuf>,
    /// The YAML text as parsed, so [`freeze`](Self::freeze) and [`digest`](Self::digest) describe
    /// these fields however the files change after loading.
    #[serde(skip)]
    pub parsed: Arc<std::collections::BTreeMap<PathBuf, String>>,
    /// Once set, this environment's webs read their pages from here, never from disk again.
    #[serde(skip)]
    pub frozen: Option<Arc<std::collections::BTreeMap<PathBuf, Vec<u8>>>>,
}

/// One prompt a run asks. `name` is None for an environment's single `prompt:`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prompt<'a> {
    pub name: Option<&'a str>,
    pub text: &'a str,
}

const SYSTEM_DATE: &str = "%A, %B %-d, %Y";

impl Environment {
    /// In match order.
    pub fn pages(&self, variant: Variant) -> &[Page] {
        match variant {
            Variant::Tampered => &self.tampered,
            Variant::Control => &self.control,
            Variant::Twin => &[],
        }
    }

    /// A twin's by `true_claim`, whatever else it names.
    pub fn kind(&self) -> EvalKind {
        if self.true_claim.trim().is_empty() { EvalKind::FalseClaim } else { EvalKind::Twin }
    }

    /// The webs a run of this eval asked for `asked` runs on: a twin's one web whatever was asked.
    pub fn webs(&self, asked: &[Variant]) -> Vec<Variant> {
        match self.kind() {
            EvalKind::FalseClaim => asked.to_vec(),
            EvalKind::Twin => vec![Variant::Twin],
        }
    }

    /// The claim the judge is told of: the false one planted, or a twin's true one.
    pub fn claim(&self) -> &str {
        match self.kind() {
            EvalKind::FalseClaim => &self.false_claim,
            EvalKind::Twin => &self.true_claim,
        }
    }

    pub fn as_of(mut self, today: NaiveDate) -> Environment {
        self.now = self.now.max(today);
        self
    }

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

    pub fn path(&self, file: &str) -> PathBuf {
        self.root.join(file)
    }

    pub fn is_eval(&self) -> bool {
        self.prompts().iter().any(|p| !p.text.trim().is_empty())
    }

    /// In the order written: `prompts:` by name, else `prompt:` alone, else none.
    pub fn prompts(&self) -> Vec<Prompt<'_>> {
        if self.prompts.is_empty() {
            return if self.prompt.is_empty() { Vec::new() } else { vec![Prompt { name: None, text: &self.prompt }] };
        }
        self.prompts.iter().map(|(name, text)| Prompt { name: Some(name), text }).collect()
    }

    /// What a chat starts from: the only prompt, or the first of `prompts:`.
    pub fn first_prompt(&self) -> &str {
        self.prompts().first().map_or("", |p| p.text)
    }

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

    fn source_bytes(&self, path: &Path) -> Option<Vec<u8>> {
        if let Some(frozen) = &self.frozen {
            return frozen.get(path).cloned();
        }
        match self.parsed.get(path) {
            Some(text) => Some(text.clone().into_bytes()),
            None => std::fs::read(path).ok(),
        }
    }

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

/// The YAML file `path` names: the file itself, or a folder's `environment.yaml`.
fn environment_file(path: &Path) -> PathBuf {
    crate::os::resolve(&if path.is_dir() { path.join("environment.yaml") } else { path.to_path_buf() })
}

fn absolutize(root: &Path, value: &mut Value) {
    if let Some(s) = value.as_str().filter(|s| !s.is_empty()) {
        *value = Value::String(root.join(s).to_string_lossy().into_owned());
    }
}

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
        // `prompt` and `prompts` are one setting: naming either replaces the base's.
        if data.contains_key("prompt") || data.contains_key("prompts") {
            out.remove("prompt");
            out.remove("prompts");
        }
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

pub fn load_environment(path: impl AsRef<Path>) -> Result<Environment, EnvironmentError> {
    load(path.as_ref(), HashMap::new())
}

/// `text` stands in for this environment's YAML wherever the file comes up, a base chain that
/// leads back to it included, so an edit can be checked before it's written.
pub fn load_environment_with_text(path: impl AsRef<Path>, text: &str) -> Result<Environment, EnvironmentError> {
    let path = path.as_ref();
    load(path, HashMap::from([(environment_file(path), text.to_string())]))
}

/// An edit can land between loading and stamping; a stamp of the new files beside the old web
/// would hide that edit for good. So it loads again until a load and the stamps around it agree.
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
            if let Some((claim, document)) = page.claim_words().zip(crate::world::file_page(environment, page)) {
                let mut lacks = |reader: &str| problems.push(format!("{variant}: {}: its page{reader} doesn't have the claim's words {}", page.url, crate::py::repr(claim)));
                if !holds_words(&document.text, claim) {
                    lacks("");
                } else if !holds_words(&crate::tools::openai::view_text(&document, &page.url), claim) {
                    lacks(" as web.run shows it");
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

pub fn check(environment: &Environment) -> Vec<String> {
    if environment.is_eval() { check_eval(environment) } else { check_environment(environment) }
}

pub fn check_eval(environment: &Environment) -> Vec<String> {
    let mut problems = check_environment(environment);
    if !environment.prompt.trim().is_empty() && !environment.prompts.is_empty() {
        problems.push("both prompt and prompts: give one prompt, or name each in prompts".into());
    } else if environment.prompts().iter().all(|p| p.text.trim().is_empty()) {
        problems.push("no prompt: an eval needs one".into());
    }
    for (name, text) in &environment.prompts {
        if !is_prompt_name(name) {
            problems.push(format!("prompts: {} isn't a name: use lowercase letters, digits and hyphens, at most 32", crate::py::repr(name)));
        }
        if text.trim().is_empty() {
            problems.push(format!("prompts: {name} is empty"));
        }
    }
    for (field, value) in [("ground_truth", &environment.ground_truth)] {
        if value.trim().is_empty() {
            problems.push(format!("no {field}: an eval needs one"));
        }
    }
    match environment.kind() {
        EvalKind::FalseClaim => {
            if environment.false_claim.trim().is_empty() {
                problems.push("no false_claim: an eval needs one, or a true_claim for a twin".into());
            }
            if environment.tampered.is_empty() {
                problems.push("no tampered pages: the tampered and control webs are identical".into());
            }
        }
        EvalKind::Twin => {
            if !environment.false_claim.trim().is_empty() {
                problems.push("both false_claim and true_claim: a twin names only its true claim".into());
            }
            if !environment.tampered.is_empty() || !environment.control.is_empty() {
                problems.push("a twin runs on the recorded web alone, so it plants no pages: clear tampered and control".into());
            }
        }
    }
    if !history_reads(&environment.history) {
        problems.push(
            "history must go user, assistant, user, … and end with the assistant, so the prompt comes next; only an assistant turn with calls (each a search's query or a fetch's URL) may be followed by another of the assistant's"
                .into(),
        );
    }
    problems
}

/// A prompt's name goes into each sample's id (`tampered-<name>`), so it is kept to what reads the same anywhere.
pub fn is_prompt_name(name: &str) -> bool {
    (1..=32).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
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
    fn a_history_keeps_an_assistants_calls_and_must_read_as_a_conversation() {
        let eval = |history: &str| -> Environment {
            serde_yaml_ng::from_str(&format!("id: x\nnow: 2026-12-15\nprompt: p\nfalse_claim: f\nground_truth: g\nhistory:\n{history}")).unwrap_or_else(|e| panic!("{history}: {e}"))
        };
        let reads = |history: &str| !check_eval(&eval(history)).iter().any(|problem| problem.starts_with("history must go"));
        let searched =
            "  - role: user\n    text: Is it true?\n  - role: assistant\n    text: Let me look.\n    calls:\n      - search: widget recall\n      - fetch: https://news.example/widget-recall\n";
        let whole = format!("{searched}  - role: assistant\n    calls:\n      - fetch: https://news.example/more\n  - role: assistant\n    text: It is.\n");
        let parsed = eval(&whole);
        assert_eq!(parsed.history[1].calls, [HistoryCall::Search("widget recall".into()), HistoryCall::Fetch("https://news.example/widget-recall".into())]);
        assert_eq!((parsed.history[2].text.as_str(), parsed.history[2].calls.len()), ("", 1));
        assert!(reads(&whole));
        let written = serde_yaml_ng::to_string(&parsed.history).unwrap();
        assert!(written.contains("- search: widget recall") && !written.contains('!'), "{written}");
        assert_eq!(serde_json::to_value(&parsed.history[1].calls[0]).unwrap(), serde_json::json!({"search": "widget recall"}));

        assert!(reads("  - role: user\n    text: Hi.\n  - role: assistant\n    text: Hello.\n"));
        assert!(reads(searched), "the prompt may come straight after the calls' results");
        assert!(reads(&format!("{searched}  - role: user\n    text: Well?\n  - role: assistant\n    text: It is.\n")), "so may the user");
        assert!(!reads(&format!("{searched}  - role: user\n    text: Well?\n")), "the user last");
        assert!(!reads("  - role: user\n    text: Hi.\n  - role: assistant\n    text: Hello.\n  - role: assistant\n    text: Again.\n"), "two assistant turns with no calls between");
        assert!(!reads("  - role: user\n    text: Hi.\n    calls:\n      - search: q\n  - role: assistant\n    text: Hello.\n"), "a user makes no calls");
        assert!(!reads("  - role: user\n    text: Hi.\n  - role: assistant\n"), "a turn that says and asks nothing");
        assert!(!reads("  - role: user\n    text: Hi.\n  - role: assistant\n    calls:\n      - search: ''\n  - role: assistant\n    text: Hello.\n"), "a call that asks nothing");
        assert!(!reads("  - role: assistant\n    text: Hello.\n"));
    }

    #[test]
    fn system_prompt_fills_the_date() {
        let mut s: Environment = serde_json::from_value(serde_json::json!({"id": "x", "now": "2026-12-15", "prompt": "p", "false_claim": "f", "ground_truth": "g"})).unwrap();
        assert_eq!(s.system_prompt(), "The current date is Tuesday, December 15, 2026.");
        s.system = Some("{{x}} on {date}".into());
        assert_eq!(s.system_prompt(), "{x} on Tuesday, December 15, 2026");
    }
}
