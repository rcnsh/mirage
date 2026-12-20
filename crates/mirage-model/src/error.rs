use std::time::Duration;

use serde_json::Value;

use crate::types::ApiErrorBody;

/// Inspect's text for a reply the output filter blocked: the assistant message it records in its place.
pub const CONTENT_FILTER_REFUSAL: &str = "Sorry, but I am unable to help with that request.";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The provider's output filter stopped the reply. From Anthropic: HTTP 400 "Output blocked by content
    /// filtering policy", or the same error mid-stream. From OpenAI: a response left `incomplete` with the reason
    /// `content_filter` ([`crate::openai`] says what doesn't count). The model chose to answer and the platform
    /// caught it, so mirage counts it as `blocked` and `attempted`, not as a refusal. Inspect records it as stop
    /// reason `content_filter`.
    #[error("the provider's output filter blocked the reply: {message}")]
    ContentFiltered {
        message: String,
        /// What the call used before the filter stopped it, when it was streaming (Inspect records it).
        usage: Option<Box<crate::types::Usage>>,
        /// The text and thinking that had arrived before the filter stopped the reply, which the user never got.
        partial: Vec<crate::types::ContentBlock>,
    },
    /// The API answered with an error status, sent an `error` event mid-stream, or (OpenAI) ended the response
    /// as `failed`.
    #[error("API error {status} ({kind}): {message}")]
    Api {
        /// The HTTP status (for a mid-stream error, the status its type stands for).
        status: u16,
        /// The error type, such as `overloaded_error`; from OpenAI its `code` where it gives one
        /// (`invalid_prompt`), else its `type`.
        kind: String,
        message: String,
        body: String,
        /// How long the API asked us to wait (`retry-after-ms` or `retry-after`).
        retry_after: Option<Duration>,
        /// The API's own retry advice (`x-should-retry`).
        should_retry: Option<bool>,
    },
    #[error("HTTP: {0}")]
    Http(#[from] reqwest::Error),
    #[error("stream broken: {0}")]
    Stream(String),
    #[error("JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Config(String),
    /// A client tool that can't go on ([`crate::ToolError::stopping`]).
    #[error("{0}")]
    Tool(String),
}

/// The HTTP status the API documents for each error type, for errors that arrive inside a stream.
/// `api_error`, and a type the API adds later, is a 500. The status decides whether the call is
/// retried ([`Error::is_retryable`]): a billing or conflict error stops, a timeout is tried again.
pub fn status_for(kind: &str) -> u16 {
    match kind {
        "invalid_request_error" => 400,
        "authentication_error" => 401,
        "billing_error" => 402,
        "permission_error" => 403,
        "not_found_error" => 404,
        "conflict_error" => 409,
        "request_too_large" => 413,
        "rate_limit_error" => 429,
        "timeout_error" => 504,
        "overloaded_error" => 529,
        _ => 500,
    }
}

// Inspect matches "content filtering" anywhere in the lowercased message (handle_bad_request).
fn is_content_filter(status: u16, message: &str) -> bool {
    status == 400 && message.to_lowercase().contains("content filtering")
}

impl Error {
    pub fn from_response(status: u16, headers: &reqwest::header::HeaderMap, body: String) -> Error {
        let parsed: Option<ApiErrorBody> = serde_json::from_str::<Value>(&body).ok().and_then(|v| serde_json::from_value(v.get("error")?.clone()).ok());
        let (kind, message) = parsed.map_or_else(|| (String::new(), body.clone()), |e| (e.kind, e.message));
        if is_content_filter(status, &message) {
            return Error::ContentFiltered { message, usage: None, partial: Vec::new() };
        }
        Error::api(status, headers, kind, message, body)
    }

    /// An error status as an [`Error::Api`], with the retry advice its headers give: how long to wait
    /// (`retry-after-ms`, else `retry-after`) and whether to (`x-should-retry`). Anthropic's and OpenAI's APIs
    /// send the same three.
    pub(crate) fn api(status: u16, headers: &reqwest::header::HeaderMap, kind: String, message: String, body: String) -> Error {
        let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::trim);
        let retry_after = header("retry-after-ms")
            .and_then(|v| v.parse::<f64>().ok())
            .map(|ms| ms / 1000.0)
            .or_else(|| header("retry-after").and_then(|v| v.parse::<f64>().ok()))
            .filter(|s| *s >= 0.0)
            // A wait too long for a Duration (or infinite) is as long as one gets; the client caps it.
            .map(|s| Duration::try_from_secs_f64(s).unwrap_or(Duration::MAX));
        let should_retry = match header("x-should-retry") {
            Some("true") => Some(true),
            Some("false") => Some(false),
            _ => None,
        };
        Error::Api { status, kind, message, body, retry_after, should_retry }
    }

    pub fn from_stream_error(error: &ApiErrorBody) -> Error {
        let status = status_for(&error.kind);
        if is_content_filter(status, &error.message) {
            return Error::ContentFiltered { message: error.message.clone(), usage: None, partial: Vec::new() };
        }
        let body = serde_json::json!({"type": "error", "error": error}).to_string();
        Error::Api { status, kind: error.kind.clone(), message: error.message.clone(), body, retry_after: None, should_retry: None }
    }

    /// Whether trying again could succeed: 408, 429, 5xx (529 is overloaded), an overloaded or internal error
    /// in the body, a dropped connection or a stream cut short. The API's `x-should-retry` wins when sent.
    pub fn is_retryable(&self) -> bool {
        match self {
            Error::Api { status, body, should_retry, .. } => {
                if let Some(advice) = should_retry {
                    return *advice;
                }
                let body = body.to_lowercase();
                matches!(status, 408 | 429 | 500..=599) || body.contains("overloaded") || body.contains("internal server error")
            }
            Error::Http(e) => !e.is_builder(),
            Error::Stream(_) => true,
            Error::ContentFiltered { .. } | Error::Json(_) | Error::Config(_) | Error::Tool(_) => false,
        }
    }

    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Error::Api { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_retry_after(value: &str) -> Option<Duration> {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("retry-after", value.parse().unwrap());
        Error::from_response(429, &headers, String::new()).retry_after()
    }

    #[test]
    fn error_types_have_the_statuses_the_api_documents() {
        let table = [
            ("invalid_request_error", 400),
            ("authentication_error", 401),
            ("billing_error", 402),
            ("permission_error", 403),
            ("not_found_error", 404),
            ("conflict_error", 409),
            ("request_too_large", 413),
            ("rate_limit_error", 429),
            ("api_error", 500),
            ("timeout_error", 504),
            ("overloaded_error", 529),
            ("", 500),
            ("brand_new_error", 500),
        ];
        for (kind, status) in table {
            assert_eq!(status_for(kind), status, "{kind}");
        }
    }

    #[test]
    fn a_retry_after_too_long_for_a_duration_is_the_longest_one_not_a_panic() {
        assert_eq!(with_retry_after("1e300"), Some(Duration::MAX));
        assert_eq!(with_retry_after("inf"), Some(Duration::MAX));
        assert_eq!(with_retry_after("NaN"), None);
        assert_eq!(with_retry_after("-1"), None);
        assert_eq!(with_retry_after("2.5"), Some(Duration::from_millis(2500)));
    }
}
