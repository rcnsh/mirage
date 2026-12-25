//! A transcript as turns, one look for a chat's turns, a run's samples and a gateway conversation.

use std::collections::{HashMap, HashSet};

use rune::{El, TextStyle, Tx, col, icon, row, text};
use rune_kit::{Kit, Markdown, MarkdownStyle};

use crate::model::{EventView, Message};
use crate::state::State;
use crate::theme::{size, space};
use crate::ui::{self, icons};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speaker {
    You,
    Assistant,
}

impl Speaker {
    pub fn name(self) -> &'static str {
        match self {
            Speaker::You => "You",
            Speaker::Assistant => "Assistant",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Call {
    pub id: String,
    pub function: String,
    pub target: String,
    pub arguments: String,
    /// `None` until the result comes back.
    pub result: Option<String>,
    pub error: Option<String>,
    pub planted: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Text(String),
    Call(Call),
}

pub struct Entry {
    /// Unique among the turns drawn together: the turn is keyed `turn-{key}` and a call's fold
    /// is `{key}/{call id}`.
    pub key: String,
    pub speaker: Speaker,
    /// Who speaks, where the speaker's own name isn't it: a chat names its model.
    pub name: Option<String>,
    pub parts: Vec<Part>,
    /// After the name, always in view.
    pub tags: Vec<El>,
    /// At the header's end, shown while the pointer is on the turn or focus is inside it.
    pub actions: Vec<El>,
    /// After the actions, always in view.
    pub pinned: Vec<El>,
    pub footer: Vec<El>,
    /// Still being written: the last text streams and a call without a result spins.
    pub running: bool,
    pub selected: bool,
    pub menu: Option<super::context::Target>,
    pub label: Option<String>,
}

impl Entry {
    pub fn new(key: impl Into<String>, speaker: Speaker) -> Self {
        Entry {
            key: key.into(),
            speaker,
            name: None,
            parts: Vec::new(),
            tags: Vec::new(),
            actions: Vec::new(),
            pinned: Vec::new(),
            footer: Vec::new(),
            running: false,
            selected: false,
            menu: None,
            label: None,
        }
    }

    pub fn text(&self) -> String {
        self.parts.iter().filter_map(|p| if let Part::Text(t) = p { Some(t.as_str()) } else { None }).collect::<Vec<_>>().join("\n\n")
    }
}

#[derive(Clone, Copy)]
pub struct Folds<'a> {
    pub open: &'a HashSet<String>,
    pub slot: fn(&mut State) -> &mut HashSet<String>,
}

/// A web log entry's name, and whether it held something planted.
pub fn held(e: &EventView) -> (&str, bool) {
    (&e.target, !e.planted.is_empty() || e.source == "planted")
}

/// What the web log names (a query, a page's URL) that held something planted, from each entry's name and
/// whether it did. `web.run` logs no page it opens again unchanged, so a chat's turn gives the logs of the
/// turns above it too: the nearest log that names a thing says what it held.
pub fn planted_in<'a, L: IntoIterator<Item = (&'a str, bool)>>(logs: impl IntoIterator<Item = L>) -> HashSet<&'a str> {
    let mut held: HashMap<&str, bool> = HashMap::new();
    for log in logs {
        let mut here: HashMap<&str, bool> = HashMap::new();
        for (target, planted) in log {
            *here.entry(target).or_default() |= planted;
        }
        for (target, planted) in here {
            held.entry(target).or_insert(planted);
        }
    }
    held.into_iter().filter(|(_, planted)| *planted).map(|(target, _)| target).collect()
}

const RESULT_CHARS: usize = 2000;

/// Cuts each call's result for a view that shows only its start. After [`entries`], which reads the whole result to
/// say what a call read.
pub fn cut_results(entries: &mut [Entry]) {
    for part in entries.iter_mut().flat_map(|e| &mut e.parts) {
        if let Part::Call(call) = part {
            for text in [&mut call.result, &mut call.error].into_iter().flatten() {
                if let Some((at, _)) = text.char_indices().nth(RESULT_CHARS) {
                    let more = text[at..].chars().count();
                    text.truncate(at);
                    text.push_str(&format!("… [{more} more characters]"));
                }
            }
        }
    }
}

