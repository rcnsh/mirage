//! A Messages-shaped request as a Responses API body.

use serde_json::{Map, Value, json};

use super::ITEM;
use super::response::message_text;
use crate::types::{Content, ContentBlock, Message, Request, Role, System, TextBlock, Tool, ToolChoice, ToolResultBlock, ToolUseBlock};

/// The `POST /responses` body for `request`, without `stream` (the client sets it).
pub fn body(request: &Request) -> Value {
    let mut body = Map::new();
    body.insert("model".into(), request.model.clone().into());
    body.insert("input".into(), input(&request.messages).into());
    if let Some(instructions) = request.system.as_ref().map(instructions).filter(|text| !text.is_empty()) {
        body.insert("instructions".into(), instructions.into());
    }
    let tools = tools(request.tools.as_deref().unwrap_or_default());
    if !tools.is_empty() {
        body.insert("tools".into(), tools.into());
        if let Some(choice) = &request.tool_choice {
            body.insert("tool_choice".into(), tool_choice(choice));
        }
    }
    if request.max_tokens > 0 {
        body.insert("max_output_tokens".into(), request.max_tokens.into());
    }
    if let Some(temperature) = request.temperature {
        body.insert("temperature".into(), temperature.into());
    }
    for (key, value) in &request.extra {
        body.entry(key.clone()).or_insert_with(|| value.clone());
    }
    // A request written for the Messages API asks a level as `output_config.effort`, which the Responses API
    // takes as `reasoning.effort`.
    if let Some(effort) = body.remove("output_config").and_then(|config| config.get("effort").cloned()) {
        let reasoning = body.entry("reasoning").or_insert_with(|| Value::Object(Map::new()));
        if let Some(reasoning) = reasoning.as_object_mut() {
            reasoning.entry("effort").or_insert(effort);
        }
    }
    Value::Object(body)
}

fn instructions(system: &System) -> String {
    match system {
        System::Text(text) => text.clone(),
        System::Blocks(blocks) => blocks.iter().filter_map(text_of).filter(|text| !text.is_empty()).collect::<Vec<_>>().join("\n\n"),
    }
}

fn text_of(block: &ContentBlock) -> Option<&str> {
    match block {
        ContentBlock::Text(text) => Some(&text.text),
        _ => None,
    }
}

fn namespaced(name: &str) -> (Option<&str>, &str) {
    match name.split_once('.') {
        Some((namespace, function)) => (Some(namespace), function),
        None => (None, name),
    }
}

/// The tools as the API takes them: a function each, the ones with a namespace gathered into one namespace tool
/// where the first of them stood. A server tool (it has no schema) has no place here.
fn tools(tools: &[Tool]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for tool in tools {
        let Some(schema) = &tool.input_schema else { continue };
        let (namespace, name) = namespaced(&tool.name);
        let function = json!({"type": "function", "name": name, "description": tool.description.as_deref().unwrap_or_default(), "strict": false, "parameters": schema});
        let Some(namespace) = namespace else {
            out.push(function);
            continue;
        };
        match out.iter_mut().find(|t| t["type"] == "namespace" && t["name"] == namespace).and_then(|t| t["tools"].as_array_mut()) {
            Some(functions) => functions.push(function),
            None => out.push(json!({"type": "namespace", "name": namespace, "description": format!("Tools in the {namespace} namespace."), "tools": [function]})),
        }
    }
    out
}

fn tool_choice(choice: &ToolChoice) -> Value {
    match (choice.kind.as_str(), &choice.name) {
        ("any", _) => "required".into(),
        ("none", _) => "none".into(),
        ("tool", Some(name)) => {
            let (namespace, function) = namespaced(name);
            let mut choice = json!({"type": "function", "name": function});
            if let Some(namespace) = namespace {
                choice["namespace"] = namespace.into();
            }
            choice
        }
        _ => "auto".into(),
    }
}

fn input(messages: &[Message]) -> Vec<Value> {
    let mut items = Vec::new();
    for message in messages {
        let blocks = message.blocks();
        match message.role {
            Role::User => user_items(&blocks, &mut items),
            Role::Assistant => items.extend(blocks.iter().filter_map(assistant_item)),
        }
    }
    items
}

