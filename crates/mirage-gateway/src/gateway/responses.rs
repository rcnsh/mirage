//! A Responses API conversation read as Messages API messages, so one set of readers
//! ([`super::transcript`], the app's transcript) serves both APIs' conversations. Pure functions
//! of the `input` items a client sent.
//!
//! Each item becomes a block of the message it belongs to, and neighbours of one role join into
//! one message, as a Messages API client would have sent them:
//!
//! - a `message` of the user or the assistant is its text. A `developer` message is the client's
//!   prompt and is left out, as are `reasoning` and `additional_tools` (the tools Codex declares).
//! - `function_call` and `custom_tool_call` are a `tool_use` block, and `function_call_output` and
//!   `custom_tool_call_output` its `tool_result`, so they read `[calls …]` and `[tool result: …]`
//!   as an Anthropic client's do (promotion's `split_conversation` tells a question from a result
//!   by that text).
//! - any other item is named by its type, on the assistant's side unless it is an `…_output`.
//!
//! Codex's models reach search from code mode: a `custom_tool_call` named `exec` whose input is
//! JavaScript, `const r = await tools.web__run({search_query:[{q:"…"}]}); text(r);`, answered by
//! an output whose first part is the runner's own (`Script completed`, `Wall time …`, `Output:`).
//! A script that makes that one call and no other is read as the call it makes, `web.run` with
//! the commands it passed, and its output as what the search returned: the wrapper says nothing
//! about the web. Any other script is left as the `exec` call it is, one whose argument is nested
//! deeper than any real call's among them ([`MAX_DEPTH`]): a script is whatever a client under
//! test sends, and reading it must never cost the gateway its stack.

use std::collections::HashSet;

use serde_json::{Map, Number, Value, json};

/// The name `web.run` goes by in a transcript: the namespace and the function, as the model
/// knows the tool outside code mode.
const WEB_RUN: &str = "web.run";
/// How a code-mode script calls it.
const WEB_RUN_CALL: &str = "tools.web__run(";

fn text_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// A request's `input` as items: a bare string is one user message.
pub(super) fn items(input: &Value) -> Vec<Value> {
    match input {
        Value::Array(items) => items.clone(),
        Value::String(text) => vec![json!({"type": "message", "role": "user", "content": text})],
        _ => Vec::new(),
    }
}

/// A message item's content as Messages API blocks.
fn content_blocks(content: Option<&Value>) -> Vec<Value> {
    let part = |p: &Value| match text_of(p, "type") {
        "input_text" | "output_text" | "text" | "summary_text" => json!({"type": "text", "text": text_of(p, "text")}),
        "refusal" => json!({"type": "text", "text": text_of(p, "refusal")}),
        other => json!({"type": other}),
    };
    match content {
        Some(Value::String(text)) => vec![json!({"type": "text", "text": text})],
        Some(Value::Array(parts)) => parts.iter().map(part).collect(),
        _ => Vec::new(),
    }
}

/// A tool output as a `tool_result`'s content: its text, or its parts where some aren't text.
/// With `unwrapped`, the code-mode runner's opening part is left off.
fn output_content(output: Option<&Value>, unwrapped: bool) -> Value {
    let parts = match output {
        Some(Value::Array(parts)) => parts.as_slice(),
        Some(Value::String(text)) => return json!(text),
        _ => return json!(""),
    };
    let runner = |p: &Value| {
        let text = text_of(p, "text");
        text.starts_with("Script completed\n") && text.ends_with("Output:\n")
    };
    let parts = if unwrapped && parts.first().is_some_and(runner) { &parts[1..] } else { parts };
    if parts.iter().all(|p| p.get("text").is_some_and(Value::is_string)) {
        return json!(parts.iter().map(|p| text_of(p, "text")).collect::<String>());
    }
    Value::Array(content_blocks(Some(&Value::Array(parts.to_vec()))))
}

/// The commands a code-mode script passes `web.run`, when that call is the only tool call it
/// makes and its argument is a literal.
fn web_run_commands(script: &str) -> Option<Value> {
    if script.matches("tools.").count() != 1 {
        return None;
    }
    let (_, after) = script.split_once(WEB_RUN_CALL)?;
    let mut literal = Literal::new(after);
    let commands = literal.value()?;
    literal.rest.trim_start().starts_with(')').then_some(commands)
}

