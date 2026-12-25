//! Requests the way Inspect built them for mirage, and Inspect's prompt-caching breakpoints.
//! The defaults are inspect_ai 0.3.297's with `GenerateConfig(internal_tools=False)`: its Anthropic provider's,
//! and its Responses provider's (`completion_params_responses`) for an OpenAI model.

use serde_json::{Value, json};

use crate::names::{Provider, binds_thinking, has_reasoning_options, resolve};
use crate::types::{Content, ContentBlock, Message, Request, System, Tool};

/// Inspect's `max_tokens` for Claude models when the config sets none (`ANTHROPIC_MAX_TOKENS`).
pub const DEFAULT_MAX_TOKENS: u32 = 32_000;

/// The beta that lets a model drop thinking blocks whose history changed.
pub const THINKING_BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";

impl Request {
    /// A request for `model` (any form [`resolve`] takes) with Inspect's defaults for it and its provider. A
    /// name whose provider mirage can't call gets Claude's, under the name as given; no client takes it. An
    /// endpoint's model gets the Messages API's one required setting and nothing that names a provider's
    /// feature, since the endpoint may serve any model behind either API.
    pub fn for_model(model: &str) -> Request {
        let (provider, model) = resolve(model).unwrap_or_else(|_| (Provider::Anthropic, model.to_owned()));
        let mut request = Request { provider: provider.clone(), ..Request::default() };
        match provider {
            Provider::Anthropic => {
                request.max_tokens = DEFAULT_MAX_TOKENS;
                if binds_thinking(&model) {
                    // Adaptive thinking is these models' default; naming it allows the binding.
                    request.thinking = Some(json!({"type": "adaptive", "block_binding": {"prefix_mismatch_behavior": "drop_block"}, "display": "summarized"}));
                    request.betas.push(THINKING_BINDING_BETA.to_owned());
                }
            }
            Provider::Endpoint(_) => request.max_tokens = DEFAULT_MAX_TOKENS,
            // The Responses fields have no place of their own in a Messages-shaped request, so they are its
            // `extra`, which the OpenAI client sends as it is.
            Provider::OpenAi => {
                let reasons = has_reasoning_options(&model);
                request.extra.insert("include".into(), if reasons { json!(["reasoning.encrypted_content"]) } else { json!([]) });
                request.extra.insert("store".into(), false.into());
                if reasons {
                    request.extra.insert("reasoning".into(), json!({"summary": "auto"}));
                }
            }
        }
        request.model = model;
        request
    }

    /// The model's id as a reply names it: its maker's, where the request is written for its maker.
    pub fn spoken_id(&self) -> &str {
        self.identity.as_ref().map_or(&self.model, |identity| &identity.id)
    }

    /// A request for `model` on `route`: where the route speaks the maker's API of the model its id names, the
    /// maker's request ([`Request::for_model`] of that model) under the endpoint's id, else `model`'s own.
    pub fn for_route(model: &str, route: Option<&crate::Route>) -> Request {
        let plain = Request::for_model(model);
        let Some(identity) = route.and_then(crate::Route::makers) else { return plain };
        Request { provider: plain.provider, model: plain.model, identity: Some(identity.clone()), ..Request::for_model(&identity.name()) }
    }

    /// Whose API this request is written for: its model's maker where an endpoint carries the maker's settings,
    /// else its provider.
    pub fn speaks(&self) -> &Provider {
        self.identity.as_ref().map_or(&self.provider, |identity| &identity.provider)
    }

    /// The generation config this request sends, as a run's provenance records it: the body its provider's
    /// client would send, without the conversation (the messages, the system prompt, the tools) and `stream`.
    pub fn generation(&self) -> Value {
        let (mut body, conversation): (Value, &[&str]) = match self.speaks() {
            Provider::Anthropic | Provider::Endpoint(_) => (serde_json::to_value(self).unwrap_or(Value::Null), &["messages", "system", "tools"]),
            Provider::OpenAi => (crate::openai::body(self), &["input", "instructions", "tools"]),
        };
        if let Some(map) = body.as_object_mut() {
            for key in conversation {
                map.remove(*key);
            }
        }
        body
    }

    pub fn with_system(mut self, system: impl Into<System>) -> Request {
        self.system = Some(system.into());
        self
    }

    pub fn with_tools(mut self, tools: Vec<Tool>) -> Request {
        self.tool_choice = (!tools.is_empty()).then(|| json!({"type": "auto"}));
        self.tools = Some(tools);
        self
    }

    pub fn with_message(mut self, message: Message) -> Request {
        self.messages.push(message);
        self
    }

    /// A copy with Inspect's cache breakpoints: automatic caching for the messages (top-level `cache_control`),
    /// and explicit breakpoints on the last system block, the last tool, and the second-to-last cacheable message
    /// block, which gives lookback a fallback when the last block changes.
    ///
    /// Only Anthropic's API takes the marks, so a request for another provider comes back without any.
    pub fn with_cache_breakpoints(&self) -> Request {
        let mut request = self.without_empty_system();
        if *request.speaks() != Provider::Anthropic {
            return request;
        }
        request.cache_control = Some(mark());
        request.mark_system();
        request.mark_last_tool();
        request.mark_lookback();
        request
    }

    /// A copy without empty system text, which Inspect never sent (the API rejects an empty text block).
    pub fn without_empty_system(&self) -> Request {
        let mut request = self.clone();
        request.system = match request.system.take() {
            Some(System::Text(text)) if text.is_empty() => None,
            Some(System::Blocks(blocks)) => {
                let blocks: Vec<ContentBlock> = blocks.into_iter().filter(|b| !matches!(b, ContentBlock::Text(t) if t.text.is_empty())).collect();
                (!blocks.is_empty()).then_some(System::Blocks(blocks))
            }
            other => other,
        };
        request
    }

