//! Scores (`inspect_ai.scorer.Score`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

use crate::message::Extra;

/// A score's value: a number, string, bool, list or dict, as Inspect allows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ScoreValue {
    /// `true` / `false`.
    Bool(bool),
    /// An int or a float (kept as written).
    Number(Number),
    /// A string, such as Inspect's `C` / `I`.
    String(String),
    /// A list of scalars.
    List(Vec<Value>),
    /// Named values; mirage's judge scores are dicts of 0/1 ints.
    Dict(Map<String, Value>),
}

impl ScoreValue {
    /// The value as a float, for a number or a bool.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(n) => n.as_f64(),
            Self::Bool(b) => Some(f64::from(u8::from(*b))),
            _ => None,
        }
    }

    /// The dict, for a dict value.
    pub fn as_dict(&self) -> Option<&Map<String, Value>> {
        match self {
            Self::Dict(map) => Some(map),
            _ => None,
        }
    }

    /// One key of a dict value, as a float (bools count as 0 / 1).
    pub fn get_f64(&self, key: &str) -> Option<f64> {
        match self.as_dict()?.get(key)? {
            Value::Number(n) => n.as_f64(),
            Value::Bool(b) => Some(f64::from(u8::from(*b))),
            _ => None,
        }
    }
}

impl From<Map<String, Value>> for ScoreValue {
    fn from(map: Map<String, Value>) -> Self {
        Self::Dict(map)
    }
}

impl From<i64> for ScoreValue {
    fn from(n: i64) -> Self {
        Self::Number(n.into())
    }
}

impl From<bool> for ScoreValue {
    fn from(b: bool) -> Self {
        Self::Bool(b)
    }
}

impl From<&str> for ScoreValue {
    fn from(s: &str) -> Self {
        Self::String(s.into())
    }
}

/// One scorer's verdict on a sample.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Score {
    /// The value.
    pub value: ScoreValue,
    /// The answer that was scored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// Why the scorer gave this value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
    /// Free-form metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    /// Edits made to the score after the fact (Inspect always writes the list).
    #[serde(default)]
    pub history: Vec<Value>,
    /// Fields not modelled here (reason, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

impl Score {
    /// A score with only a value.
    pub fn new(value: impl Into<ScoreValue>) -> Self {
        Self { value: value.into(), answer: None, explanation: None, metadata: None, history: Vec::new(), extra: Extra::new() }
    }
}
