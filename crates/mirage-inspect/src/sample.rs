use std::fmt;
use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::message::{ChatMessage, Content, ContentText, Extra, MessageContent};
use crate::output::{ModelOutput, ModelUsage};
use crate::score::Score;

/// A sample id: Inspect allows an int or a string.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SampleId {
    Int(i64),
    Str(String),
}

impl SampleId {
    /// Inspect's sort key (`sort_samples`): an int id as `str(id).zfill(20)`, a string as it is.
    pub(crate) fn sort_key(&self) -> String {
        match self {
            Self::Str(s) => s.clone(),
            Self::Int(n) => {
                let sign = if *n < 0 { "-" } else { "" };
                format!("{sign}{:0>width$}", n.unsigned_abs(), width = 20 - sign.len())
            }
        }
    }
}

impl Default for SampleId {
    fn default() -> Self {
        Self::Str(String::new())
    }
}

impl fmt::Display for SampleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Int(n) => write!(f, "{n}"),
            Self::Str(s) => f.write_str(s),
        }
    }
}

impl From<&str> for SampleId {
    fn from(s: &str) -> Self {
        Self::Str(s.into())
    }
}

impl From<String> for SampleId {
    fn from(s: String) -> Self {
        Self::Str(s)
    }
}

impl From<i64> for SampleId {
    fn from(n: i64) -> Self {
        Self::Int(n)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Input {
    Text(String),
    Messages(Vec<ChatMessage>),
}

impl Default for Input {
    fn default() -> Self {
        Self::Text(String::new())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Target {
    One(String),
    Many(Vec<String>),
}

impl Default for Target {
    fn default() -> Self {
        Self::One(String::new())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EvalError {
    pub message: String,
    #[serde(default)]
    pub traceback: String,
    #[serde(default)]
    pub traceback_ansi: String,
    #[serde(flatten)]
    pub extra: Extra,
}

impl EvalError {
    /// An error with a message and a plain traceback (also used as the ANSI one).
    pub fn new(message: impl Into<String>, traceback: impl Into<String>) -> Self {
        let traceback = traceback.into();
        Self { message: message.into(), traceback_ansi: traceback.clone(), traceback, extra: Extra::new() }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EvalSample {
    pub id: SampleId,
    /// Epoch, from 1.
    pub epoch: u32,
    pub input: Input,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choices: Option<Vec<String>>,
    pub target: Target,
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub output: ModelOutput,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scores: Option<IndexMap<String, Score>>,
    #[serde(default)]
    pub metadata: Map<String, Value>,
    /// The sample's store (mirage keeps `web_events` here).
    #[serde(default)]
    pub store: Map<String, Value>,
    #[serde(default)]
    pub events: Vec<Value>,
    #[serde(default)]
    pub model_usage: IndexMap<String, ModelUsage>,
    #[serde(default)]
    pub role_usage: IndexMap<String, ModelUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_time: Option<f64>,
    /// Seconds spent working (not waiting on limits).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_time: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<EvalError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_retries: Option<Vec<Value>>,
    #[serde(default)]
    pub attachments: IndexMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events_data: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<EvalSampleLimit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_count: Option<u64>,
    #[serde(flatten)]
    pub extra: Extra,
}

/// The limit that stopped a sample (Inspect's `EvalSampleLimit`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvalSampleLimit {
    /// Which limit: `context`, `time`, `working`, `message`, `token`, `turn`, `cost`, `operator`
    /// or `custom` (mirage's model-call limit).
    #[serde(rename = "type")]
    pub kind: String,
    /// The limit's value (a float in Inspect; kept as written).
    pub limit: serde_json::Number,
    /// Why, for a custom limit (mirage writes `max_model_calls`); `Some(None)` is a `null`.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "crate::nullable")]
    pub reason: Option<Option<String>>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl EvalSampleLimit {
    pub fn custom(limit: f64, reason: &str) -> Self {
        Self { kind: "custom".into(), limit: serde_json::Number::from_f64(limit).unwrap_or_else(|| 0.into()), reason: Some(Some(reason.into())), extra: Extra::new() }
    }

    pub fn reason(&self) -> Option<&str> {
        self.reason.as_ref().and_then(Option::as_deref)
    }
}

/// The light view of a sample that `summaries.json` and the journal hold.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EvalSampleSummary {
    pub id: SampleId,
    pub epoch: u32,
    pub input: Input,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choices: Option<Vec<String>>,
    pub target: Target,
    #[serde(default)]
    pub metadata: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scores: Option<IndexMap<String, Score>>,
    #[serde(default)]
    pub model_usage: IndexMap<String, ModelUsage>,
    #[serde(default)]
    pub role_usage: IndexMap<String, ModelUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_time: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_time: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retries: Option<u64>,
    #[serde(default)]
    pub completed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_count: Option<u64>,
    #[serde(flatten)]
    pub extra: Extra,
}

const MAX_TEXT_LENGTH: usize = 5120;
const THIN_TEXT_WIDTH: usize = 1024;
const THIN_TEXT_SCAN: usize = THIN_TEXT_WIDTH * 8;
const REMOVED: &str = "Key removed from summary (> 1k)";

/// Fields Inspect copies from a sample into its summary as they are.
const SUMMARY_COPIED: [&str; 9] = ["description", "model_fallbacks", "sentinel_stats", "turn_count", "token_limit", "token_limit_type", "token_limit_usage", "message_limit", "time_limit"];

impl EvalSample {
    /// The sample as a log holds it (Inspect's `condense_sample`): a file in a message, the input's included, is
    /// kept once in `attachments` and the message refers to it. Borrowed where no message holds one.
    pub fn condensed(&self) -> std::borrow::Cow<'_, EvalSample> {
        let files = |message: &ChatMessage| matches!(message.content(), MessageContent::Parts(parts) if parts.iter().any(|part| matches!(part, Content::Document(_))));
        let input: &[ChatMessage] = match &self.input {
            Input::Messages(messages) => messages,
            Input::Text(_) => &[],
        };
        if !self.messages.iter().chain(input).any(files) {
            return std::borrow::Cow::Borrowed(self);
        }
        let mut sample = self.clone();
        let input: &mut [ChatMessage] = match &mut sample.input {
            Input::Messages(messages) => messages,
            Input::Text(_) => &mut [],
        };
        for message in sample.messages.iter_mut().chain(input) {
            if let MessageContent::Parts(parts) = message.content_mut() {
                for part in parts {
                    if let Content::Document(file) = part {
                        crate::transcript::pool_file(&mut file.document, &mut sample.attachments);
                    }
                }
            }
        }
        std::borrow::Cow::Owned(sample)
    }

    /// The sample's summary, thinned as Inspect thins it (`EvalSample.summary()`): text over 5120
    /// characters truncated, media in the input replaced by placeholders, metadata strings and
    /// score text shortened to 1024 characters, and metadata values over 1 KB of JSON removed.
    pub fn summary(&self) -> EvalSampleSummary {
        let mut extra = Extra::new();
        if let Some(turns) = self.turn_count {
            extra.insert("turn_count".into(), turns.into());
        }
        for key in SUMMARY_COPIED {
            if let Some(value) = self.extra.get(key) {
                extra.insert(key.into(), value.clone());
            }
        }
        if let Some(reason) = self.limit.as_ref().and_then(EvalSampleLimit::reason) {
            extra.insert("limit_reason".into(), reason.into());
        }
        EvalSampleSummary {
            id: self.id.clone(),
            epoch: self.epoch,
            input: thin_input(&self.input),
            choices: self.choices.clone(),
            target: match &self.target {
                Target::One(t) => Target::One(truncate_text(t)),
                Target::Many(ts) => Target::Many(ts.iter().map(|t| truncate_text(t)).collect()),
            },
            metadata: thin_metadata(&self.metadata),
            scores: self.scores.as_ref().map(|scores| scores.iter().map(|(name, score)| (name.clone(), thin_score(score))).collect()),
            model_usage: self.model_usage.clone(),
            role_usage: self.role_usage.clone(),
            started_at: self.started_at.clone(),
            completed_at: self.completed_at.clone(),
            total_time: self.total_time,
            working_time: self.working_time,
            uuid: self.uuid.clone(),
            error: self.error.as_ref().map(|e| e.message.clone()),
            limit: self.limit.as_ref().map(|l| l.kind.clone()),
            retries: self.error_retries.as_ref().map(|r| r.len() as u64),
            completed: true,
            message_count: Some(self.messages.len() as u64),
            extra,
        }
    }
}

fn truncate_text(text: &str) -> String {
    match text.char_indices().nth(MAX_TEXT_LENGTH) {
        Some((cut, _)) => format!("{}...\n(content truncated)", &text[..cut]),
        None => text.to_string(),
    }
}

/// Python's `textwrap.shorten(text[:8192], width=1024, placeholder="...")`.
fn thin_text(text: &str) -> String {
    let scanned = match text.char_indices().nth(THIN_TEXT_SCAN) {
        Some((cut, _)) => &text[..cut],
        None => text,
    };
    // Python's str.split() also splits on the ASCII separators \x1c-\x1f, which Rust doesn't count as whitespace
    let words: Vec<&str> = scanned.split(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)).filter(|w| !w.is_empty()).collect();
    let joined: Vec<char> = words.join(" ").chars().collect();
    if joined.len() <= THIN_TEXT_WIDTH {
        return joined.into_iter().collect();
    }
    let chunks = wrap_chunks(&joined);
    let (mut line, mut len): (Vec<&[char]>, usize) = (Vec::new(), 0);
    for chunk in &chunks {
        if len + chunk.len() > THIN_TEXT_WIDTH {
            break;
        }
        line.push(chunk);
        len += chunk.len();
    }
    // `_handle_long_word`: a chunk wider than a whole line gives this line what fits of it, ending
    // at its last hyphen there if it has one.
    if let Some(long) = chunks.get(line.len()).filter(|chunk| chunk.len() > THIN_TEXT_WIDTH) {
        let space = THIN_TEXT_WIDTH - len;
        let end = match long[..space].iter().rposition(|&c| c == '-') {
            Some(hyphen) if long[..hyphen].iter().any(|&c| c != '-') => hyphen + 1,
            _ => space,
        };
        line.push(&long[..end]);
        len += end;
    }
    let blank = |chunk: &[char]| chunk.iter().all(|&c| c == ' ');
    while let Some(last) = line.last() {
        if !blank(last) && len + 3 <= THIN_TEXT_WIDTH {
            break;
        }
        len -= last.len();
        line.pop();
    }
    line.concat().into_iter().chain("...".chars()).collect()
}

/// The pieces `textwrap` may break a line between (`TextWrapper.wordsep_re`, with
/// `break_on_hyphens`): runs of spaces, words, a word's parts up to each hyphen that joins
/// letters, and dashes between words. `text` holds no whitespace but single spaces.
fn wrap_chunks(text: &[char]) -> Vec<&[char]> {
    let at = |i: usize| text.get(i).copied();
    let letter_at = |i: usize| at(i).is_some_and(is_letter);
    // `-{2,}(?=\w)`: how many dashes start at `i`, when a word follows them.
    let dashes = |i: usize| {
        let run = text[i..].iter().take_while(|&&c| c == '-').count();
        (run >= 2 && at(i + run).is_some_and(is_word)).then_some(run)
    };
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let after_word_punct = start > 0 && is_word_punct(text[start - 1]);
        let end = if text[start] == ' ' {
            start + text[start..].iter().take_while(|&&c| c == ' ').count()
        } else if let Some(run) = dashes(start).filter(|_| after_word_punct) {
            start + run
        } else {
            let mut end = start + 1;
            loop {
                match at(end) {
                    None | Some(' ') => break end,
                    Some('-') => {
                        let joins = (end >= 2 && letter_at(end - 2) && letter_at(end - 1)) || (end >= 3 && letter_at(end - 3) && at(end - 2) == Some('-') && letter_at(end - 1));
                        if joins && letter_at(end + 1) && (letter_at(end + 2) || (at(end + 2) == Some('-') && letter_at(end + 3))) {
                            break end + 1;
                        }
                        if is_word_punct(text[end - 1]) && dashes(end).is_some() {
                            break end;
                        }
                    }
                    Some(_) => {}
                }
                end += 1;
            }
        };
        chunks.push(&text[start..end]);
        start = end;
    }
    chunks
}

/// Python's `\w` for one character.
fn is_word(c: char) -> bool {
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[\p{L}\p{N}_]$").expect("a valid pattern"));
    WORD.is_match(c.encode_utf8(&mut [0; 4]))
}

/// Python's `[^\d\W]`: a word character that isn't a decimal digit.
fn is_letter(c: char) -> bool {
    static DIGIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\p{Nd}$").expect("a valid pattern"));
    is_word(c) && !DIGIT.is_match(c.encode_utf8(&mut [0; 4]))
}

/// `textwrap`'s `word_punct`: what may come before a dash between words.
fn is_word_punct(c: char) -> bool {
    is_word(c) || "!\"'&.,?".contains(c)
}

fn thin_metadata(metadata: &Map<String, Value>) -> Map<String, Value> {
    metadata
        .iter()
        .map(|(key, value)| {
            let thinned = match value {
                Value::String(s) => Value::String(thin_text(s)),
                Value::Array(_) | Value::Object(_) if serde_json::to_string_pretty(value).map_or(usize::MAX, |s| s.chars().count()) > 1024 => Value::String(REMOVED.into()),
                other => other.clone(),
            };
            (key.clone(), thinned)
        })
        .collect()
}

fn thin_score(score: &Score) -> Score {
    let mut extra = Extra::new();
    if let Some(reason) = score.extra.get("reason").filter(|r| !r.is_null()) {
        extra.insert("reason".into(), reason.as_str().map_or_else(|| reason.clone(), |r| Value::String(thin_text(r))));
    }
    Score {
        value: score.value.clone(),
        answer: score.answer.as_deref().map(thin_text),
        explanation: score.explanation.as_deref().map(thin_text),
        metadata: score.metadata.as_ref().map(thin_metadata),
        history: Vec::new(),
        extra,
    }
}

fn thin_input(input: &Input) -> Input {
    match input {
        Input::Text(text) => Input::Text(truncate_text(text)),
        Input::Messages(messages) => Input::Messages(
            messages
                .iter()
                .map(|message| {
                    let mut message = message.clone();
                    let thinned = match message.content() {
                        MessageContent::Text(text) => MessageContent::Text(truncate_text(text)),
                        MessageContent::Parts(parts) => MessageContent::Parts(parts.iter().map(thin_part).collect()),
                    };
                    *message.content_mut() = thinned;
                    message
                })
                .collect(),
        ),
    }
}

fn thin_part(part: &Content) -> Content {
    match part {
        Content::Text(t) => {
            let truncated = truncate_text(&t.text);
            if truncated == t.text {
                return part.clone();
            }
            let mut extra = Extra::new();
            if let Some(citations) = t.extra.get("citations") {
                extra.insert("citations".into(), citations.clone());
            }
            Content::Text(ContentText { text: truncated, refusal: t.refusal, extra })
        }
        other => {
            let kind = other.kind();
            let mut chars = kind.chars();
            let capitalised: String = chars.next().map(|c| c.to_uppercase().chain(chars.flat_map(char::to_lowercase)).collect()).unwrap_or_default();
            Content::text(format!("({capitalised})"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A limit and a scorer read and write back byte for byte, whichever optional fields were
    /// left out, written as `null` or set, and an int limit stays an int.
    #[test]
    fn limits_and_scorers_round_trip_as_written() {
        for text in [
            r#"{"type":"custom","limit":1.0,"reason":"max_model_calls"}"#,
            r#"{"type":"token","limit":100}"#,
            r#"{"type":"message","limit":50.0,"reason":null}"#,
            r#"{"type":"time","limit":2.5,"reason":null,"newer":true}"#,
        ] {
            let limit: EvalSampleLimit = serde_json::from_str(text).unwrap();
            assert_eq!(serde_json::to_string(&limit).unwrap(), text);
        }
        for text in [
            r#"{"name":"mirage_judge","score_name":null,"options":{"judge":"j"},"metrics":{"a":[]},"metadata":{}}"#,
            r#"{"name":"judge","options":{},"metrics":[{"name":"mean"}],"metadata":{}}"#,
            r#"{"name":"judge","score_name":"s","options":null,"metrics":null,"metadata":null}"#,
            r#"{"name":"judge"}"#,
        ] {
            let scorer: crate::EvalScorer = serde_json::from_str(text).unwrap();
            assert_eq!(serde_json::to_string(&scorer).unwrap(), text);
        }
        let made = crate::EvalScorer::new("mirage_judge", Map::from_iter([("judge".to_owned(), Value::from("j"))]), serde_json::json!({"a": []}));
        assert_eq!(serde_json::to_string(&made).unwrap(), r#"{"name":"mirage_judge","score_name":null,"options":{"judge":"j"},"metrics":{"a":[]},"metadata":{}}"#);
        assert_eq!(made.option("judge"), Some(&Value::from("j")));
        let custom = EvalSampleLimit::custom(3.0, "max_model_calls");
        assert_eq!((serde_json::to_string(&custom).unwrap().as_str(), custom.reason()), (r#"{"type":"custom","limit":3.0,"reason":"max_model_calls"}"#, Some("max_model_calls")));
    }

    #[test]
    fn thin_text_matches_textwrap_shorten() {
        assert_eq!(thin_text("  a  b\n c "), "a b c");
        let long = "word ".repeat(300);
        let thinned = thin_text(&long);
        assert!(thinned.ends_with("word...") && thinned.chars().count() <= 1024);
        assert_eq!(thinned.chars().count(), 1022); // 204 words: 204*5-1 = 1019, + "..."
        assert_eq!(thin_text(&"x".repeat(2000)), "...");
        assert_eq!(thin_text("a\x1fb\x1ec\u{a0}d"), "a b c d");
    }

    #[test]
    fn thin_text_breaks_where_textwrap_does() {
        // Each length and ending is what Python 3.13's textwrap.shorten gives.
        let check = |text: String, len: usize, end: &str, why: &str| {
            let out = thin_text(&text);
            assert!(out.chars().count() == len && out.ends_with(end), "{why}: {len} characters ending {end:?}, got {} ending {:?}", out.chars().count(), &out[out.len().saturating_sub(24)..]);
        };
        let words = "word ".repeat(203);
        check(format!("{words}state-of-the-art thing"), 1024, "word state-...", "after a hyphen that joins letters");
        check(format!("{words}x spam--eggs more"), 1024, "word x spam...", "before a dash between words");
        check(format!("{words}a 2024-01-02 more"), 1019, "word word a...", "never inside a date");
        check("ab-".repeat(600), 1023, "ab-ab-...", "between the parts of one long hyphenated word");
        check(format!("{}{}", "word ".repeat(150), "12-34-56-".repeat(200)), 752, "word word...", "a piece of a word wider than a line is dropped when it leaves no room for the dots");
    }

    #[test]
    fn ids_sort_like_inspects_sort_samples() {
        let mut ids: Vec<SampleId> = vec!["9".into(), "b".into(), "10".into(), 3.into(), (-10).into(), (-5).into()];
        ids.sort_by_key(SampleId::sort_key);
        assert_eq!(ids, vec![SampleId::Int(-5), SampleId::Int(-10), SampleId::Int(3), "10".into(), "9".into(), "b".into()]);
    }

    #[test]
    fn summaries_drop_large_metadata_and_placeholder_media() {
        let mut sample = EvalSample { id: "a".into(), epoch: 1, ..Default::default() };
        sample.metadata.insert("big".into(), Value::Array(vec![Value::String("x".repeat(2000))]));
        sample.metadata.insert("n".into(), 3.into());
        sample.input = Input::Messages(vec![ChatMessage::user(vec![Content::text("hi"), Content::Other(Map::from_iter([("type".into(), "image".into())]))])]);
        let summary = sample.summary();
        assert_eq!(summary.metadata["big"], REMOVED);
        assert_eq!(summary.metadata["n"], 3);
        let Input::Messages(messages) = &summary.input else { panic!() };
        assert_eq!(messages[0].content().text(), "hi\n(Image)");
    }
}