/// How many objects and arrays a literal may hold one inside another. A `web.run` call's
/// commands are four deep (`{open: [{ref_id: …}]}`, a search's `domains` list one more), so this
/// is far past any real one, and far short of what the stack holds: the literal is read by
/// recursion, and a script is whatever a client under test sends.
const MAX_DEPTH: usize = 32;

/// A JavaScript literal, read as JSON: what a script writes where JSON would do (an object's
/// keys bare, strings in either quote, a comma before a closing bracket). Anything computed
/// (a name, a call, a template with `${`) is no literal, and neither is one nested deeper than
/// [`MAX_DEPTH`].
struct Literal<'a> {
    rest: &'a str,
    /// How many objects and arrays the value being read is inside.
    depth: usize,
}

impl<'a> Literal<'a> {
    fn new(text: &'a str) -> Self {
        Literal { rest: text, depth: 0 }
    }

    /// An object or array's contents, read one level deeper: `None`, as for anything that is no
    /// literal, past [`MAX_DEPTH`]. Every recursion goes through here, so none is unbounded.
    fn nested(&mut self, read: impl FnOnce(&mut Self) -> Option<Value>) -> Option<Value> {
        if self.depth == MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        let value = read(self);
        self.depth -= 1;
        value
    }

    fn skip(&mut self) {
        self.rest = self.rest.trim_start();
    }

    fn take(&mut self, token: &str) -> bool {
        self.skip();
        match self.rest.strip_prefix(token) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    fn value(&mut self) -> Option<Value> {
        self.skip();
        match self.rest.chars().next()? {
            '{' => self.nested(Self::object),
            '[' => self.nested(Self::array),
            '"' | '\'' | '`' => self.string().map(Value::String),
            c if c == '-' || c.is_ascii_digit() => self.number(),
            _ => self.word(),
        }
    }

    fn object(&mut self) -> Option<Value> {
        let mut fields = Map::new();
        self.take("{");
        loop {
            if self.take("}") {
                return Some(Value::Object(fields));
            }
            self.skip();
            let key = if self.rest.starts_with(['"', '\'']) { self.string()? } else { self.name()? };
            if !self.take(":") {
                return None;
            }
            fields.insert(key, self.value()?);
            if !self.take(",") && !self.rest.trim_start().starts_with('}') {
                return None;
            }
        }
    }

    fn array(&mut self) -> Option<Value> {
        let mut items = Vec::new();
        self.take("[");
        loop {
            if self.take("]") {
                return Some(Value::Array(items));
            }
            items.push(self.value()?);
            if !self.take(",") && !self.rest.trim_start().starts_with(']') {
                return None;
            }
        }
    }

    /// A bare object key.
    fn name(&mut self) -> Option<String> {
        let end = self.rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).unwrap_or(self.rest.len());
        let (name, rest) = self.rest.split_at(end);
        self.rest = rest;
        (!name.is_empty()).then(|| name.to_string())
    }

    fn string(&mut self) -> Option<String> {
        let mut chars = self.rest.char_indices();
        let (_, quote) = chars.next()?;
        let mut out = String::new();
        while let Some((at, c)) = chars.next() {
            match c {
                c if c == quote => {
                    self.rest = &self.rest[at + c.len_utf8()..];
                    return Some(out);
                }
                '$' if quote == '`' && self.rest[at..].starts_with("${") => return None,
                '\\' => match chars.next()?.1 {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    'b' => out.push('\u{8}'),
                    'f' => out.push('\u{c}'),
                    'v' => out.push('\u{b}'),
                    '0' => out.push('\0'),
                    '\n' => {}
                    'x' => out.push(hex(&mut chars, 2)?),
                    'u' if self.rest[at + 2..].starts_with('{') => {
                        chars.next();
                        let digits: String = chars.by_ref().map(|(_, c)| c).take_while(|c| *c != '}').collect();
                        out.push(char::from_u32(u32::from_str_radix(&digits, 16).ok()?)?);
                    }
                    'u' => out.push(hex(&mut chars, 4)?),
                    other => out.push(other),
                },
                c => out.push(c),
            }
        }
        None
    }