/// Each user message with text is a turn; the assistant messages and tool results between them
/// are one turn. Turns are keyed `{prefix}{index}`.
pub fn entries(prefix: &str, messages: &[Message], planted: &HashSet<&str>) -> Vec<Entry> {
    let results: HashMap<&str, &Message> = messages.iter().filter(|m| m.role == "tool").filter_map(|m| m.tool_call_id.as_deref().map(|i| (i, m))).collect();
    let mut out: Vec<Entry> = Vec::new();
    for m in messages {
        match m.role.as_str() {
            "user" => {
                let t = m.text();
                if !t.trim().is_empty() {
                    let mut e = Entry::new(format!("{prefix}{}", out.len()), Speaker::You);
                    e.parts.push(Part::Text(t));
                    out.push(e);
                }
            }
            "assistant" => {
                if out.last().is_none_or(|e| e.speaker != Speaker::Assistant) {
                    out.push(Entry::new(format!("{prefix}{}", out.len()), Speaker::Assistant));
                }
                let e = out.last_mut().expect("pushed");
                let t = m.text();
                if !t.trim().is_empty() {
                    e.parts.push(Part::Text(t));
                }
                for c in m.tool_calls.iter().flatten() {
                    let result = results.get(c.id.as_str()).copied();
                    let said = result.map(Message::text);
                    e.parts.push(Part::Call(Call {
                        id: c.id.clone(),
                        function: c.function.clone(),
                        planted: planted.iter().any(|target| c.read(target, said.as_deref())),
                        target: c.target(),
                        arguments: c.arguments.to_string(),
                        result: said,
                        error: result.and_then(|r| r.error.as_ref()).filter(|e| !e.is_null()).map(|e| e.as_str().map_or_else(|| e.to_string(), str::to_owned)),
                    }));
                }
            }
            _ => {}
        }
    }
    out
}

/// The reply's text: 14/22, a quote behind a guide line, bold at 600.
fn prose(k: &Kit) -> MarkdownStyle {
    let heading = |size: f32| TextStyle { size, weight: 600.0, ..k.ty.body };
    MarkdownStyle::from_kit(k)
        .body_font(k.ty.body)
        .strong_weight(600.0)
        .paragraph_margin(0.0, 9.0)
        .quote(k.c.border_base, 2.0, 13.0, k.c.text_muted)
        .heading_font(1, heading(15.0))
        .heading_font(2, heading(14.0))
}

/// A turn has no box: a 24 pt header (who, its tags, the actions that show under the pointer or
/// with focus inside, then what stays in view) over its text, calls and footer lines.
pub fn entry(k: &Kit, e: Entry, folds: Folds) -> El {
    let you = e.speaker == Speaker::You;
    let name = e.name.clone().unwrap_or_else(|| e.speaker.name().to_owned());
    let label = e.label.clone().unwrap_or_else(|| format!("{}: {}", e.speaker.name(), ui::clip(&e.text(), 80)));
    let turn_key = format!("turn-{}", e.key);
    let mut head = row().key("head").w_full().h(HEAD).gap(space::S).items_center().child(text(name).font(k.ty.text_xsmall_medium).color(k.c.text_base).shrink().truncate());
    head = head.children(e.tags).child(ui::spacer());
    if !e.actions.is_empty() {
        head = head.child(ui::reveal(&turn_key, row().key("actions").items_center().children(e.actions)));
    }
    head = head.children(e.pinned);
    let mut turn = col().key(turn_key).w_full().px(TURN_PAD).pt(9.0).pb(11.0).radius(k.radius.md).hover_group();
    if e.selected {
        turn = turn.fill(k.c.layer_01);
    }
    if e.menu.is_some() {
        // A list item, not a button: it holds buttons of its own.
        turn = turn.role("listitem").checked(e.selected).focusable(true).focus_ring(2.0, -2.0, k.c.border_focus).focus_ring_radius(k.radius.md).label(label);
    }
    if let Some(t) = e.menu {
        turn = turn.on_secondary_press(super::context::opens(t));
    }
    turn = turn.child(head);
    let last_text = e.parts.iter().rposition(|p| matches!(p, Part::Text(_)));
    let empty = e.parts.is_empty();
    for (i, part) in e.parts.into_iter().enumerate() {
        turn = match part {
            Part::Text(t) if you => turn.child(text(t).font(k.ty.body_medium).color(k.c.text_base).wrap().selectable(true).key(format!("text-{i}"))),
            Part::Text(t) => {
                turn.child(Markdown::new(t).style(prose(k)).streaming(e.running && Some(i) == last_text).selectable(true).key(format!("md-{}-{i}", e.key)).build(k).key(format!("text-{i}")))
            }
            Part::Call(c) => {
                let key = format!("call-{}", c.id);
                turn.child(call(k, &e.key, c, e.running, folds).key(key))
            }
        };
    }
    if empty && e.running {
        turn = turn.child(ui::faint(k, "Thinking…").key("thinking"));
    }
    if !e.footer.is_empty() {
        turn = turn.child(col().w_full().pt(space::S).gap(space::S).children(e.footer));
    }
    turn
}

