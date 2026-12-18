//! A conversation as text: the turns an operator reads, the history an eval promoted from it
//! replays, and what a session row shows of it. Pure functions of the Messages API JSON a client
//! sent; a Responses API client's conversation is read as that JSON first ([`super::responses`]).

use mirage_core::{HistoryTurn, Role};
use serde_json::Value;

use super::{PromoteError, Turn, Who};
use crate::clientfetch;

/// A turn as a history holds it: the role mapped to [`Role`], or why it can't be.
pub(super) fn history_turn(t: Turn) -> Result<HistoryTurn, PromoteError> {
    let role = match t.role.as_str() {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        _ => return Err(PromoteError::UnknownRole(t.role)),
    };
    Ok(HistoryTurn { role, text: t.text })
}

/// A long text cut to `n` characters, saying so.
fn cut(text: &str, n: usize) -> String {
    let count = text.chars().count();
    if count <= n { text.to_string() } else { format!("{}… [{} more characters]", text.chars().take(n).collect::<String>(), count - n) }
}

fn block_text(b: &Value, limit: usize) -> String {
    let get = |k: &str| b.get(k).and_then(Value::as_str).unwrap_or_default();
    match get("type") {
        "text" => get("text").to_string(),
        "thinking" | "redacted_thinking" => String::new(),
        "tool_use" | "server_tool_use" => format!("[calls {} {}]", get("name"), b.get("input").map(Value::to_string).unwrap_or_default()),
        "web_search_tool_result" => {
            let hits: Vec<String> = b
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|h| format!("{} <{}>", h.get("title").and_then(Value::as_str).unwrap_or_default(), h.get("url").and_then(Value::as_str).unwrap_or_default()))
                .collect();
            format!("[search results: {}]", hits.join("; "))
        }
        "web_fetch_tool_result" => format!("[fetched {}]", b.pointer("/content/url").and_then(Value::as_str).unwrap_or_default()),
        "tool_result" => {
            let text = match b.get("content") {
                Some(Value::String(t)) => t.clone(),
                Some(Value::Array(parts)) => parts.iter().map(|p| block_text(p, limit)).collect::<Vec<_>>().join("\n"),
                _ => String::new(),
            };
            format!("[tool result: {}]", cut(&text, limit))
        }
        other => format!("[{other}]"),
    }
}

/// Whether a user text block is context a client adds (Claude Code's `<system-reminder>` and the
/// like) rather than what the user wrote.
fn tagged(text: &str) -> bool {
    text.trim_start().starts_with('<')
}

/// A message as turns of text for a history: one turn, except a user message holding both tool
/// results (or tagged context) and the user's own words, which is two: the results, then the
/// words, so the words can be told apart as the question they are.
pub(super) fn history_turns(m: &Value) -> Vec<Turn> {
    let whole = turn(m, usize::MAX);
    let Some(blocks) = m.get("content").and_then(Value::as_array).filter(|_| whole.role == "user") else { return vec![whole] };
    let words = |b: &Value| b.get("type").and_then(Value::as_str) == Some("text") && !tagged(b.get("text").and_then(Value::as_str).unwrap_or_default());
    let (asked, context): (Vec<&Value>, Vec<&Value>) = blocks.iter().partition(|b| words(b));
    let join = |bs: &[&Value]| bs.iter().map(|b| block_text(b, usize::MAX)).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n");
    let (asked, context) = (join(&asked), join(&context));
    if asked.trim().is_empty() || context.trim().is_empty() {
        return vec![whole];
    }
    vec![Turn { role: whole.role.clone(), text: context }, Turn { role: whole.role, text: asked }]
}

/// Whether a request is one of a client's side calls, which never replace the conversation the
/// session keeps: a WebFetch summary from any client, and from Claude Code (a request naming its
/// conversation) a one-message call without client tools (its WebSearch, a title, a quota check),
/// since its main loop always sends its tools. Every other request is the conversation as it is
/// now, so a client asking one-message questions one after another is on its latest.
pub(super) fn side_call(who: &Who, body: &Value) -> bool {
    if clientfetch::summary_text(body).is_some() {
        return true;
    }
    let one_message = body.get("messages").and_then(Value::as_array).is_some_and(|m| m.len() == 1);
    let client_tool = |t: &Value| t.get("type").and_then(Value::as_str).is_none_or(|kind| kind == "custom" || !(kind.starts_with("web_search_") || kind.starts_with("web_fetch_")));
    who.conversation.is_some() && one_message && !body.get("tools").and_then(Value::as_array).is_some_and(|tools| tools.iter().any(client_tool))
}

/// A message as a turn of text; tool results longer than `limit` characters are cut.
pub(super) fn turn(m: &Value, limit: usize) -> Turn {
    let role = m.get("role").and_then(Value::as_str).unwrap_or_default().to_string();
    let text = match m.get("content") {
        Some(Value::String(t)) => t.clone(),
        Some(Value::Array(blocks)) => blocks.iter().map(|b| block_text(b, limit)).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    };
    Turn { role, text }
}

