//! A connection's conversations, and the level under it for one: the web it reads, what it said
//! or fetched, and its right-click menu.

use rune::{El, Tx, col, row, text};
use rune_kit::{BadgeVariant, Button, ButtonVariant, Kit, Menu};

use crate::model::{Api, Conversation, ConversationRow, Tier, UnseenConversation, short_name};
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
use super::{Level, conversation_row, detach, message, reading, refresh, seed_from, selected_inherits, shown_now, unseen_row, web_picker};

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
    open(s, id, None);
}

/// Drills into the conversation rule `rule` names on the connection shown, which the gateway
/// has no row for.
pub fn select_unseen(s: &mut State, rule: &str) {
    if let Some(id) = unseen_row(s, rule).map(|x| x.id.clone()) {
        open(s, &id, Some(rule));
    }
}

fn open(s: &mut State, id: &str, unseen: Option<&str>) {
    let c = &mut s.connections;
    c.conversation = Some(id.to_owned());
    c.unseen = unseen.map(str::to_owned);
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
    c.unseen = None;
    c.transcript = None;
    c.expanded.clear();
    c.events.clear();
    c.own_editing = false;
    clear_eval(s);
}

/// A conversation's own-web picker starts at the web it reads now.
fn seed_own(s: &mut State) {
    let rule = s.connections.conversation.as_deref().and_then(|id| conversation_row(s, id)).and_then(|x| x.route.as_ref()).map(|r| r.rule.clone());
    let (environment, web) = seed_from(rule.as_ref(), s.chat.new_environment.clone());
    let c = &mut s.connections;
    c.own_environment = environment;
    c.own_web = web;
    c.own_editing = false;
    c.own_pick = Default::default();
}

/// What the selected conversation reads once its own rule is gone.
enum Fallback {
    Connection,
    Default,
    RealWeb,
}

impl Fallback {
    fn of(s: &State) -> Self {
        match selected_inherits(s).map(|r| r.tier) {
            // A conversation inherits only from its connection or the default.
            Some(Tier::Connection | Tier::Conversation) => Fallback::Connection,
            Some(Tier::Default) => Fallback::Default,
            None => Fallback::RealWeb,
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

    /// What Detach says of a conversation the gateway has no row for: its row goes with its
    /// environment, so the answer shows under its connection and names what it was about.
    fn detached(&self) -> &'static str {
        match self {
            Fallback::Connection => "Detached: that conversation follows the connection.",
            Fallback::Default => "Detached: that conversation follows the default for every client.",
            Fallback::RealWeb => "Detached: that conversation reads the real web.",
        }
    }
}

fn prompt_of(x: &ConversationRow) -> String {
    let prompt = &x.conversation.first_prompt;
    if prompt.trim().is_empty() { "(no prompt yet)".to_owned() } else { prompt.replace('\n', " ") }
}

/// Which client a conversation is. The API its requests speak is the gateway's answer and always
/// known; the two clients mirage starts are named by the user agent each sends, and any other is
/// its API's.
pub(super) fn client_of(x: &Conversation) -> &'static str {
    let agent = x.client.to_ascii_lowercase();
    match x.api {
        Api::OpenAi if agent.starts_with("codex") => "Codex",
        Api::OpenAi => "OpenAI API client",
        Api::Anthropic if agent.starts_with("claude-cli") => "Claude Code",
        Api::Anthropic => "Anthropic API client",
    }
}

/// The searches a conversation made under an environment that mirage didn't answer: `None` when
/// there are none. Each read the real web inside a test, so it is said as a warning.
pub(super) fn unserved_of(x: &Conversation) -> Option<Unserved> {
    let n = x.unserved;
    (n > 0).then(|| Unserved {
        tag: if n == 1 { "1 search read the real web".to_owned() } else { format!("{n} searches read the real web") },
        why: format!(
            "{} from this conversation went to OpenAI's search service while an environment was attached: mirage didn't answer {}, so {} read the real web, not the environment's. Don't compare its answers with a conversation that searched the environment's web.",
            if n == 1 { "1 search".to_owned() } else { format!("{n} searches") },
            if n == 1 { "it" } else { "them" },
            if n == 1 { "it" } else { "they" },
        ),
    })
}

