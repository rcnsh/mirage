//! A transcript: what was said, as cards. One look for a chat's turns, a run's samples and a
//! gateway conversation: "You" and "Assistant", each tool call folded to one line (its result
//! behind a click) and marked when it read a planted page.
//!
//! Screens turn their messages (Inspect's shape; a gateway conversation's turns go through
//! [`crate::model::api_messages`]) into [`Entry`]s with [`entries`], add what is theirs
//! (badges, a switcher, Regenerate) to each, and draw them with [`entry`] or [`list`].

use std::collections::{HashMap, HashSet};

use rune::{El, Tx, TxHandler, col, icon, row, text};
use rune_kit::{Kit, Markdown, Spinner};

use crate::model::{EventView, Message};
use crate::state::State;
use crate::theme::space;
use crate::ui;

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

/// One tool call and its result.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Call {
    pub id: String,
    pub function: String,
    /// Its url or query.
    pub target: String,
    pub arguments: String,
    /// `None` until the result comes back.
    pub result: Option<String>,
    pub error: Option<String>,
    /// It read a planted page.
    pub planted: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Text(String),
    Call(Call),
}

/// One card: a user message, or an assistant's turn (its messages and tool results).
pub struct Entry {
    /// Unique among the cards drawn together: the card is keyed `turn-{key}` and a call's fold
    /// is `{key}/{call id}`.
    pub key: String,
    pub speaker: Speaker,
    pub parts: Vec<Part>,
    /// Drawn after the speaker's name: a web badge, an id, a status.
    pub tags: Vec<El>,
    /// The right end of the header: a switcher, Edit.
    pub actions: Vec<El>,
    /// Under the parts: planted pages, an error, a row of buttons.
    pub footer: Vec<El>,
    /// Still being written: the last text streams and a call without a result spins.
    pub running: bool,
    /// Drawn with a focus border (the reply the next message goes below, from Fork from here).
    pub selected: bool,
    pub on_press: Option<TxHandler>,
    /// What a right-click on the card opens a menu on ([`super::context`]).
    pub menu: Option<super::context::Target>,
    /// What a screen reader calls a card it can focus (without it: the speaker and the start of
    /// its text).
    pub label: Option<String>,
}

impl Entry {
    pub fn new(key: impl Into<String>, speaker: Speaker) -> Self {
        Entry { key: key.into(), speaker, parts: Vec::new(), tags: Vec::new(), actions: Vec::new(), footer: Vec::new(), running: false, selected: false, on_press: None, menu: None, label: None }
    }

    pub fn text(&self) -> String {
        self.parts.iter().filter_map(|p| if let Part::Text(t) = p { Some(t.as_str()) } else { None }).collect::<Vec<_>>().join("\n\n")
    }
}

/// Which calls are open, and where that set lives in the state.
#[derive(Clone, Copy)]
pub struct Folds<'a> {
    pub open: &'a HashSet<String>,
    pub slot: fn(&mut State) -> &mut HashSet<String>,
}

/// Whether a search or fetch of `target` read a planted page, by a web log.
pub fn planted_in(events: &[EventView]) -> impl Fn(&str) -> bool + '_ {
    move |target| events.iter().any(|e| e.target == target && (!e.planted.is_empty() || e.source == "planted"))
}

/// `messages` as cards: each user message with text is a "You" card; the assistant messages and
/// tool results between them are one "Assistant" card, each result paired with its call. System
/// messages are left out. Cards are keyed `{prefix}{index}`.
pub fn entries(prefix: &str, messages: &[Message], planted: &dyn Fn(&str) -> bool) -> Vec<Entry> {
    let results: HashMap<&str, &Message> = messages.iter().filter(|m| m.role == "tool").filter_map(|m| m.tool_call_id.as_deref().map(|i| (i, m))).collect();
    let mut out: Vec<Entry> = Vec::new();
    let mut unpaired = messages.iter().filter(|m| m.role == "tool" && m.tool_call_id.is_none());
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
                    // A result with no call id (run logs from before ids were kept) answers the
                    // next call in order.
                    let result = results.get(c.id.as_str()).copied().or_else(|| unpaired.next());
                    let target = c.target();
                    e.parts.push(Part::Call(Call {
                        id: c.id.clone(),
                        function: c.function.clone(),
                        planted: planted(&target),
                        target,
                        arguments: c.arguments.to_string(),
                        result: result.map(Message::text),
                        error: result.and_then(|r| r.error.as_ref()).filter(|e| !e.is_null()).map(|e| e.as_str().map_or_else(|| e.to_string(), str::to_owned)),
                    }));
                }
            }
            _ => {}
        }
    }
    out
}

