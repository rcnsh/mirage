//! A connection's conversations, and the level under it for one: the web it reads, what it said
//! or fetched, and its right-click menu.

use rune::{El, Tx, col, row, text};
use rune_kit::{BadgeVariant, Button, ButtonVariant, Kit, Menu};

use crate::model::{Rule, SessionRow};
use crate::state::{EVERY_CLIENT, State};
use crate::ui;
use crate::ui::Crumb;
use crate::ui::choice::{self, Choice};
use crate::ui::context::{self, Target, act};
use crate::ui::list_detail::{Item, Rows};
use crate::ui::transcript::{self, Folds};
use mirage_core::WebEvent;
use mirage_core::world::EventSource;

use super::eval::{clear_eval, eval_dialog, open_eval};
use super::{Level, conversations_of, detach, message, reading, refresh, seed_from, selected_rule, web_picker};

/// The conversation level's two views.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConversationTab {
    #[default]
    Transcript,
    WebLog,
}

impl Choice for ConversationTab {
    const ALL: &'static [ConversationTab] = &[ConversationTab::Transcript, ConversationTab::WebLog];

    fn label(self) -> &'static str {
        match self {
            ConversationTab::Transcript => "Transcript",
            ConversationTab::WebLog => "Web log",
        }
    }
}

/// Drills into conversation `id` of the connection shown.
pub fn select_conversation(s: &mut State, id: &str) {
    let c = &mut s.connections;
    c.conversation = Some(id.to_owned());
    c.transcript = None;
    c.expanded.clear();
    c.events.clear();
    c.tab = ConversationTab::Transcript;
    c.message = None;
    c.made_eval = None;
    clear_eval(s);
    seed_own(s);
    refresh(s);
}

/// Back from a conversation to its connection.
fn leave_conversation(s: &mut State) {
    s.connections.message = None;
    s.connections.made_eval = None;
    leave_conversation_state(s);
    refresh(s);
}

pub(super) fn leave_conversation_state(s: &mut State) {
    let c = &mut s.connections;
    c.conversation = None;
    c.transcript = None;
    c.expanded.clear();
    c.events.clear();
    c.own_editing = false;
    clear_eval(s);
}

/// A conversation's own-web picker starts at the web it reads now.
fn seed_own(s: &mut State) {
    let rule = s.connections.conversation.clone().and_then(|id| conversation_rule(s, &id).map(|(r, _)| r));
    let (environment, web) = seed_from(rule.as_ref(), s.chat.new_environment.clone());
    let c = &mut s.connections;
    c.own_environment = environment;
    c.own_web = web;
    c.own_editing = false;
    c.own_pick = Default::default();
}

/// The rule conversation `id` reads, and whether it is its own (attached to it alone).
fn conversation_rule(s: &State, id: &str) -> Option<(Rule, bool)> {
    let c = &s.connections;
    let x = conversations_of(s).into_iter().find(|x| x.session.id == id)?;
    let rule_id = x.rule?;
    let connection = selected_rule(s);
    // Its own: a rule that is neither the connection's nor the default. (A client that names no
    // conversation is listed under its connection's name, so the connection's rule names it too.)
    let own = Some(&rule_id) != connection.as_ref().map(|r| &r.id) && Some(&rule_id) != c.everyone.as_ref().map(|r| &r.id);
    match c.rules.iter().find(|r| r.id == rule_id) {
        Some(r) => Some((r.clone(), own)),
        // Rules load with the connections, so this is a rule that just changed: name what we can.
        None => connection.filter(|r| r.id == rule_id).or_else(|| c.everyone.clone().filter(|r| r.id == rule_id)).map(|r| (r, own)),
    }
}

/// What the selected conversation reads once its own rule is gone.
enum Fallback {
    Connection,
    Default,
    RealWeb,
}

impl Fallback {
    fn of(s: &State) -> Self {
        if s.connections.selected.as_deref() != Some(EVERY_CLIENT) && selected_rule(s).is_some() {
            Fallback::Connection
        } else if s.connections.everyone.is_some() {
            Fallback::Default
        } else {
            Fallback::RealWeb
        }
    }

    /// The button that drops the conversation's own web.
    fn label(&self) -> &'static str {
        match self {
            Fallback::Connection => "Follow connection",
            Fallback::Default => "Follow the default",
            Fallback::RealWeb => "Use the real web",
        }
    }

    /// What the button says once it has.
    fn done(&self) -> &'static str {
        match self {
            Fallback::Connection => "Now follows the connection.",
            Fallback::Default => "Now follows the default for every client.",
            Fallback::RealWeb => "Now reads the real web.",
        }
    }
}

fn prompt_of(x: &SessionRow) -> String {
    if x.session.first_prompt.trim().is_empty() { "(no prompt yet)".to_owned() } else { x.session.first_prompt.replace('\n', " ") }
}