/// The client beside a conversation's id: which it is, then the user agent it sent, when it
/// sent one.
fn client_line(x: &Conversation) -> String {
    if x.client.is_empty() { client_of(x).to_owned() } else { format!("{} · {}", client_of(x), x.client) }
}

/// [`unserved_of`]'s words: the tag on the conversation's row, and the line on its level.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Unserved {
    pub tag: String,
    pub why: String,
}

/// What the gateway can say of a conversation it has no row for, in the words its row, its
/// breadcrumb and its level use. The gateway keeps one row per conversation id: with none under
/// the id, this conversation hasn't made a request; with one that belongs to another
/// conversation, its requests are counted there, and the gateway can't tell whether it has.
struct Unseen {
    /// In place of a first prompt.
    title: &'static str,
    /// Beside its id, in place of a client.
    note: &'static str,
    /// Why its level has only Detach.
    why: &'static str,
}

impl Unseen {
    fn of(x: &UnseenConversation) -> Unseen {
        let placed = x.connection.is_some();
        match (x.seen_elsewhere, placed) {
            (true, true) => Unseen {
                title: "Shares its id with a listed conversation",
                note: "its requests can't be told from that conversation's",
                why: "A conversation with the same id is already listed, and the gateway keeps one conversation per id, so it can't tell whether this one has made a request, and has no transcript or web log for it. Its environment is still attached to it on this connection. You can detach it here; it can't be changed from here.",
            },
            (true, false) => Unseen {
                title: "Shares its id with a listed conversation",
                note: "its requests can't be told from that conversation's",
                why: "A conversation with the same id is already listed, and the gateway keeps one conversation per id, so it can't tell whether this one has made a request, and has no transcript or web log for it. Its environment is still attached to it, on whichever connection its next request comes from. You can detach it here; it can't be changed from here.",
            },
            (false, true) => Unseen {
                title: "Not seen since the gateway started",
                note: "no request since the gateway started",
                why: "This conversation hasn't made a request since the gateway started, so it has no transcript or web log yet. Its environment is still attached: it reads it from its next request. You can detach it here, and change it once the conversation is seen again.",
            },
            (false, false) => Unseen {
                title: "Not seen since the gateway started",
                note: "no request since the gateway started",
                why: "This conversation hasn't made a request since the gateway started, so it has no transcript or web log yet. Its environment is still attached: it reads it from its next request, whichever connection that comes from. You can detach it here, and change it once the conversation is seen again.",
            },
        }
    }
}

/// The row of a conversation with an environment of its own that the gateway has no row for:
/// what it reads in place of the counts a seen one has. Its key, its menu and its way in go by
/// its rule, since a conversation the gateway has seen can carry the same id on this connection.
fn unseen_item(k: &Kit, x: &UnseenConversation) -> Item {
    let rule = x.rule.id.clone();
    let title = Unseen::of(x).title;
    let tags = row()
        .gap(6.0)
        .items_center()
        .child(ui::badge(k, "own environment", BadgeVariant::Warning))
        .child(ui::web_badge(k, x.rule.variant.as_str()))
        .child(ui::faint(k, short_name(&x.rule.environment).to_owned()).shrink().truncate());
    let trailing = row().gap(8.0).items_center().child(ui::mono(k, short_id(&x.id))).child(ui::faint(k, "›").a11y_hidden());
    Item::new(format!("unseen-{rule}"), format!("unseen-{rule}"), title)
        .primary_el(text(title).font(k.ty.ui).color(k.c.text_muted).shrink().truncate())
        .trailing(trailing)
        .secondary_el(tags)
        .on_select(move |s: &mut State| select_unseen(s, &rule))
        .menu_on(Target::Unseen(x.rule.id.clone()))
}

