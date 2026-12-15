//! Requests the way Inspect built them for mirage, and Inspect's prompt-caching breakpoints.
//!
//! What inspect_ai 0.3.297 sent for `mirage run` and the direct chat engine (from a recorded log, and
//! `GenerateConfig(internal_tools=False)` with nothing else set): `max_tokens` 32000, no `temperature`,
//! `tool_choice` auto, no `thinking` unless the model binds thinking blocks (then adaptive thinking with
//! `drop_block` and the `thinking-binding-controls-2026-08-01` beta), streamed, and prompt caching on.

use serde_json::json;

use crate::names::{api_id, binds_thinking};
use crate::types::{Content, ContentBlock, Message, Request, System, Tool, ToolChoice};

/// Inspect's `max_tokens` for Claude models when the config sets none (`ANTHROPIC_MAX_TOKENS`).
pub const DEFAULT_MAX_TOKENS: u32 = 32_000;

/// The beta that lets a model drop thinking blocks whose history changed.
pub const THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";

impl Request {
    /// A request for `model` (any form `names::api_id` takes) with Inspect's defaults for it.
    pub fn for_model(model: &str) -> Request {
        let model = api_id(model).unwrap_or_else(|| model.to_owned());
        let mut request = Request { max_tokens: DEFAULT_MAX_TOKENS, ..Request::default() };
        if binds_thinking(&model) {
            // Adaptive thinking is these models' default, so naming it changes nothing but allows the binding.
            request.thinking = Some(json!({"type": "adaptive", "block_binding": {"prefix_mismatch_behavior": "drop_block"}}));
            request.betas.push(THINKING_BINDING_BETA.to_owned());
        }
        request.model = model;
        request
    }

    /// Sets the system prompt.
    pub fn with_system(mut self, system: impl Into<System>) -> Request {
        self.system = Some(system.into());
        self
    }

    /// Sets the tools, with `tool_choice` auto when there are any.
    pub fn with_tools(mut self, tools: Vec<Tool>) -> Request {
        self.tool_choice = (!tools.is_empty()).then(ToolChoice::auto);
        self.tools = Some(tools);
        self
    }

    /// Appends a message.
    pub fn with_message(mut self, message: Message) -> Request {
        self.messages.push(message);
        self
    }

    /// A copy with Inspect's cache breakpoints: automatic caching for the messages (top-level `cache_control`),
    /// and explicit breakpoints on the last system block, the last tool, and the second-to-last cacheable message
    /// block, which gives lookback a fallback when the last block changes.
    pub fn with_cache_breakpoints(&self) -> Request {
        let mark = || json!({"type": "ephemeral"});
        let mut request = self.clone();
        request.cache_control = Some(mark());
        if let Some(system) = request.system.take() {
            let mut blocks = match system {
                System::Text(text) => vec![ContentBlock::text(text)],
                System::Blocks(blocks) => blocks,
            };
            if let Some(extra) = blocks.last_mut().and_then(ContentBlock::extra_mut) {
                extra.insert("cache_control".into(), mark());
            }
            request.system = Some(System::Blocks(blocks));
        }
        if let Some(tool) = request.tools.as_mut().and_then(|t| t.last_mut()) {
            tool.extra.insert("cache_control".into(), mark());
        }
        let mut seen = 0;
        'messages: for message in request.messages.iter_mut().rev() {
            match &mut message.content {
                // A string counts as a block but can't carry a mark.
                Content::Text(_) => {
                    seen += 1;
                    if seen >= 2 {
                        break;
                    }
                }
                Content::Blocks(blocks) => {
                    for block in blocks.iter_mut().rev() {
                        if matches!(block.kind(), "thinking" | "redacted_thinking" | "fallback") {
                            continue;
                        }
                        seen += 1;
                        if seen == 2 {
                            if let Some(extra) = block.extra_mut() {
                                extra.insert("cache_control".into(), mark());
                            }
                            break 'messages;
                        }
                    }
                }
            }
        }
        request
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ThinkingBlock, ToolResultBlock, ToolUseBlock};
    use serde_json::Value;

    fn web_tools() -> Vec<Tool> {
        let schema = |arg: &str| json!({"type": "object", "properties": {arg: {"type": "string"}}, "required": [arg], "additionalProperties": false});
        vec![Tool::custom("web_search", "Search.", schema("query")), Tool::custom("web_fetch", "Fetch.", schema("url"))]
    }

    #[test]
    fn haiku_5_5_gets_what_inspect_sent() {
        let req = Request::for_model("haiku-5-5").with_system("The date.").with_tools(web_tools()).with_message(Message::user("hi"));
        let body = serde_json::to_value(&req).unwrap();
        assert_eq!(body["model"], "claude-haiku-5-5");
        assert_eq!(body["max_tokens"], 32000);
        assert_eq!(body["thinking"], json!({"type": "adaptive", "block_binding": {"prefix_mismatch_behavior": "drop_block"}}));
        assert_eq!(body["tool_choice"], json!({"type": "auto"}));
        assert!(body.get("temperature").is_none());
        assert_eq!(req.betas, [THINKING_BINDING_BETA]);
    }

    #[test]
    fn older_models_get_no_thinking_field() {
        let req = Request::for_model("anthropic/claude-sonnet-4-5");
        assert_eq!(req.model, "claude-sonnet-4-5");
        assert!(req.thinking.is_none() && req.betas.is_empty());
    }

    #[test]
    fn cache_breakpoints_match_inspects_request() {
        let req = Request::for_model("haiku-5-5")
            .with_system("The date.")
            .with_tools(web_tools())
            .with_message(Message::user("question"))
            .with_message(Message::assistant(vec![
                ContentBlock::Thinking(ThinkingBlock { signature: "s".into(), ..Default::default() }),
                ContentBlock::ToolUse(ToolUseBlock::new("t1", "web_search", json!({"query": "a"}))),
                ContentBlock::ToolUse(ToolUseBlock::new("t2", "web_search", json!({"query": "b"}))),
            ]))
            .with_message(Message::user_blocks(vec![
                ContentBlock::ToolResult(ToolResultBlock { tool_use_id: "t1".into(), ..Default::default() }),
                ContentBlock::ToolResult(ToolResultBlock { tool_use_id: "t2".into(), ..Default::default() }),
            ]));
        let body = serde_json::to_value(req.with_cache_breakpoints()).unwrap();
        let mark = json!({"type": "ephemeral"});
        assert_eq!(body["cache_control"], mark);
        assert_eq!(body["system"], json!([{"type": "text", "text": "The date.", "cache_control": mark}]));
        assert!(body["tools"][0].get("cache_control").is_none());
        assert_eq!(body["tools"][1]["cache_control"], mark);
        let marked: Vec<(usize, usize)> = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .flat_map(|(m, msg)| msg["content"].as_array().cloned().unwrap_or_default().into_iter().enumerate().map(move |(b, block)| (m, b, block)))
            .filter(|(_, _, block)| block.get("cache_control").is_some())
            .map(|(m, b, _)| (m, b))
            .collect();
        assert_eq!(marked, [(2, 0)], "the first of two tool results, as in the recorded log");
        assert_eq!(serde_json::to_value(&req).unwrap()["cache_control"], Value::Null, "the original is untouched");
    }
}