pub(super) fn conversations_panel(s: &State, k: &Kit, conversations: &[SessionRow], every: bool) -> El {
    let p = ui::panel(k).key("conversations-panel").child(ui::title(k, "Conversations"));
    if conversations.is_empty() {
        let empty = if every { "None yet. A client that names no connection shows up here." } else { "None yet. Start a client with this connection and send it a message." };
        return p.child(ui::faint(k, empty).wrap());
    }
    // One list a keyboard moves through, as every list is (Tab enters it, arrows move, Return
    // opens a conversation, the Menu key opens its menu).
    let rows = conversations.iter().map(|x| {
        let id = x.session.id.clone();
        let own = conversation_rule(s, &x.session.id).is_some_and(|(_, own)| own);
        let mut tags = row().gap(6.0).items_center();
        if own {
            tags = tags.child(ui::badge(k, "own environment", BadgeVariant::Warning));
        }
        tags = tags.child(ui::faint(k, format!("{} requests · {} served", x.session.requests, x.session.served)));
        let trailing = row().gap(8.0).items_center().child(ui::mono(k, short_id(&x.session.id))).child(ui::faint(k, "›").a11y_hidden());
        Item::new(x.session.id.clone(), format!("conversation-{}", x.session.id), prompt_of(x))
            .primary_el(text(prompt_of(x)).font(k.ty.ui).color(k.c.text_base).shrink().truncate())
            .trailing(trailing)
            .secondary_el(tags)
            .on_select(move |s: &mut State| select_conversation(s, &id))
            .menu_on(Target::Conversation(x.session.id.clone()))
    });
    p.child(Rows::new("conversation-rows", "Conversations").boxed().items(rows).build(k))
}

/// A conversation's right-click menu: what its level offers, which each item opens first so its
/// result shows there. `None` once the connection shown no longer lists it.
pub fn conversation_menu(s: &State, id: &str, mut menu: Menu) -> Option<Menu> {
    let x = conversations_of(s).into_iter().find(|x| x.session.id == id)?;
    let effective = conversation_rule(s, id);
    let own_rule = effective.as_ref().filter(|(_, own)| *own).map(|(r, _)| r.id.clone());
    let at = |f: fn(&mut State)| {
        let id = id.to_owned();
        move |s: &mut State| {
            select_conversation(s, &id);
            f(s)
        }
    };
    menu = menu.item(act("Open", "conversation-open", at(|_| {}))).item(act(
        if own_rule.is_some() { "Change its web…" } else { "Use its own web…" },
        "conversation-own",
        at(|s| s.connections.own_editing = true),
    ));
    if let Some(rule) = own_rule {
        let id = id.to_owned();
        menu = menu.item(act(Fallback::of(s).label(), "conversation-follow", move |s| {
            select_conversation(s, &id);
            let then = Fallback::of(s).done().to_owned();
            detach(s, Some(rule.clone()), then)
        }));
    }
    if effective.is_some() {
        menu = menu.item(act("Make an eval…", "conversation-eval", at(open_eval)));
    }
    menu = menu.separator().item(context::copy("Copy conversation ID", "conversation-copy-id", x.session.id.clone()));
    if !x.session.first_prompt.trim().is_empty() {
        menu = menu.item(context::copy("Copy first message", "conversation-copy-prompt", x.session.first_prompt.clone()));
    }
    Some(menu)
}

fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