pub(super) fn conversations_panel(k: &Kit, conversations: &[ConversationRow], unseen: &[UnseenConversation], every: bool) -> El {
    let p = ui::panel(k).key("conversations-panel").child(ui::title(k, "Conversations"));
    if conversations.is_empty() && unseen.is_empty() {
        let empty = if every { "None yet. A client that names no connection shows up here." } else { "None yet. Start a client with this connection and send it a message." };
        return p.child(ui::faint(k, empty).wrap());
    }
    // One list a keyboard moves through, as every list is (Tab enters it, arrows move, Return
    // opens a conversation, the Menu key opens its menu). The ones seen come first, most recent
    // first; then the ones only an environment of their own names.
    let rows = conversations.iter().map(|x| {
        let seen = &x.conversation;
        let id = seen.id.clone();
        let mut tags = row().gap(6.0).items_center();
        if x.own_rule() {
            tags = tags.child(ui::badge(k, "own environment", BadgeVariant::Warning));
        }
        if let Some(unserved) = unserved_of(seen) {
            tags = tags.child(ui::badge(k, unserved.tag, BadgeVariant::Warning));
        }
        tags = tags.child(ui::faint(k, format!("{} · {} requests · {} served", client_of(seen), seen.requests, seen.served)).shrink().truncate());
        let trailing = row().gap(8.0).items_center().child(ui::mono(k, short_id(&seen.id))).child(ui::faint(k, "›").a11y_hidden());
        Item::new(seen.id.clone(), format!("conversation-{}", seen.id), prompt_of(x))
            .primary_el(text(prompt_of(x)).font(k.ty.ui).color(k.c.text_base).shrink().truncate())
            .trailing(trailing)
            .secondary_el(tags)
            .on_select(move |s: &mut State| select_conversation(s, &id))
            .menu_on(Target::Conversation(seen.id.clone()))
    });
    let rows = rows.chain(unseen.iter().map(|x| unseen_item(k, x)));
    p.child(Rows::new("conversation-rows", "Conversations").boxed().items(rows).build(k))
}

/// A conversation's right-click menu: what its level offers, which each item opens first so its
/// result shows there. `None` once the connection shown no longer lists it.
pub fn conversation_menu(s: &State, id: &str, mut menu: Menu) -> Option<Menu> {
    let x = conversation_row(s, id)?;
    let own_rule = x.route.as_ref().filter(|_| x.own_rule()).map(|r| r.rule.id.clone());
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
            detach(s, shown_now(s), Some(rule.clone()), then)
        }));
    }
    if x.route.is_some() {
        menu = menu.item(act("Make an eval…", "conversation-eval", at(open_eval)));
    }
    menu = menu.separator().item(context::copy("Copy conversation ID", "conversation-copy-id", x.conversation.id.clone()));
    if !x.conversation.first_prompt.trim().is_empty() {
        menu = menu.item(context::copy("Copy first message", "conversation-copy-prompt", x.conversation.first_prompt.clone()));
    }
    Some(menu)
}

/// The right-click menu of the conversation rule `rule` names, which the gateway has no row
/// for: Open, Detach and its id. Nothing in it attaches, and there is nothing said to make an
/// eval of or copy. `None` once the connection shown no longer lists it.
pub fn unseen_menu(s: &State, rule: &str, menu: Menu) -> Option<Menu> {
    let x = unseen_row(s, rule)?;
    let (open, rule) = (rule.to_owned(), rule.to_owned());
    let menu = menu.item(act("Open", "conversation-open", move |s| select_unseen(s, &open))).item(act("Detach environment", "conversation-detach", move |s| {
        let then = Fallback::of(s).detached().to_owned();
        detach(s, shown_now(s), Some(rule.clone()), then)
    }));
    Some(menu.separator().item(context::copy("Copy conversation ID", "conversation-copy-id", x.id.clone())))
}

fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

