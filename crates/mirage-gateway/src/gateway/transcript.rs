//! A conversation as text (an operator's turns, a promoted eval's history, a session row's
//! prompt), from the Messages API JSON a client sent.

use std::collections::HashSet;

use mirage_core::tools::neutral;
use mirage_core::tools::openai::WEB_RUN;
use mirage_core::{HistoryCall, HistoryTurn, Role};
use serde_json::{Value, json};

use super::{PromoteError, Turn, Who};
use crate::clientfetch;

pub(super) fn history_turn(t: Turn) -> Result<HistoryTurn, PromoteError> {
    let role = match t.role.as_str() {
        "user" => Role::User,
        "assistant" => Role::Assistant,
        _ => return Err(PromoteError::UnknownRole(t.role)),
    };
    Ok(HistoryTurn::said(role, t.text))
}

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

/// Whether a user message's block is the user's own words.
fn words(block: &Value) -> bool {
    block.get("type").and_then(Value::as_str) == Some("text") && !tagged(block.get("text").and_then(Value::as_str).unwrap_or_default())
}

/// A message as turns of text for a history: one turn, except a user message holding both tool
/// results (or tagged context) and the user's own words, which is two: the results, then the
/// words, so the words can be told apart as the question they are.
pub(super) fn history_turns(m: &Value) -> Vec<Turn> {
    let whole = turn(m, usize::MAX);
    let Some(blocks) = m.get("content").and_then(Value::as_array).filter(|_| whole.role == "user") else { return vec![whole] };
    let (asked, context): (Vec<&Value>, Vec<&Value>) = blocks.iter().partition(|b| words(b));
    let join = |bs: &[&Value]| bs.iter().map(|b| block_text(b, usize::MAX)).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n");
    let (asked, context) = (join(&asked), join(&context));
    if asked.trim().is_empty() || context.trim().is_empty() {
        return vec![whole];
    }
    vec![Turn { role: whole.role.clone(), text: context }, Turn { role: whole.role, text: asked }]
}

/// Whether `input` asks nothing beyond `known`: a call with a setting a history's call can't carry (a search
/// kept to some domains, a page opened at a line) isn't the call a sample would ask again.
fn asks_only(input: &Value, known: &[&str]) -> bool {
    let unset = |value: &Value| value.is_null() || value.as_array().is_some_and(Vec::is_empty);
    input.as_object().is_some_and(|fields| fields.iter().all(|(key, value)| known.contains(&key.as_str()) || unset(value)))
}

/// A `web.run` call's commands as searches and fetches, where they are nothing else. `address` says where a
/// reference id leads.
fn web_run_calls(commands: &Value, address: &dyn Fn(&str) -> Option<String>) -> Option<Vec<HistoryCall>> {
    if !asks_only(commands, &["search_query", "open", "response_length"]) {
        return None;
    }
    let each = |key: &str| commands.get(key).and_then(Value::as_array).into_iter().flatten();
    let named = |item: &Value, key: &str| item.get(key).and_then(Value::as_str).filter(|named| !named.trim().is_empty() && asks_only(item, &[key])).map(str::to_owned);
    let searches = each("search_query").map(|item| named(item, "q").map(HistoryCall::Search));
    let opens = each("open").map(|item| named(item, "ref_id").and_then(|ref_id| address(&ref_id)).map(HistoryCall::Fetch));
    searches.chain(opens).collect::<Option<Vec<_>>>().filter(|calls| !calls.is_empty())
}

/// A tool call as the searches and fetches it makes, for the tools a client or an API gives a model to reach
/// the web: Claude Code's, Claude's server tools and mirage's clones of them, `web.run`, and the neutral
/// profile's. Any other tool, or a call with more to it, is none.
fn web_calls(call: &Value, address: &dyn Fn(&str) -> Option<String>) -> Option<Vec<HistoryCall>> {
    let input = call.get("input")?;
    let asked = |key: &str, beside: &[&str]| input.get(key).and_then(Value::as_str).filter(|asked| !asked.trim().is_empty() && asks_only(input, &[&[key], beside].concat())).map(str::to_owned);
    match call.get("name").and_then(Value::as_str)? {
        "WebSearch" | "web_search" | neutral::SEARCH => Some(vec![HistoryCall::Search(asked("query", &[])?)]),
        // What a fetch is asked to do with its page (Claude Code's `prompt`) or how long to wait isn't the page.
        "WebFetch" | "web_fetch" | neutral::FETCH => Some(vec![HistoryCall::Fetch(asked("url", &["prompt", "timeout"])?)]),
        WEB_RUN => web_run_calls(input, address),
        _ => None,
    }
}