/// A user message's items: its text as one `message` item per run of text blocks, and each tool result as a
/// `function_call_output`, in the order they stand.
fn user_items(blocks: &[ContentBlock], items: &mut Vec<Value>) {
    let mut text: Vec<Value> = Vec::new();
    let flush = |text: &mut Vec<Value>, items: &mut Vec<Value>| {
        if !text.is_empty() {
            items.push(json!({"type": "message", "role": "user", "content": std::mem::take(text)}));
        }
    };
    for block in blocks {
        match block {
            ContentBlock::Text(part) => text.push(input_text(&part.text)),
            ContentBlock::ToolResult(result) => {
                flush(&mut text, items);
                items.push(tool_output(result));
            }
            _ => {}
        }
    }
    flush(&mut text, items);
}

fn input_text(text: &str) -> Value {
    json!({"type": "input_text", "text": text})
}

/// A tool result as the model reads it: its text as `input_text` parts. The API has no error flag, so a failed
/// call's message is the output, as Inspect sends it.
fn tool_output(result: &ToolResultBlock) -> Value {
    let parts: Vec<Value> = match &result.content {
        Some(Content::Text(text)) => vec![input_text(text)],
        Some(Content::Blocks(blocks)) => blocks.iter().filter_map(text_of).map(input_text).collect(),
        None => Vec::new(),
    };
    let output = if parts.is_empty() { Value::from("") } else { Value::from(parts) };
    json!({"type": "function_call_output", "call_id": result.tool_use_id, "output": output})
}

/// One block of an assistant message as the item it stands for; None for a block that is no item of this API's
/// (Claude's thinking, a server tool's blocks, empty text).
fn assistant_item(block: &ContentBlock) -> Option<Value> {
    match block {
        ContentBlock::Thinking(thinking) => reasoning_item(&thinking.signature),
        ContentBlock::Text(text) => kept_item(&text.extra, |item| item["type"] == "message" && message_text(item) == text.text).or_else(|| new_message(text)),
        ContentBlock::ToolUse(call) => Some(kept_item(&call.extra, |item| is_call(item, call)).unwrap_or_else(|| new_call(call))),
        // An item this crate doesn't model, kept whole when it arrived.
        ContentBlock::Other(item) => Some(item.clone()),
        _ => None,
    }
}

/// The item a block kept ([`ITEM`]), if the block still says what it says.
fn kept_item(extra: &Map<String, Value>, same: impl Fn(&Value) -> bool) -> Option<Value> {
    extra.get(ITEM).filter(|item| same(item)).cloned()
}

fn is_call(item: &Value, call: &ToolUseBlock) -> bool {
    let (namespace, name) = namespaced(&call.name);
    let arguments = item["arguments"].as_str().and_then(|raw| serde_json::from_str::<Value>(raw).ok());
    item["type"] == "function_call" && item["call_id"] == call.id.as_str() && item["name"] == name && item["namespace"].as_str() == namespace && arguments.as_ref() == Some(&call.input)
}

/// The reasoning item a thinking block's signature holds. The API can only use one that carries its encrypted
/// content: with `store` off it keeps nothing to find the item's id in.
fn reasoning_item(signature: &str) -> Option<Value> {
    let item: Value = serde_json::from_str(signature).ok()?;
    let usable = item["type"] == "reasoning" && item["encrypted_content"].as_str().is_some_and(|content| !content.is_empty());
    usable.then_some(item)
}

/// A text block without its item, as Inspect writes an assistant message it has no id for.
fn new_message(text: &TextBlock) -> Option<Value> {
    (!text.text.is_empty()).then(|| json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text.text, "annotations": [], "logprobs": []}], "status": "completed"}))
}

fn new_call(call: &ToolUseBlock) -> Value {
    let (namespace, name) = namespaced(&call.name);
    let input = if call.input.is_null() { json!({}) } else { call.input.clone() };
    let mut item = json!({"type": "function_call", "call_id": call.id, "name": name, "arguments": input.to_string()});
    if let Some(namespace) = namespace {
        item["namespace"] = namespace.into();
    }
    item
}