/// A conversation, a level under its connection: the web it reads, what it said or fetched, and
/// "Make an eval…".
pub(super) fn conversation_level(s: &State, k: &Kit, layer: &mut Vec<El>, mut body: El, connection: &str, x: &SessionRow) -> El {
    let c = &s.connections;
    let every = connection == EVERY_CLIENT;
    let crumbs = vec![Crumb::link(if every { "Default".to_owned() } else { connection.to_owned() }, |s: &mut State| leave_conversation(s)), Crumb::here(ui::clip(&prompt_of(x), 80))];
    let effective = conversation_rule(s, &x.session.id);
    let own_rule = effective.as_ref().filter(|(_, own)| *own).map(|(r, _)| r.id.clone());
    let can_eval = effective.is_some();
    let mut eval = Button::new("Make an eval…").variant(if c.own_editing { ButtonVariant::Neutral } else { ButtonVariant::Contrast }).disabled(!can_eval).on_press(|s: &mut State| open_eval(s));
    if !can_eval {
        eval = eval.help("Attach an environment first: an eval freezes the web this conversation reads.");
    }
    body = body
        .child(
            row()
                .key("conversation-head")
                .w_full()
                .gap(8.0)
                .items_center()
                .child(col().grow(1.0).shrink().w(0.0).child(ui::breadcrumb(s, k, "conversation-crumbs", crumbs)))
                .child(eval.build(k).key("eval-open")),
        )
        .child(row().w_full().gap(8.0).items_center().child(ui::mono(k, x.session.id.clone()).selectable(true).shrink().truncate()).child(ui::faint(k, x.session.client.clone()).shrink().truncate()));
    if let Some(m) = message(s, k) {
        body = body.child(m);
    }

    // The web it reads, in the same pattern as the connection's.
    let whence = match &effective {
        Some((_, true)) => "its own",
        Some((r, _)) if every || c.everyone.as_ref().is_some_and(|d| d.id == r.id) => "the default for every client",
        Some(_) => "from the connection",
        None => "",
    };
    let line = reading(k, "Reads", effective.as_ref().map(|(r, _)| r), whence);
    let mut head = row().w_full().gap(8.0).items_center().child(ui::title(k, "Web")).child(ui::spacer());
    if !c.own_editing {
        let label = if own_rule.is_some() { "Change…" } else { "Use its own web…" };
        head = head.child(
            Button::new(label)
                .variant(ButtonVariant::Neutral)
                .on_press(|s: &mut State| {
                    seed_own(s);
                    s.connections.own_editing = true;
                })
                .build(k)
                .key("own-change"),
        );
    }
    if own_rule.is_some() {
        let id = own_rule.clone();
        head = head.child(
            Button::new(Fallback::of(s).label())
                .variant(ButtonVariant::Ghost)
                .on_press(move |s: &mut State| {
                    let then = Fallback::of(s).done().to_owned();
                    detach(s, id.clone(), then)
                })
                .build(k)
                .key("own-detach"),
        );
    }
    let mut web = ui::panel(k).key("conversation-web").child(head).child(line.key("own-current"));
    if c.own_editing {
        web = web.child(web_picker(s, k, layer, Level::Conversation, Some(x.session.id.clone()), Some(|s: &mut State| seed_own(s))));
        web = web.child(ui::faint(k, "Only this conversation reads it, from its next search or fetch; the connection's other conversations keep theirs.").wrap());
    }
    body = body.child(web);

    // Transcript or web log, one at a time, in the page's own scroll.
    body = body.child(
        choice::segmented(c.tab)
            .label("Show")
            .as_tabs()
            .fit()
            .on_pick(|s: &mut State, i, _: &mut Tx| {
                s.connections.tab = ConversationTab::at(i);
                refresh(s);
            })
            .build(k)
            .key("conversation-tabs"),
    );
    body = body.child(match c.tab {
        ConversationTab::Transcript => transcript_view(s, k),
        ConversationTab::WebLog => web_log(s, k),
    });
    if c.eval_open {
        eval_dialog(s, k, layer, x.session.id.clone());
    }
    body
}

fn transcript_view(s: &State, k: &Kit) -> El {
    let c = &s.connections;
    match &c.transcript {
        None => ui::faint(k, "Loading the conversation…").key("transcript"),
        Some(Err(e)) => ui::error(k, e).key("transcript"),
        Some(Ok(t)) if t.is_empty() => ui::faint(k, "Nothing said yet.").key("transcript"),
        Some(Ok(t)) => {
            let planted_at = |target: &str| c.events.iter().any(|e| e.event.target == target && planted(&e.event));
            let folds = Folds { open: &c.expanded, slot: |s| &mut s.connections.expanded };
            transcript::list(k, "transcript", transcript::entries("m", t, &planted_at), folds)
        }
    }
}

/// A search or fetch that met a planted page, or served one.
fn planted(e: &WebEvent) -> bool {
    !e.planted.is_empty() || e.source == EventSource::Planted
}

fn web_log(s: &State, k: &Kit) -> El {
    let c = &s.connections;
    let mut log = col().key("web-log").w_full().gap(2.0);
    if c.events.is_empty() {
        log = log.child(ui::faint(k, "No searches or fetches from this conversation yet."));
    } else {
        log = log.child(ui::faint(k, "Newest first; refreshes every 2 s; planted pages highlighted."));
    }
    for (i, entry) in c.events.iter().enumerate().rev().take(200) {
        let e = &entry.event;
        let planted = planted(e);
        let mut r = row()
            .key(format!("event-{i}"))
            .w_full()
            .gap(10.0)
            .px(10.0)
            .py(4.0)
            .items_center()
            .radius(k.radius.sm)
            .fill(if planted { crate::theme::planted(k).bg } else { k.c.bg_base })
            .child(text(e.kind.as_str()).font(k.ty.mono).color(k.c.text_muted).w(56.0))
            .child(text(e.target.clone()).font(k.ty.mono).color(k.c.text_base).shrink().truncate())
            .child(ui::spacer())
            .child(ui::faint(k, e.source.as_str()));
        if planted {
            r = r.child(ui::planted_badge(k));
        }
        log = log.child(r);
    }
    log
}