/// The level of a conversation the gateway has no row for: the web its own environment gives it,
/// Detach, and why there is nothing else. Detach removes that rule by its id. Nothing here
/// attaches; it can be changed once the conversation is seen again.
pub(super) fn unseen_level(s: &State, k: &Kit, mut body: El, connection: &str, x: &UnseenConversation) -> El {
    let say = Unseen::of(x);
    let crumbs = vec![Crumb::link(connection.to_owned(), |s: &mut State| leave_conversation(s)), Crumb::here(say.title)];
    body = body
        .child(row().key("conversation-head").w_full().gap(8.0).items_center().child(col().grow(1.0).shrink().w(0.0).child(ui::breadcrumb(s, k, "conversation-crumbs", crumbs))))
        .child(row().w_full().gap(8.0).items_center().child(ui::mono(k, x.id.clone()).selectable(true).shrink().truncate()).child(ui::faint(k, say.note).shrink().truncate()));
    if let Some(m) = message(s, k) {
        body = body.child(m);
    }
    let rule = x.rule.id.clone();
    let button = Button::new("Detach")
        .variant(ButtonVariant::Ghost)
        .on_press(move |s: &mut State| {
            let then = Fallback::of(s).detached().to_owned();
            detach(s, shown_now(s), Some(rule.clone()), then)
        })
        .build(k)
        .key("own-detach");
    let head = row().w_full().gap(8.0).items_center().child(ui::title(k, "Web")).child(ui::spacer()).child(button);
    let web = ui::panel(k).key("conversation-web").child(head).child(reading(k, "Reads", Some(&x.rule), "its own").key("own-current"));
    body.child(web).child(ui::faint(k, say.why).wrap().key("conversation-unseen"))
}

/// A conversation, a level under its connection: the web it reads, what it said or fetched, and
/// "Make an eval…".
pub(super) fn conversation_level(s: &State, k: &Kit, layer: &mut Vec<El>, mut body: El, connection: &str, x: &ConversationRow) -> El {
    let c = &s.connections;
    let every = connection == EVERY_CLIENT;
    let crumbs = vec![Crumb::link(if every { "Default".to_owned() } else { connection.to_owned() }, |s: &mut State| leave_conversation(s)), Crumb::here(ui::clip(&prompt_of(x), 80))];
    let own_rule = x.route.as_ref().filter(|_| x.own_rule()).map(|r| r.rule.id.clone());
    let can_eval = x.route.is_some();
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
        .child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(ui::mono(k, x.conversation.id.clone()).selectable(true).shrink().truncate())
                .child(ui::faint(k, client_line(&x.conversation)).shrink().truncate().key("conversation-client")),
        );
    if let Some(m) = message(s, k) {
        body = body.child(m);
    }
    if let Some(unserved) = unserved_of(&x.conversation) {
        body = body.child(ui::warning(k, &unserved.why).key("conversation-unserved"));
    }

    // The web it reads, in the same pattern as the connection's: the tier is the gateway's answer.
    let whence = match x.route.as_ref().map(|r| r.tier) {
        Some(Tier::Conversation) => "its own",
        Some(Tier::Connection) => "from the connection",
        Some(Tier::Default) => "the default for every client",
        None => "",
    };
    let line = reading(k, "Reads", x.route.as_ref().map(|r| &r.rule), whence);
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
        head = head.child(
            Button::new(Fallback::of(s).label())
                .variant(ButtonVariant::Ghost)
                .on_press(move |s: &mut State| {
                    let then = Fallback::of(s).done().to_owned();
                    detach(s, shown_now(s), own_rule.clone(), then)
                })
                .build(k)
                .key("own-detach"),
        );
    }
    let mut web = ui::panel(k).key("conversation-web").child(head).child(line.key("own-current"));
    if c.own_editing {
        web = web.child(web_picker(s, k, layer, Level::Conversation, x.conversation.own_target(), Some(|s: &mut State| seed_own(s))));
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
        eval_dialog(s, k, layer, x.conversation.id.clone());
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