    fn number(&mut self) -> Option<Value> {
        let end = self.rest.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '+' | '.'))).unwrap_or(self.rest.len());
        let (digits, rest) = self.rest.split_at(end);
        self.rest = rest;
        match digits.parse::<i64>() {
            Ok(n) => Some(Value::from(n)),
            Err(_) => digits.parse::<f64>().ok().and_then(Number::from_f64).map(Value::Number),
        }
    }

    fn word(&mut self) -> Option<Value> {
        let word = self.name()?;
        match word.as_str() {
            "true" => Some(Value::Bool(true)),
            "false" => Some(Value::Bool(false)),
            "null" | "undefined" => Some(Value::Null),
            _ => None,
        }
    }
}

/// The character `digits` hex digits name. A surrogate half, which only a pair of `\u` escapes
/// spells, names none: such a string isn't read.
fn hex(chars: &mut std::str::CharIndices<'_>, digits: usize) -> Option<char> {
    let code: String = chars.by_ref().take(digits).map(|(_, c)| c).collect();
    (code.len() == digits).then(|| u32::from_str_radix(&code, 16).ok()).flatten().and_then(char::from_u32)
}

/// A function call's arguments: the JSON they are written as, or the text where it isn't JSON.
fn arguments(item: &Value) -> Value {
    let raw = text_of(item, "arguments");
    serde_json::from_str(raw).unwrap_or_else(|_| json!(raw))
}

/// One item as the role it belongs to and its block, or `None` for one a conversation's turns
/// leave out. `unwrapped` collects the calls read as the `web.run` call they make, whose outputs
/// are read without the runner's part.
fn block(item: &Value, unwrapped: &mut HashSet<String>) -> Option<(&'static str, Vec<Value>)> {
    let call_id = text_of(item, "call_id");
    match text_of(item, "type") {
        "reasoning" | "additional_tools" | "item_reference" => None,
        // A message without a type is one too: the Responses API takes `{"role", "content"}`.
        "message" | "" => match text_of(item, "role") {
            "user" => Some(("user", content_blocks(item.get("content")))),
            "assistant" => Some(("assistant", content_blocks(item.get("content")))),
            _ => None,
        },
        "function_call" => {
            let name = match text_of(item, "namespace") {
                "" => text_of(item, "name").to_string(),
                namespace => format!("{namespace}.{}", text_of(item, "name")),
            };
            Some(("assistant", vec![json!({"type": "tool_use", "id": call_id, "name": name, "input": arguments(item)})]))
        }
        "custom_tool_call" => {
            let script = text_of(item, "input");
            let (name, input) = match web_run_commands(script).filter(|_| text_of(item, "name") == "exec") {
                Some(commands) => {
                    unwrapped.insert(call_id.to_string());
                    (WEB_RUN, commands)
                }
                None => (text_of(item, "name"), json!(script)),
            };
            Some(("assistant", vec![json!({"type": "tool_use", "id": call_id, "name": name, "input": input})]))
        }
        "function_call_output" | "custom_tool_call_output" => {
            let content = output_content(item.get("output"), unwrapped.contains(call_id));
            Some(("user", vec![json!({"type": "tool_result", "tool_use_id": call_id, "content": content})]))
        }
        other if other.ends_with("_output") => Some(("user", vec![json!({"type": other})])),
        other => Some(("assistant", vec![json!({"type": other})])),
    }
}

/// The first thing the user wrote in `items` that isn't tagged context (Codex's
/// `<environment_context>` and the like), cut as [`super::transcript::first_prompt`] cuts it.
pub(super) fn first_prompt(items: &[Value]) -> String {
    let users = items.iter().filter(|item| matches!(text_of(item, "type"), "message" | "") && text_of(item, "role") == "user");
    let messages: Vec<Value> = users.map(|item| json!({"role": "user", "content": content_blocks(item.get("content"))})).collect();
    super::transcript::first_prompt(&json!({"messages": messages}))
}