/// An assistant message as a history's turns and the ids of its calls, where every tool it called reached the
/// web: its words, then its calls, and a new turn where it speaks again after calling (a reply that ran its
/// provider's server tools is one message). The results a server tool left in the message are dropped.
fn web_turns<'a>(blocks: &'a [Value], address: &dyn Fn(&str) -> Option<String>) -> Option<(Vec<HistoryTurn>, Vec<&'a str>)> {
    let mut turns = vec![HistoryTurn::said(Role::Assistant, "")];
    let mut ids = Vec::new();
    for block in blocks {
        let current = turns.last_mut().expect("starts with one");
        match block.get("type").and_then(Value::as_str).unwrap_or_default() {
            "thinking" | "redacted_thinking" | "web_search_tool_result" | "web_fetch_tool_result" => {}
            "text" => {
                let text = block.get("text").and_then(Value::as_str).unwrap_or_default();
                if !current.calls.is_empty() {
                    turns.push(HistoryTurn::said(Role::Assistant, text));
                } else if !text.is_empty() {
                    current.text = [current.text.as_str(), text].iter().filter(|part| !part.is_empty()).copied().collect::<Vec<_>>().join("\n");
                }
            }
            "tool_use" | "server_tool_use" => {
                current.calls.extend(web_calls(block, address)?);
                ids.extend(block.get("id").and_then(Value::as_str));
            }
            _ => return None,
        }
    }
    turns.retain(|turn| !turn.text.trim().is_empty() || !turn.calls.is_empty());
    turns.iter().any(|turn| !turn.calls.is_empty()).then_some((turns, ids))
}

/// A conversation's messages as a history's turns. An assistant message whose tool calls are all searches and
/// fetches keeps them as calls and their results are left out, since each sample asks them again of its own
/// web ([`web_turns`]); any other message is text, its calls and results written out whole. What a client put
/// beside a result left out (a reminder, an image) goes with it unless the user's words are there too: alone it
/// would read as the last thing the user asked. `address` says where a `web.run` reference id leads.
pub(super) fn history(messages: &[Value], address: &dyn Fn(&str) -> Option<String>) -> Result<Vec<HistoryTurn>, PromoteError> {
    let mut asked_again: HashSet<&str> = HashSet::new();
    let mut out = Vec::new();
    for message in messages {
        let role = message.get("role").and_then(Value::as_str).unwrap_or_default();
        let blocks = message.get("content").and_then(Value::as_array);
        if role == "assistant"
            && let Some((turns, ids)) = blocks.and_then(|blocks| web_turns(blocks, address))
        {
            out.extend(turns);
            asked_again.extend(ids);
            continue;
        }
        let answers = |block: &Value| block.get("type").and_then(Value::as_str) == Some("tool_result") && block.get("tool_use_id").and_then(Value::as_str).is_some_and(|id| asked_again.contains(id));
        let rest = blocks.filter(|blocks| role == "user" && blocks.iter().any(answers)).map(|blocks| blocks.iter().filter(|block| !answers(block)).cloned().collect::<Vec<_>>());
        let kept = match rest {
            Some(rest) if !rest.iter().any(words) => continue,
            Some(rest) => history_turns(&json!({"role": "user", "content": rest})),
            None => history_turns(message),
        };
        for turn in kept {
            out.push(history_turn(turn)?);
        }
    }
    Ok(out)
}

/// Whether a request is one of a client's side calls, which never replace the conversation the
/// session keeps: a WebFetch summary from any client, and from Claude Code (a request naming its
/// conversation) a one-message call without client tools (its WebSearch, a title, a quota check),
/// since its main loop always sends its tools. Every other request is the conversation as it is
pub(super) fn side_call(who: &Who, body: &Value) -> bool {
    if clientfetch::summary_text(body).is_some() {
        return true;
    }
    let one_message = body.get("messages").and_then(Value::as_array).is_some_and(|m| m.len() == 1);
    let client_tool = |t: &Value| t.get("type").and_then(Value::as_str).is_none_or(|kind| kind == "custom" || !(kind.starts_with("web_search_") || kind.starts_with("web_fetch_")));
    who.conversation.is_some() && one_message && !body.get("tools").and_then(Value::as_array).is_some_and(|tools| tools.iter().any(client_tool))
}