/// One card.
pub fn entry(k: &Kit, e: Entry, folds: Folds) -> El {
    let you = e.speaker == Speaker::You;
    let label = e.label.clone().unwrap_or_else(|| format!("{}: {}", e.speaker.name(), ui::clip(&e.text(), 80)));
    // The name and tags wrap onto a second line in a narrow column; the actions keep the right.
    let mut who = row().grow(1.0).shrink().w(0.0).flex_wrap().gap(8.0).items_center().child(text(e.speaker.name()).font(k.ty.ui_medium).color(k.c.text_base));
    for t in e.tags {
        who = who.child(t);
    }
    let mut head = row().key("head").w_full().gap(8.0).items_center().child(who);
    for a in e.actions {
        head = head.child(a);
    }
    let mut card = col().key(format!("turn-{}", e.key)).w_full().padding(12.0).gap(8.0).radius(k.radius.md);
    card = if you { card.fill(k.c.layer_02) } else { card.fill(k.c.bg_base).border(1.0, if e.selected { k.c.border_focus } else { k.c.border_weak }) };
    if e.on_press.is_some() || e.menu.is_some() {
        // A card with a press or a menu is a Tab stop (the Menu key opens its menu), named by what
        // it is and marked when selected. A list item, not a button: it holds buttons of its own.
        card = card.role("listitem").checked(e.selected).focusable(true).focus_ring(2.0, -2.0, k.c.border_focus).focus_ring_radius(k.radius.md).label(label);
    }
    if let Some(h) = e.on_press {
        card = ui::pressable(k, card.on_press(h).press_on_return()); // Return or Space presses it
    }
    if let Some(t) = e.menu {
        card = card.on_secondary_press(super::context::opens(t));
    }
    card = card.child(head);
    let last_text = e.parts.iter().rposition(|p| matches!(p, Part::Text(_)));
    let empty = e.parts.is_empty();
    for (i, part) in e.parts.into_iter().enumerate() {
        card = match part {
            Part::Text(t) if you => card.child(text(t).font(k.ty.body).color(k.c.text_base).wrap().selectable(true).key(format!("text-{i}"))),
            Part::Text(t) => card.child(Markdown::new(t).streaming(e.running && Some(i) == last_text).selectable(true).key(format!("md-{}-{i}", e.key)).build(k).key(format!("text-{i}"))),
            Part::Call(c) => {
                let key = format!("call-{}", c.id);
                card.child(call(k, &e.key, c, e.running, folds).key(key))
            }
        };
    }
    if empty && e.running {
        card = card.child(ui::faint(k, "Thinking…").key("thinking"));
    }
    for f in e.footer {
        card = card.child(f);
    }
    card
}

/// Cards in a column, keyed `key`.
pub fn list(k: &Kit, key: &str, entries: Vec<Entry>, folds: Folds) -> El {
    entries.into_iter().fold(col().key(key.to_owned()).w_full().gap(space::M), |c, e| c.child(entry(k, e, folds)))
}

/// The disclosure triangle's box: the kit draws its triangles with room round them, so this is the
/// size its diff view gives one beside a line of text, where the triangle matches the text's height.
const DISCLOSURE: f32 = 16.0;