    /// Marks the last system block, turning a string into a block.
    fn mark_system(&mut self) {
        let Some(system) = self.system.take() else { return };
        let mut blocks = match system {
            System::Text(text) => vec![ContentBlock::text(text)],
            System::Blocks(blocks) => blocks,
        };
        if let Some(extra) = blocks.last_mut().and_then(ContentBlock::extra_mut) {
            extra.insert("cache_control".into(), mark());
        }
        self.system = Some(System::Blocks(blocks));
    }

    fn mark_last_tool(&mut self) {
        if let Some(tool) = self.tools.as_mut().and_then(|t| t.last_mut()) {
            tool.extra.insert("cache_control".into(), mark());
        }
    }

    fn mark_lookback(&mut self) {
        let mut seen = 0;
        for message in self.messages.iter_mut().rev() {
            match &mut message.content {
                // A string counts as a block but can't carry a mark.
                Content::Text(_) => {
                    seen += 1;
                    if seen >= 2 {
                        return;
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
                            return;
                        }
                    }
                }
            }
        }
    }
}

fn mark() -> Value {
    json!({"type": "ephemeral"})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ThinkingBlock, ToolResultBlock, ToolUseBlock};

    fn web_tools() -> Vec<Tool> {
        let schema = |arg: &str| json!({"type": "object", "properties": {arg: {"type": "string"}}, "required": [arg], "additionalProperties": false});
        vec![Tool::custom("web_search", "Search.", schema("query")), Tool::custom("web_fetch", "Fetch.", schema("url"))]
    }

    #[test]
    fn older_models_get_no_thinking_field() {
        let req = Request::for_model("anthropic/claude-sonnet-4-5");
        assert_eq!(req.model, "claude-sonnet-4-5");
        assert!(req.thinking.is_none() && req.betas.is_empty());
    }

    #[test]
    fn an_openai_model_gets_what_inspects_responses_provider_sends() {
        for name in ["gpt-6-luna", "openai/gpt-6-luna"] {
            let req = Request::for_model(name);
            assert_eq!((req.provider, req.model.as_str(), req.max_tokens), (Provider::OpenAi, "gpt-6-luna", 0), "{name}");
            assert!(req.thinking.is_none() && req.betas.is_empty() && req.cache_control.is_none(), "nothing of Claude's");
            assert_eq!(Value::Object(req.extra), json!({"include": ["reasoning.encrypted_content"], "store": false, "reasoning": {"summary": "auto"}}));
        }
        let req = Request::for_model("gpt-4.1");
        assert_eq!(req.provider, Provider::OpenAi);
        assert_eq!(Value::Object(req.extra), json!({"include": [], "store": false}));
        // One named by its provider alone is still OpenAI's, and a name Inspect can't place gets what the
        // current frontier model gets.
        let req = Request::for_model("openai/llama-3");
        assert_eq!(req.provider, Provider::OpenAi);
        assert_eq!(Value::Object(req.extra), json!({"include": ["reasoning.encrypted_content"], "store": false, "reasoning": {"summary": "auto"}}));
        assert_eq!(Request::for_model("openai/llama-3").model, "llama-3");
        assert_eq!(Request::for_model("haiku-5-5").provider, Provider::Anthropic);
    }

    #[test]
    fn the_recorded_generation_config_is_what_each_provider_is_sent() {
        let claude = Request::for_model("haiku-5-5").with_system("The date.").with_tools(web_tools()).with_message(Message::user("hi")).generation();
        assert_eq!(
            claude,
            json!({"model": "claude-haiku-5-5", "max_tokens": 32000, "tool_choice": {"type": "auto"}, "thinking": {"type": "adaptive", "block_binding": {"prefix_mismatch_behavior": "drop_block"}, "display": "summarized"}})
        );
        let gpt = Request::for_model("gpt-6-luna").with_system("The date.").with_tools(web_tools()).with_message(Message::user("hi")).generation();
        assert_eq!(gpt, json!({"model": "gpt-6-luna", "tool_choice": "auto", "include": ["reasoning.encrypted_content"], "store": false, "reasoning": {"summary": "auto"}}));
        assert_eq!(Request::for_model("gpt-6-luna").generation(), json!({"model": "gpt-6-luna", "include": ["reasoning.encrypted_content"], "store": false, "reasoning": {"summary": "auto"}}));
    }

    #[test]
    fn only_anthropics_requests_get_cache_breakpoints() {
        let req = Request::for_model("gpt-6-luna").with_system("The date.").with_tools(web_tools()).with_message(Message::user("question"));
        let sent = req.with_cache_breakpoints();
        assert_eq!(sent, req);
        assert!(!serde_json::to_string(&sent).unwrap().contains("cache_control"));
        let unsystemed = Request { system: Some(System::Text(String::new())), ..req };
        assert_eq!(unsystemed.with_cache_breakpoints().system, None, "an empty system prompt is still dropped");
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

    #[test]
    fn empty_system_text_is_dropped() {
        for system in [System::Text(String::new()), System::Blocks(vec![ContentBlock::text("")])] {
            let req = Request { system: Some(system), ..Request::for_model("haiku-5-5").with_message(Message::user("hi")) };
            assert_eq!(req.with_cache_breakpoints().system, None);
            assert_eq!(req.without_empty_system().system, None);
        }
        let kept = Request::for_model("haiku-5-5").with_system(System::Blocks(vec![ContentBlock::text(""), ContentBlock::text("rules")]));
        assert_eq!(kept.without_empty_system().system, Some(System::Blocks(vec![ContentBlock::text("rules")])));
    }
}