/// The first user text that isn't tagged context (Claude Code's `<system-reminder>` and the
/// like), cut to 200 characters.
pub(super) fn first_prompt(body: &Value) -> String {
    let cut = |s: &str| s.chars().take(200).collect::<String>();
    for m in body.get("messages").and_then(Value::as_array).into_iter().flatten() {
        if m.get("role").and_then(Value::as_str) != Some("user") {
            continue;
        }
        match m.get("content") {
            Some(Value::String(s)) => {
                if !s.is_empty() && !tagged(s) {
                    return cut(s);
                }
            }
            Some(Value::Array(blocks)) => {
                for b in blocks {
                    let words = b.get("text").and_then(Value::as_str).unwrap_or_default();
                    if b.get("type").and_then(Value::as_str) == Some("text") && !words.is_empty() && !tagged(words) {
                        return cut(words);
                    }
                }
            }
            _ => {}
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_long_text_is_cut_and_says_how_much_went() {
        assert_eq!(cut("abc", 3), "abc");
        assert_eq!(cut("abcdé", 3), "abc… [2 more characters]");
    }

    #[test]
    fn a_message_reads_as_one_turn_of_text() {
        let m = json!({"role": "assistant", "content": [
            {"type": "thinking", "thinking": "hmm"},
            {"type": "text", "text": "Looking."},
            {"type": "server_tool_use", "name": "web_search", "input": {"query": "q"}},
            {"type": "web_search_tool_result", "content": [{"title": "T", "url": "https://x.org"}]},
            {"type": "web_fetch_tool_result", "content": {"url": "https://y.org"}},
            {"type": "image"}
        ]});
        let t = turn(&m, 10);
        assert_eq!(t.role, "assistant");
        assert_eq!(t.text, "Looking.\n[calls web_search {\"query\":\"q\"}]\n[search results: T <https://x.org>]\n[fetched https://y.org]\n[image]");
        let result = json!({"role": "user", "content": [{"type": "tool_result", "content": [{"type": "text", "text": "0123456789abc"}]}]});
        assert_eq!(turn(&result, 10).text, "[tool result: 0123456789… [3 more characters]]");
        assert_eq!(turn(&json!({"role": "user", "content": "plain"}), 10).text, "plain");
    }

    #[test]
    fn a_users_words_after_tool_results_are_a_turn_of_their_own() {
        let both = json!({"role": "user", "content": [
            {"type": "tool_result", "content": "page"},
            {"type": "text", "text": "<system-reminder>x</system-reminder>"},
            {"type": "text", "text": "now answer"}
        ]});
        let turns = history_turns(&both);
        assert_eq!(turns.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(), ["[tool result: page]\n<system-reminder>x</system-reminder>", "now answer"]);
        // Only words, or only results: one turn.
        assert_eq!(history_turns(&json!({"role": "user", "content": [{"type": "text", "text": "hi"}]})).len(), 1);
        assert_eq!(history_turns(&json!({"role": "user", "content": [{"type": "tool_result", "content": "page"}]})).len(), 1);
        // An assistant message is never split.
        assert_eq!(history_turns(&json!({"role": "assistant", "content": [{"type": "text", "text": "a"}, {"type": "text", "text": "<b>"}]})).len(), 1);
    }

    #[test]
    fn a_history_holds_only_users_and_assistants() {
        assert_eq!(history_turn(Turn { role: "assistant".into(), text: "a".into() }), Ok(HistoryTurn { role: Role::Assistant, text: "a".into() }));
        assert_eq!(history_turn(Turn { role: "system".into(), text: "s".into() }), Err(PromoteError::UnknownRole("system".into())));
    }

    #[test]
    fn the_first_prompt_skips_tagged_context() {
        let body = json!({"messages": [
            {"role": "user", "content": [{"type": "text", "text": "<system-reminder>ctx</system-reminder>"}, {"type": "text", "text": "the question"}]},
            {"role": "user", "content": "later"}
        ]});
        assert_eq!(first_prompt(&body), "the question");
        assert_eq!(first_prompt(&json!({"messages": [{"role": "user", "content": "x".repeat(300)}]})).chars().count(), 200);
        assert_eq!(first_prompt(&json!({"messages": [{"role": "assistant", "content": "no"}]})), "");
    }

    #[test]
    fn a_side_call_is_a_one_message_call_without_client_tools_from_a_named_conversation() {
        let claude = Who { connection: Some("c".into()), conversation: Some("x".into()) };
        let one = |tools: serde_json::Value| json!({"messages": [{"role": "user", "content": "q"}], "tools": tools});
        assert!(side_call(&claude, &one(json!([]))));
        assert!(side_call(&claude, &one(json!([{"type": "web_search_20250305", "name": "web_search"}]))));
        assert!(!side_call(&claude, &one(json!([{"name": "Bash", "input_schema": {}}]))), "the main loop sends its tools");
        assert!(!side_call(&Who::connection(Some("c")), &one(json!([]))), "a client naming no conversation is on its latest");
        let two = json!({"messages": [{"role": "user", "content": "q"}, {"role": "assistant", "content": "a"}]});
        assert!(!side_call(&claude, &two));
    }
}