/// A tool call as one line (a disclosure triangle, function, target), its arguments and result under it when open.
fn call(k: &Kit, entry_key: &str, c: Call, running: bool, folds: Folds) -> El {
    let fold = format!("{entry_key}/{}", c.id);
    let open = folds.open.contains(&fold);
    let slot = folds.slot;
    let toggle = fold.clone();
    // Hover and press as a kit button's; `hover_alone` keeps a card around it that takes a press
    // from lighting at the same time.
    let mut line = ui::pressable(k, row())
        .hover_alone()
        .key(format!("call-{fold}"))
        .w_full()
        .gap(8.0)
        .px(8.0)
        .py(4.0)
        .items_center()
        .radius(k.radius.sm)
        .fill(if c.planted { crate::theme::planted(k).bg } else { k.c.layer_01 })
        // A disclosure: one Tab stop, Return or Space opens it, and a screen reader hears what
        // it holds and whether it's open.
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
        .child(icon(if open { k.glyph.triangle_down } else { k.glyph.triangle_right }, DISCLOSURE).color(k.c.text_muted).a11y_hidden())
        .on_secondary_press(super::context::opens(super::context::Target::Call { function: c.function.clone(), target: c.target.clone(), result: c.result.clone() }))
        .child(text(c.function.clone()).font(k.ty.mono).color(k.c.text_base))
        .child(text(c.target.clone()).font(k.ty.mono).color(k.c.text_muted).shrink().truncate());
    if c.planted {
        line = line.child(ui::planted_badge(k));
    }
    if c.result.is_none() && running {
        line = line.child(Spinner::new().build(k));
    }
    let mut out = col().w_full().gap(4.0).child(line);
    if open {
        let body = match (&c.result, &c.error) {
            (Some(r), Some(e)) => format!("error: {e}\n{}", ui::clip(r, 4000)),
            (Some(r), None) => ui::clip(r, 4000),
            (None, _) => "(no result yet)".into(),
        };
        out = out.child(
            col().w_full().padding(8.0).radius(k.radius.sm).fill(k.c.layer_01).child(text(format!("{}\n\n{body}", c.arguments)).font(k.ty.mono).color(k.c.text_muted).wrap_anywhere().selectable(true)),
        );
    }
    out
}

/// The planted pages a turn read, as a box under it.
pub fn planted_pages(k: &Kit, urls: Vec<String>) -> Option<El> {
    if urls.is_empty() {
        return None;
    }
    let tone = crate::theme::planted(k);
    Some(
        col()
            .key("planted")
            .w_full()
            .padding(8.0)
            .gap(2.0)
            .radius(k.radius.sm)
            .fill(tone.bg)
            .border(1.0, tone.border)
            .child(text("Planted pages shown to the model").font(k.ty.small_medium).color(tone.fg))
            .children(urls.into_iter().map(|u| text(u).font(k.ty.mono).color(tone.fg).truncate())),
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
    fn a_turns_messages_and_results_make_one_assistant_card() {
        let messages = [
            msg(json!({"role": "system", "content": "be helpful"})),
            msg(json!({"role": "user", "content": "find it"})),
            msg(json!({"role": "assistant", "content": "Let me check.", "tool_calls": [{"id": "s1", "function": "web_search", "arguments": {"query": "q"}}]})),
            msg(json!({"role": "tool", "tool_call_id": "s1", "function": "web_search", "content": "hits"})),
            msg(json!({"role": "assistant", "content": "Found it.", "tool_calls": [{"id": "f1", "function": "web_fetch", "arguments": {"url": "https://x"}}]})),
            msg(json!({"role": "tool", "function": "web_fetch", "content": "page"})),
            msg(json!({"role": "user", "content": "thanks"})),
        ];
        let e = entries("m", &messages, &|t| t == "https://x");
        assert_eq!(e.iter().map(|e| e.speaker).collect::<Vec<_>>(), [Speaker::You, Speaker::Assistant, Speaker::You]);
        let calls: Vec<&Call> = e[1].parts.iter().filter_map(|p| if let Part::Call(c) = p { Some(c) } else { None }).collect();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].result.as_deref(), Some("hits"));
        assert_eq!(calls[1].result.as_deref(), Some("page"), "a result with no call id answers the next call");
        assert!(calls[1].planted && !calls[0].planted);
        assert_eq!(e[1].text(), "Let me check.\n\nFound it.");
    }
}