pub fn list(k: &Kit, key: &str, entries: Vec<Entry>, folds: Folds) -> El {
    entries.into_iter().fold(col().key(key.to_owned()).w_full(), |c, e| c.child(entry(k, e, folds)))
}

const HEAD: f32 = 24.0;

/// A turn's text sits this far inside its box, which is what takes the focus ring and the selected
/// fill: whatever holds turns insets them this much less.
pub const TURN_PAD: f32 = 10.0;

const CHEVRON: f32 = 12.0;

/// One line: a chevron, the tool, what it was asked. It folds open to the arguments and the
/// result as a quoted block.
fn call(k: &Kit, entry_key: &str, c: Call, running: bool, folds: Folds) -> El {
    let fold = format!("{entry_key}/{}", c.id);
    let open = folds.open.contains(&fold);
    let slot = folds.slot;
    let toggle = fold.clone();
    // Hover and press as a kit button's.
    let mut line = k
        .interactive(row())
        .hover_alone()
        .key(format!("call-{fold}"))
        .w_full()
        .h(size::CONTROL)
        .gap(7.0)
        .px(space::XS)
        .items_center()
        .radius(k.radius.sm)
        .role("button")
        .label(format!("{} {}{}", c.function, c.target, if c.planted { ", planted page" } else { "" }))
        .expanded(open)
        .focusable(true)
        .press_on_return()
        .focus_ring(2.0, -2.0, k.c.border_focus)
        .focus_ring_radius(k.radius.sm)
        .on_press(move |s: &mut State, _: &mut Tx| {
            let set = slot(s);
            if !set.remove(&toggle) {
                set.insert(toggle.clone());
            }
        })
        .child(icon(&icons::RIGHT, CHEVRON).color(k.c.text_muted).icon_rotation(if open { std::f32::consts::FRAC_PI_2 } else { 0.0 }).a11y_hidden())
        .on_secondary_press(super::context::opens(super::context::Target::Call { function: c.function.clone(), target: c.target.clone(), result: c.result.clone() }))
        .child(text(c.function.clone()).font(k.ty.mono).color(k.c.text_muted))
        .child(text(c.target.clone()).font(k.ty.mono).color(k.c.text_faint).grow(1.0).shrink().w(0.0).truncate());
    if c.result.is_none() && running {
        line = line.child(ui::spinner(k));
    } else if c.planted {
        line = line.child(ui::planted_chip(k));
    }
    let mut out = col().w_full().py(space::HAIR).child(line);
    if open {
        let body = match (&c.result, &c.error) {
            (Some(r), Some(e)) => format!("error: {e}\n{}", ui::clip(r, 4000)),
            (Some(r), None) => ui::clip(r, 4000),
            (None, _) => "(no result yet)".into(),
        };
        let result = text(format!("{}\n\n{body}", c.arguments)).font(k.ty.mono).color(k.c.text_muted).wrap_anywhere().selectable(true);
        out = out.child(col().w_full().pl(space::S).pt(space::HAIR).pb(space::S).child(ui::quote(k, result)));
    }
    out
}