/// `items` (a Responses API request's `input`) as Messages API messages.
pub(super) fn messages(items: &[Value]) -> Vec<Value> {
    let mut out: Vec<(&'static str, Vec<Value>)> = Vec::new();
    let mut unwrapped = HashSet::new();
    for (role, blocks) in items.iter().filter_map(|item| block(item, &mut unwrapped)) {
        match out.last_mut() {
            Some((last, content)) if *last == role => content.extend(blocks),
            _ => out.push((role, blocks)),
        }
    }
    out.into_iter().map(|(role, content)| json!({"role": role, "content": content})).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roles_and_types(messages: &[Value]) -> Vec<(String, Vec<String>)> {
        let types = |m: &Value| m["content"].as_array().unwrap().iter().map(|b| b["type"].as_str().unwrap().to_string()).collect();
        messages.iter().map(|m| (m["role"].as_str().unwrap().to_string(), types(m))).collect()
    }

    #[test]
    fn neighbours_of_one_role_join_and_the_clients_own_items_are_left_out() {
        let input = json!([
            {"type": "additional_tools", "role": "developer", "tools": []},
            {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "You are Codex."}]},
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "<environment_context>x</environment_context>"}]},
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "what is new?"}]},
            {"type": "reasoning", "summary": [], "encrypted_content": "gAAA"},
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Looking."}]},
            {"type": "function_call", "call_id": "c1", "name": "run", "namespace": "web", "arguments": "{\"search_query\":[{\"q\":\"news\"}]}"},
            {"type": "function_call_output", "call_id": "c1", "output": [{"type": "input_text", "text": "a result"}]},
            {"type": "function_call", "call_id": "c2", "name": "shell", "arguments": "not json"},
            {"type": "function_call_output", "call_id": "c2", "output": "done"},
            {"type": "web_search_call", "action": {"type": "search"}},
            {"type": "computer_call_output", "output": {}},
            {"role": "user", "content": "thanks"},
        ]);
        let read = messages(&items(&input));
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            roles_and_types(&read),
            [
                ("user".to_string(), s(&["text", "text"])),
                ("assistant".to_string(), s(&["text", "tool_use"])),
                ("user".to_string(), s(&["tool_result"])),
                ("assistant".to_string(), s(&["tool_use"])),
                ("user".to_string(), s(&["tool_result"])),
                ("assistant".to_string(), s(&["web_search_call"])),
                ("user".to_string(), s(&["computer_call_output", "text"])),
            ]
        );
        assert_eq!(read[1]["content"][1], json!({"type": "tool_use", "id": "c1", "name": "web.run", "input": {"search_query": [{"q": "news"}]}}));
        assert_eq!(read[2]["content"][0], json!({"type": "tool_result", "tool_use_id": "c1", "content": "a result"}));
        assert_eq!(read[3]["content"][0]["input"], "not json");
        assert_eq!(read[4]["content"][0]["content"], "done");
        assert_eq!(messages(&items(&json!("just this"))), [json!({"role": "user", "content": [{"type": "text", "text": "just this"}]})]);
    }

    fn exec(call_id: &str, script: &str) -> Value {
        json!({"type": "custom_tool_call", "call_id": call_id, "name": "exec", "input": script})
    }

    fn ran(call_id: &str, output: &str) -> Value {
        json!({"type": "custom_tool_call_output", "call_id": call_id, "output": [
            {"type": "input_text", "text": "Script completed\nWall time 1.4 seconds\nOutput:\n"},
            {"type": "input_text", "text": output},
        ]})
    }

    #[test]
    fn a_script_that_only_searches_reads_as_the_search_and_what_it_returned() {
        let script = "const r = await tools.web__run({search_query:[{q:'site:x.org \"cargo fix\"'}],response_length:\"short\",}); text(r);\n";
        let read = messages(&[exec("c1", script), ran("c1", "Title (https://x.org/)\nresult text")]);
        assert_eq!(read[0]["content"][0], json!({"type": "tool_use", "id": "c1", "name": "web.run", "input": {"search_query": [{"q": "site:x.org \"cargo fix\""}], "response_length": "short"}}));
        assert_eq!(read[1]["content"][0], json!({"type": "tool_result", "tool_use_id": "c1", "content": "Title (https://x.org/)\nresult text"}));
    }

    #[test]
    fn any_other_script_stays_the_exec_call_it_is_with_its_whole_output() {
        let whole = "Script completed\nWall time 1.4 seconds\nOutput:\nout";
        for script in [
            "const a = await tools.web__run({open:[{ref_id:\"turn0search0\"}]}); const b = await tools.exec_command({cmd:\"ls\"}); text(a + b);",
            "const q = \"x\"; text(await tools.web__run({search_query:[{q}]}));",
            "text(await tools.web__run({search_query:[{q:`a ${1}`}]}));",
            "text(await tools.web__run(commands));",
            "text(1 + 1);",
        ] {
            let read = messages(&[exec("c1", script), ran("c1", "out")]);
            assert_eq!(read[0]["content"][0], json!({"type": "tool_use", "id": "c1", "name": "exec", "input": script}), "{script}");
            assert_eq!(read[1]["content"][0]["content"], whole, "{script}");
        }
        // Another tool named exec's input is no script of Codex's to read.
        let patch = json!({"type": "custom_tool_call", "call_id": "c2", "name": "apply_patch", "input": "tools.web__run({})"});
        assert_eq!(messages(&[patch])[0]["content"][0]["name"], "apply_patch");
    }

    #[test]
    fn a_literal_reads_as_the_json_it_stands_for() {
        let read = |text: &str| Literal::new(text).value();
        assert_eq!(read(r#"{a: 1, "b": [true, null, -2.5, 'it\'s', "\u00e9\x41\n"], c: {}, d: [],}"#), Some(json!({"a": 1, "b": [true, null, -2.5, "it's", "éA\n"], "c": {}, "d": []})));
        assert_eq!(read("`plain`"), Some(json!("plain")));
        assert_eq!(read(r#""\u{1F600}""#), Some(json!("😀")));
        for not_a_literal in ["{a: b}", "{a 1}", "[1 2]", "\"open", "`a ${b}`", "f()", "{a: 1", "\"\\ud83d\\ude00\"", ""] {
            assert_eq!(read(not_a_literal), None, "{not_a_literal}");
        }
    }

    /// `depth` arrays or objects, one inside another, around a number.
    fn nest(depth: usize, object: bool) -> String {
        let (open, close) = if object { ("{a:", "}") } else { ("[", "]") };
        format!("{}1{}", open.repeat(depth), close.repeat(depth))
    }

    /// The depths here are a few hundred frames at most, so a limit that stopped holding fails
    /// these assertions and can't run the test's own stack out.
    #[test]
    fn a_literal_nested_deeper_than_any_real_call_is_no_literal() {
        let read = |text: &str| Literal::new(text).value();
        for object in [false, true] {
            assert!(read(&nest(MAX_DEPTH, object)).is_some(), "the limit itself is read");
            for depth in [MAX_DEPTH + 1, MAX_DEPTH * 2, MAX_DEPTH * 8] {
                assert_eq!(read(&nest(depth, object)), None, "{depth} deep");
            }
        }
        // Depth is how far inside, never how many: a long flat list is as deep as a short one.
        let flat = format!("[{}]", "[1],{a:[2]},".repeat(MAX_DEPTH * 8));
        assert_eq!(read(&flat).unwrap().as_array().unwrap().len(), MAX_DEPTH * 16);
        // Left unclosed, as a script made to exhaust the stack would be, it is no literal either.
        assert_eq!(read(&"[".repeat(MAX_DEPTH * 8)), None);
        assert_eq!(read(&"{a:".repeat(MAX_DEPTH * 8)), None);
    }

    #[test]
    fn a_script_nested_too_deep_stays_the_exec_call_it_is() {
        let script = |depth| format!("text(await tools.web__run({}));", nest(depth, false));
        let real = "text(await tools.web__run({search_query:[{q:'x',domains:['a.org']}]}));";
        assert_eq!(messages(&[exec("c1", real)])[0]["content"][0]["name"], "web.run");
        assert_eq!(messages(&[exec("c1", &script(MAX_DEPTH))])[0]["content"][0]["name"], "web.run");
        let deep = script(MAX_DEPTH * 8);
        assert_eq!(messages(&[exec("c1", &deep)])[0]["content"][0], json!({"type": "tool_use", "id": "c1", "name": "exec", "input": deep}));
    }

    #[test]
    fn an_output_with_a_part_that_isnt_text_keeps_its_parts() {
        let output = json!({"type": "function_call_output", "call_id": "c1", "output": [{"type": "input_text", "text": "see"}, {"type": "input_image", "image_url": "data:"}]});
        assert_eq!(messages(&[output])[0]["content"][0]["content"], json!([{"type": "text", "text": "see"}, {"type": "input_image"}]));
    }
}
