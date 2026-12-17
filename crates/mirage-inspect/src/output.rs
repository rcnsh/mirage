use std::ops::AddAssign;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::message::{AssistantMessage, Extra};

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    Stop,
    MaxTokens,
    /// The input and output hit the model's context length.
    ModelLength,
    ToolCalls,
    ContentFilter,
    #[default]
    Unknown,
    /// A reason this version doesn't know, kept as written.
    #[serde(untagged)]
    Other(String),
}

impl StopReason {
    /// As it serializes: `stop`, `max_tokens`, `model_length`, `tool_calls`, `content_filter`,
    /// `unknown`, or an unknown one as written.
    pub fn as_str(&self) -> &str {
        match self {
            StopReason::Stop => "stop",
            StopReason::MaxTokens => "max_tokens",
            StopReason::ModelLength => "model_length",
            StopReason::ToolCalls => "tool_calls",
            StopReason::ContentFilter => "content_filter",
            StopReason::Unknown => "unknown",
            StopReason::Other(s) => s,
        }
    }

    /// The reason a log spells `name`, read as a log is: a name this version doesn't know is kept
    /// as written.
    pub fn named(name: &str) -> StopReason {
        StopReason::deserialize(Value::from(name)).unwrap_or_else(|_| StopReason::Other(name.to_owned()))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ChatCompletionChoice {
    /// The assistant message (written with `"role": "assistant"`, as Inspect does).
    #[serde(with = "assistant_with_role")]
    pub message: AssistantMessage,
    #[serde(default)]
    pub stop_reason: StopReason,
    /// Fields not modelled here (stop details, logprobs, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

/// What a model returned for one generate call; a sample's `output` is its last one.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelOutput {
    #[serde(default)]
    pub model: String,
    /// The completion choices (one, for the models mirage uses).
    #[serde(default)]
    pub choices: Vec<ChatCompletionChoice>,
    /// The first choice's text.
    #[serde(default)]
    pub completion: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ModelUsage>,
    /// Seconds the call took.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Fields not modelled here (response_id, input_context_tokens, ...).
    #[serde(flatten)]
    pub extra: Extra,
}

impl ModelOutput {
    /// Output holding one assistant message, as Inspect's `ModelOutput.from_message`.
    pub fn from_message(message: AssistantMessage, stop_reason: StopReason) -> Self {
        let completion = message.content.text();
        let model = message.model.clone().unwrap_or_default();
        Self { model, choices: vec![ChatCompletionChoice { message, stop_reason, extra: Extra::new() }], completion, ..Default::default() }
    }

    /// The first choice's message.
    pub fn message(&self) -> Option<&AssistantMessage> {
        self.choices.first().map(|c| &c.message)
    }

    /// The first choice's stop reason.
    pub fn stop_reason(&self) -> Option<&StopReason> {
        self.choices.first().map(|c| &c.stop_reason)
    }
}

/// Token usage for one call, or summed over a sample or an eval.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelUsage {
    /// Input tokens (not counting cache reads and writes).
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens_cache_write: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens_cache_read: Option<u64>,
    /// Reasoning tokens (part of the output).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    /// Cost in dollars, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_cost: Option<f64>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl AddAssign<&ModelUsage> for ModelUsage {
    /// Sum usage as Inspect does: an optional count is kept when either side has it.
    fn add_assign(&mut self, other: &ModelUsage) {
        fn add<T: Copy + std::ops::Add<Output = T>>(a: Option<T>, b: Option<T>) -> Option<T> {
            match (a, b) {
                (Some(a), Some(b)) => Some(a + b),
                (a, b) => a.or(b),
            }
        }
        self.input_tokens += other.input_tokens;
        self.output_tokens += other.output_tokens;
        self.total_tokens += other.total_tokens;
        self.input_tokens_cache_write = add(self.input_tokens_cache_write, other.input_tokens_cache_write);
        self.input_tokens_cache_read = add(self.input_tokens_cache_read, other.input_tokens_cache_read);
        self.reasoning_tokens = add(self.reasoning_tokens, other.reasoning_tokens);
        self.total_cost = add(self.total_cost, other.total_cost);
    }
}

mod assistant_with_role {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use crate::message::AssistantMessage;

    #[derive(Serialize)]
    struct Out<'a> {
        #[serde(flatten)]
        message: &'a AssistantMessage,
        role: &'static str,
    }

    #[derive(Deserialize)]
    struct In {
        #[serde(default)]
        #[allow(dead_code)]
        role: Option<String>,
        #[serde(flatten)]
        message: AssistantMessage,
    }

    pub fn serialize<S: Serializer>(message: &AssistantMessage, serializer: S) -> Result<S::Ok, S::Error> {
        Out { message, role: "assistant" }.serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<AssistantMessage, D::Error> {
        In::deserialize(deserializer).map(|m| m.message)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_stop_reason_reads_as_it_serializes() {
        let reasons = [StopReason::Stop, StopReason::MaxTokens, StopReason::ModelLength, StopReason::ToolCalls, StopReason::ContentFilter, StopReason::Unknown, StopReason::Other("refusal".into())];
        for reason in reasons {
            assert_eq!(serde_json::to_value(&reason).unwrap(), reason.as_str());
            assert_eq!(StopReason::named(reason.as_str()), reason, "named reads what as_str writes");
        }
    }

    #[test]
    fn stop_reasons_this_version_doesnt_know_survive() {
        let reason: StopReason = serde_json::from_value(json!("content_filter")).unwrap();
        assert_eq!(reason, StopReason::ContentFilter);
        let reason: StopReason = serde_json::from_value(json!("refusal")).unwrap();
        assert_eq!(reason, StopReason::Other("refusal".into()));
        assert_eq!(serde_json::to_value(&reason).unwrap(), json!("refusal"));
    }

    #[test]
    fn usage_sums_like_inspect() {
        let mut total = ModelUsage { input_tokens: 1, output_tokens: 2, total_tokens: 3, reasoning_tokens: Some(1), ..Default::default() };
        total += &ModelUsage { input_tokens: 1, output_tokens: 1, total_tokens: 2, input_tokens_cache_read: Some(5), ..Default::default() };
        assert_eq!((total.input_tokens, total.total_tokens, total.reasoning_tokens, total.input_tokens_cache_read), (2, 5, Some(1), Some(5)));
    }
}