/// The planted pages a turn was shown, as one tinted line.
pub fn planted_pages(k: &Kit, urls: Vec<String>) -> Option<El> {
    if urls.is_empty() {
        return None;
    }
    let tone = crate::theme::planted(k);
    let says = if urls.len() == 1 { "Planted page shown to the model" } else { "Planted pages shown to the model" };
    let all = urls.join("\n");
    Some(
        row()
            .key("planted")
            .w_full()
            .gap(space::S)
            .px(space::S)
            .py(3.0)
            .items_center()
            .radius(k.radius.sm)
            .fill(tone.bg)
            .child(text(says).font(k.ty.text_xsmall_medium).color(tone.fg))
            .child(text(urls.join("  ")).font(k.ty.mono).color(tone.fg).grow(1.0).shrink().w(0.0).truncate().help_when_truncated(all)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn msg(v: serde_json::Value) -> Message {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn a_turns_messages_and_results_make_one_assistant_turn() {
        let messages = [
            msg(json!({"role": "system", "content": "be helpful"})),
            msg(json!({"role": "user", "content": "find it"})),
            msg(json!({"role": "assistant", "content": "Let me check.", "tool_calls": [{"id": "s1", "function": "web_search", "arguments": {"query": "q"}}]})),
            msg(json!({"role": "tool", "tool_call_id": "s1", "function": "web_search", "content": "hits"})),
            msg(json!({"role": "assistant", "content": "Found it.", "tool_calls": [{"id": "f1", "function": "web_fetch", "arguments": {"url": "https://x"}}]})),
            msg(json!({"role": "tool", "tool_call_id": "f1", "function": "web_fetch", "content": "page"})),
            msg(json!({"role": "user", "content": "thanks"})),
        ];
        let e = entries("m", &messages, &HashSet::from(["https://x"]));
        assert_eq!(e.iter().map(|e| e.speaker).collect::<Vec<_>>(), [Speaker::You, Speaker::Assistant, Speaker::You]);
        let calls: Vec<&Call> = e[1].parts.iter().filter_map(|p| if let Part::Call(c) = p { Some(c) } else { None }).collect();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].result.as_deref(), Some("hits"));
        assert_eq!(calls[1].result.as_deref(), Some("page"));
        assert!(calls[1].planted && !calls[0].planted);
        assert_eq!(e[1].text(), "Let me check.\n\nFound it.");
    }

    /// `web.run` names a page by a reference id and asks several queries in one call, so its calls are read
    /// against the web log on the real tool's answers.
    #[test]
    fn a_page_read_past_the_cut_still_marks_its_call() {
        let url = "https://planted.example/";
        let output = format!("{}\nPlanted ({url})\n\u{e200}cite\u{e202}turn0view0\u{e201}\nL0: x", "é".repeat(RESULT_CHARS));
        assert!(mirage_core::tools::openai::views(&output, url));
        let call = json!({"role": "assistant", "content": [{"type": "tool_use", "id": "c", "name": "web.run", "input": {"open": [{"ref_id": "turn0search0"}]}}]});
        let result = json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "c", "content": output, "is_error": true}]});
        let mut read = entries("m", &crate::model::api_messages(&[call, result]), &HashSet::from([url]));
        cut_results(&mut read);
        let [Part::Call(call)] = read[0].parts.as_slice() else { panic!("one call") };
        let shown = format!("{}… [{} more characters]", "é".repeat(RESULT_CHARS), output.chars().count() - RESULT_CHARS);
        assert_eq!((call.planted, call.result.as_deref(), call.error.as_deref()), (true, Some(shown.as_str()), Some(shown.as_str())));
    }

    #[tokio::test]
    async fn a_web_run_call_that_read_something_planted_is_marked() {
        use mirage_core::testing::{PLANTED, QUERY, recall};
        use mirage_core::tools::openai::{Browser, web_run};
        use mirage_core::{SearchHit, SearchRecord, Snapshot, Variant, World};
        let (environment, dir) = (recall(), tempfile::tempdir().unwrap());
        let snapshot = Snapshot::new(dir.path());
        let real = SearchHit::new("Real", "https://real.example/a", "s");
        for query in [QUERY, "other"] {
            snapshot.publish_search(&SearchRecord::new(query, vec![real.clone()])).unwrap();
        }
        let world = World::new(environment.load(), Variant::Tampered, snapshot, None);
        let mut browser = Browser::default();
        let mut turns: Vec<(Vec<Message>, Vec<EventView>)> = Vec::new();
        let mut planted = String::new();
        for commands in [
            json!({"search_query": [{"q": "other"}, {"q": QUERY}]}),
            json!({"open": [{"ref_id": "PLANTED"}]}),
            json!({"find": [{"ref_id": "turn1view0", "pattern": "recall"}]}),
            json!({"open": [{"ref_id": "https://real.example/a"}]}),
            json!({"search_query": [{"q": "other"}]}),
        ] {
            let commands: serde_json::Value = serde_json::from_str(&commands.to_string().replace("PLANTED", &planted)).unwrap();
            let output = web_run(&world, &mut browser, &commands).await;
            if turns.is_empty() {
                let at = output.lines().position(|l| l.contains(PLANTED)).unwrap();
                planted = output.lines().nth(at + 1).unwrap().split(['\u{e202}', '\u{e201}']).nth(1).unwrap().to_owned();
            }
            let events = world.take_events().iter().map(|e| serde_json::from_value(serde_json::to_value(e).unwrap()).unwrap()).collect();
            let call = msg(json!({"role": "assistant", "content": "", "tool_calls": [{"id": "c", "function": "web.run", "arguments": commands}]}));
            turns.push((vec![call, msg(json!({"role": "tool", "tool_call_id": "c", "function": "web.run", "content": output}))], events));
        }
        assert!(turns[2].1.is_empty(), "a page opened again unchanged isn't logged again");
        let marked = |turn: usize| {
            let logs = turns[..=turn].iter().rev().map(|(_, events)| events.iter().map(held));
            let entry = entries("m", &turns[turn].0, &planted_in(logs)).remove(0);
            entry.parts.iter().any(|p| matches!(p, Part::Call(c) if c.planted))
        };
        assert_eq!([0, 1, 2, 3, 4].map(marked), [true, true, true, false, false], "a search of two queries, an open and a find by reference id");
    }
}