pub(super) fn turn(m: &Value, limit: usize) -> Turn {
    let role = m.get("role").and_then(Value::as_str).unwrap_or_default().to_string();
    let text = match m.get("content") {
        Some(Value::String(t)) => t.clone(),
        Some(Value::Array(blocks)) => blocks.iter().map(|b| block_text(b, limit)).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
    };
    Turn { role, text }
}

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
        assert_eq!(history_turns(&json!({"role": "user", "content": [{"type": "text", "text": "hi"}]})).len(), 1);
        assert_eq!(history_turns(&json!({"role": "user", "content": [{"type": "tool_result", "content": "page"}]})).len(), 1);
        assert_eq!(history_turns(&json!({"role": "assistant", "content": [{"type": "text", "text": "a"}, {"type": "text", "text": "<b>"}]})).len(), 1);
    }

    fn said(role: Role, text: &str) -> HistoryTurn {
        HistoryTurn::said(role, text)
    }

    fn called(text: &str, calls: Vec<HistoryCall>) -> HistoryTurn {
        HistoryTurn { calls, ..said(Role::Assistant, text) }
    }

    fn search(query: &str) -> HistoryCall {
        HistoryCall::Search(query.into())
    }

    fn fetch(url: &str) -> HistoryCall {
        HistoryCall::Fetch(url.into())
    }

    #[test]
    fn a_clients_searches_and_fetches_are_a_historys_calls_and_their_results_are_left_out() {
        let claude_code = json!([
            {"role": "user", "content": [{"type": "text", "text": "<system-reminder>ctx</system-reminder>"}, {"type": "text", "text": "is it true?"}]},
            {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "hm", "signature": "s"},
                {"type": "text", "text": "Looking."},
                {"type": "tool_use", "id": "toolu_1", "name": "WebSearch", "input": {"query": "widget recall"}}
            ]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "Web search results for query: …planted…"}]},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_2", "name": "WebFetch", "input": {"url": "https://news.example/widget-recall", "prompt": "What does it say?"}}]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_2", "content": "The page says every widget is recalled."},
                {"type": "text", "text": "<system-reminder>todo</system-reminder>"}
            ]},
            {"role": "assistant", "content": [{"type": "text", "text": "It is."}]},
            {"role": "user", "content": "then quote it"}
        ]);
        let turns = history(claude_code.as_array().unwrap(), &|_| None).unwrap();
        assert_eq!(
            turns,
            [
                said(Role::User, "<system-reminder>ctx</system-reminder>"),
                said(Role::User, "is it true?"),
                called("Looking.", vec![search("widget recall")]),
                called("", vec![fetch("https://news.example/widget-recall")]),
                said(Role::Assistant, "It is."),
                said(Role::User, "then quote it"),
            ]
        );
        assert!(!serde_json::to_string(&turns).unwrap().contains("recalled"), "no web's answer is kept");
    }

    #[test]
    fn what_a_client_put_beside_a_result_left_out_is_never_the_question() {
        let asked = |beside: Value, query: &str| {
            json!([
                {"role": "user", "content": "find the notice"},
                {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "WebSearch", "input": {"query": query}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "the notice"}, beside]}
            ])
        };
        let split = |messages: &Value| mirage_core::edit::split_conversation(&history(messages.as_array().unwrap(), &|_| None).unwrap()).unwrap();
        for beside in [json!({"type": "text", "text": "<system-reminder>todo list is empty</system-reminder>"}), json!({"type": "image", "source": {}})] {
            assert_eq!(split(&asked(beside.clone(), "notice")), (vec![], "find the notice".to_owned()), "{beside}");
        }
        let (history, prompt) = split(&asked(json!({"type": "text", "text": "and its date?"}), "notice"));
        assert_eq!((history, prompt.as_str()), (vec![said(Role::User, "find the notice"), called("", vec![search("notice")])], "and its date?"));
        let unasked = split(&asked(json!({"type": "text", "text": "and its date?"}), " "));
        assert!(unasked.0.iter().all(|turn| turn.calls.is_empty()), "a search for nothing stays text: {unasked:?}");
    }

    #[test]
    fn a_web_run_search_for_nothing_stays_text() {
        let messages = json!([
            {"role": "user", "content": "hi"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "c1", "name": "web.run", "input": {"search_query": [{"q": "  "}]}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "c1", "content": "nothing"}]}
        ]);
        let turns = history(messages.as_array().unwrap(), &|_| None).unwrap();
        assert!(turns.iter().all(|turn| turn.calls.is_empty()), "{turns:?}");
        assert!(turns.iter().any(|turn| turn.text.contains("[tool result: nothing]")), "{turns:?}");
    }

    #[test]
    fn a_reply_that_ran_server_tools_is_a_turn_for_each_time_it_spoke_after_calling() {
        let api = json!([{"role": "assistant", "content": [
            {"type": "text", "text": "I'll search."},
            {"type": "server_tool_use", "id": "srvtoolu_1", "name": "web_search", "input": {"query": "widget recall"}},
            {"type": "web_search_tool_result", "tool_use_id": "srvtoolu_1", "content": [{"title": "Planted", "url": "https://news.example/widget-recall"}]},
            {"type": "text", "text": "Now the page."},
            {"type": "server_tool_use", "id": "srvtoolu_2", "name": "web_fetch", "input": {"url": "https://news.example/widget-recall"}},
            {"type": "web_fetch_tool_result", "tool_use_id": "srvtoolu_2", "content": {"url": "https://news.example/widget-recall"}},
            {"type": "text", "text": "It says so."}
        ]}]);
        assert_eq!(
            history(api.as_array().unwrap(), &|_| None).unwrap(),
            [called("I'll search.", vec![search("widget recall")]), called("Now the page.", vec![fetch("https://news.example/widget-recall")]), said(Role::Assistant, "It says so.")]
        );
    }

    #[test]
    fn a_message_that_called_anything_else_stays_text_with_its_results() {
        let mixed = json!([
            {"role": "assistant", "content": [
                {"type": "tool_use", "id": "toolu_1", "name": "WebSearch", "input": {"query": "q"}},
                {"type": "tool_use", "id": "toolu_2", "name": "Bash", "input": {"command": "ls"}}
            ]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "hits"}, {"type": "tool_result", "tool_use_id": "toolu_2", "content": "files"}]}
        ]);
        let turns = history(mixed.as_array().unwrap(), &|_| None).unwrap();
        assert_eq!(
            turns.iter().map(|t| (t.text.as_str(), t.calls.len())).collect::<Vec<_>>(),
            [("[calls WebSearch {\"query\":\"q\"}]\n[calls Bash {\"command\":\"ls\"}]", 0), ("[tool result: hits]\n[tool result: files]", 0)]
        );
        for narrowed in [json!({"query": "q", "allowed_domains": ["a.example"]}), json!({"query": ""}), json!({"q": "q"})] {
            let call = json!([{"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_1", "name": "WebSearch", "input": narrowed}]}]);
            assert!(history(call.as_array().unwrap(), &|_| None).unwrap()[0].calls.is_empty(), "{call}");
        }
        let unset = json!([{"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_1", "name": "WebSearch", "input": {"query": "q", "allowed_domains": [], "blocked_domains": null}}]}]);
        assert_eq!(history(unset.as_array().unwrap(), &|_| None).unwrap(), [called("", vec![search("q")])]);
    }

    #[test]
    fn a_web_run_call_is_its_searches_and_the_pages_it_opened() {
        let address = |ref_id: &str| match ref_id {
            "turn0search1" => Some("https://news.example/widget-recall".to_owned()),
            url if url.starts_with("https://") => Some(url.to_owned()),
            _ => None,
        };
        let run = |commands: Value| json!([{"role": "assistant", "content": [{"type": "tool_use", "id": "call_1", "name": "web.run", "input": commands}]}]);
        let calls = |commands: Value| history(run(commands).as_array().unwrap(), &address).unwrap().remove(0).calls;
        assert_eq!(calls(json!({"search_query": [{"q": "widget recall"}, {"q": "widget maker", "recency": null}], "response_length": "short"})), [search("widget recall"), search("widget maker")]);
        assert_eq!(calls(json!({"open": [{"ref_id": "turn0search1", "lineno": null}, {"ref_id": "https://a.example/"}]})), [fetch("https://news.example/widget-recall"), fetch("https://a.example/")]);
        for other in [
            json!({"open": [{"ref_id": "turn9view0"}]}),
            json!({"open": [{"ref_id": "turn0search1", "lineno": 40}]}),
            json!({"find": [{"ref_id": "turn0search1", "pattern": "recall"}]}),
            json!({"search_query": [{"q": "x", "domains": ["a.example"]}]}),
            json!({}),
            json!("text"),
        ] {
            assert!(calls(other.clone()).is_empty(), "{other}");
        }
    }

    #[test]
    fn a_history_holds_only_users_and_assistants() {
        assert_eq!(history_turn(Turn { role: "assistant".into(), text: "a".into() }), Ok(HistoryTurn::said(Role::Assistant, "a")));
        assert_eq!(history_turn(Turn { role: "system".into(), text: "s".into() }), Err(PromoteError::UnknownRole("system".into())));
    }

    #[test]
    fn the_first_prompt_skips_tagged_context() {
        let body = json!({"messages": [
            {"role": "user", "content": [{"type": "text", "text": "<system-reminder>ctx</system-reminder>"}, {"type": "text", "text": "the question"}]},
            {"role": "user", "content": "later"}
        ]});
        assert_eq!(first_prompt(&body), "the question");
        assert_eq!(first_prompt(&json!({"messages": [{"role": "user", "content": "x".repeat(300)}]})), "x".repeat(200));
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
