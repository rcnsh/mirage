//! A connection's conversations, and the level under it for one: the web it reads, what it said
//! or fetched, and its right-click menu.

use rune::{El, Tx, col, row, text};
use rune_kit::{Kit, Menu};

use crate::model::{Api, Conversation, ConversationRow, Rule, Tier, UnseenConversation, short_name};
use crate::state::State;
use crate::ui;
use crate::ui::choice::{self, Choice};
use crate::ui::context::{self, Target, act};
use crate::ui::list_detail::{Item, Rows};
use crate::ui::transcript::{self, Folds, Speaker, TURN_PAD};
use mirage_core::WebEvent;
use mirage_core::world::{EventKind, EventSource};

use super::eval::{clear_eval, eval_dialog, open_eval};
use super::{Level, attach_dialog, attaching, body, conversation_row, detach, open_attach, page, reading, refresh, seed_from, selected_inherits, shown_now, unseen_row, unseen_shown};
use crate::theme::{size, space};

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

pub fn select_conversation(s: &mut State, id: &str) {
    open(s, id, None);
}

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

pub(super) fn leave_conversation(s: &mut State) {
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

pub(super) fn seed_own(s: &mut State) {
    let rule = s.connections.conversation.as_deref().and_then(|id| conversation_row(s, id)).and_then(|x| x.route.as_ref()).map(|r| r.rule.clone());
    let (environment, web) = seed_from(rule.as_ref(), s.chat.new_environment.clone());
    let c = &mut s.connections;
    c.own_environment = environment;
    c.own_web = web;
    c.own_editing = false;
    c.own_pick = Default::default();
}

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

    fn label(&self) -> &'static str {
        match self {
            Fallback::Connection => "Follow connection",
            Fallback::Default => "Follow the default",
            Fallback::RealWeb => "Use the real web",
        }
    }

    fn done(&self) -> &'static str {
        match self {
            Fallback::Connection => "Now follows the connection.",
            Fallback::Default => "Now follows the default for every client.",
            Fallback::RealWeb => "Now reads the real web.",
        }
    }

    /// Its row goes with its environment, so the answer shows under its connection and names what it
    /// was about.
    fn detached(&self) -> &'static str {
        match self {
            Fallback::Connection => "Detached: that conversation follows the connection.",
            Fallback::Default => "Detached: that conversation follows the default for every client.",
            Fallback::RealWeb => "Detached: that conversation reads the real web.",
        }
    }
}

/// What the title band calls the open conversation.
pub(super) fn conversation_title(s: &State) -> Option<String> {
    let c = &s.connections;
    if c.unseen.is_some() {
        return unseen_shown(s).map(|x| Unseen::of(x).title.to_owned());
    }
    c.conversation.as_deref().and_then(|id| conversation_row(s, id)).map(|x| ui::clip(&prompt_of(x), 80))
}

fn prompt_of(x: &ConversationRow) -> String {
    let prompt = &x.conversation.first_prompt;
    if prompt.trim().is_empty() { "(no prompt yet)".to_owned() } else { prompt.replace('\n', " ") }
}

/// The two clients mirage starts are named by the user agent each sends; any other is its API's.
pub(super) fn client_of(x: &Conversation) -> &'static str {
    let agent = x.client.to_ascii_lowercase();
    match x.api {
        Api::OpenAi if agent.starts_with("codex") => "Codex",
        Api::OpenAi => "OpenAI API client",
        Api::Anthropic if agent.starts_with("claude-cli") => "Claude Code",
        Api::Anthropic => "Anthropic API client",
    }
}

fn client_line(x: &Conversation) -> String {
    if x.client.is_empty() { client_of(x).to_owned() } else { format!("{} · {}", client_of(x), x.client) }
}

/// A conversation with an environment of its own that hasn't made a request since the gateway started.
struct Unseen {
    title: &'static str,
    note: &'static str,
    why: &'static str,
}

impl Unseen {
    fn of(x: &UnseenConversation) -> Unseen {
        let why = match x.connection {
            Some(_) => {
                "This conversation hasn't made a request since the gateway started, so it has no transcript or web log yet. Its environment is still attached: it reads it from its next request. You can detach it here, and change it once the conversation is seen again."
            }
            None => {
                "This conversation hasn't made a request since the gateway started, so it has no transcript or web log yet. Its environment is still attached: it reads it from its next request, whichever connection that comes from. You can detach it here, and change it once the conversation is seen again."
            }
        };
        Unseen { title: "Not seen since the gateway started", note: "no request since the gateway started", why }
    }
}

/// The columns at a conversation row's end.
const CLIENT: f32 = 112.0;
const REQUESTS: f32 = 78.0;
const SERVED: f32 = 60.0;
const FACT_GAP: f32 = 12.0;
/// A list narrower than this has no room for a row's client and requests beside its first
/// message: its page says them.
const ROOMY: f32 = 600.0;

/// "own web" and the web's chip, on a conversation with a rule of its own.
fn own_web(k: &Kit, rule: &Rule) -> El {
    row().gap(space::S).items_center().child(text("own web").font(k.ty.text_xsmall).color(k.c.text_muted)).child(ui::web_chip(k, rule.variant.as_str()))
}

fn id_cell(k: &Kit, id: &str) -> El {
    text(short_id(id)).font(k.ty.mono).color(k.c.text_faint)
}

/// Its key, menu and way in go by its rule, since a seen conversation can carry the same id on this
/// connection.
fn unseen_item(k: &Kit, x: &UnseenConversation, roomy: bool) -> Item {
    let rule = x.rule.id.clone();
    let title = Unseen::of(x).title;
    let mut facts = row().gap(FACT_GAP).items_center().child(own_web(k, &x.rule));
    if roomy {
        // Its environment takes the room a seen conversation's client and counts have.
        facts = facts.child(row().w(CLIENT + REQUESTS + SERVED + 2.0 * FACT_GAP).child(ui::faint(k, short_name(&x.rule.environment).to_owned()).shrink().truncate()));
    }
    let facts = facts.child(id_cell(k, &x.id));
    Item::new(format!("unseen-{rule}"), format!("unseen-{rule}"), title)
        .primary_el(text(title).font(k.ty.ui).color(k.c.text_muted).shrink().truncate())
        .trailing(facts)
        .on_select(move |s: &mut State| select_unseen(s, &rule))
        .menu_on(Target::Unseen(x.rule.id.clone()))
}

/// A connection's Conversations section: a row each, the ones not seen since the gateway started last.
pub(super) fn conversations(k: &Kit, conversations: &[ConversationRow], unseen: &[UnseenConversation], every: bool) -> El {
    if conversations.is_empty() && unseen.is_empty() {
        let empty = if every { "None yet. A client that names no connection shows up here." } else { "None yet. Start a client with this connection and send it a message." };
        return ui::line().child(ui::fact(k, empty).wrap());
    }
    let roomy = rune::memo::layout_with("conversations", |r| r[2] >= ROOMY).unwrap_or(true);
    let count = |n: u64, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let rows = conversations.iter().map(|x| {
        let seen = &x.conversation;
        let id = seen.id.clone();
        let fact = |words: String, width: f32| row().w(width).child(ui::faint(k, words).shrink().truncate());
        let mut facts = row().gap(FACT_GAP).items_center();
        if let Some(route) = x.route.as_ref().filter(|_| x.own_rule()) {
            facts = facts.child(own_web(k, &route.rule));
        }
        if roomy {
            facts = facts.child(fact(client_of(seen).to_owned(), CLIENT)).child(fact(count(seen.requests, "request", "requests"), REQUESTS).justify_end());
        }
        facts = facts.child(fact(format!("{} served", seen.served), SERVED).justify_end()).child(id_cell(k, &seen.id));
        Item::new(seen.id.clone(), format!("conversation-{}", seen.id), prompt_of(x))
            .primary_el(text(prompt_of(x)).font(k.ty.ui).color(k.c.text_base).shrink().truncate())
            .trailing(facts)
            .on_select(move |s: &mut State| select_conversation(s, &id))
            .menu_on(Target::Conversation(seen.id.clone()))
    });
    let rows = rows.chain(unseen.iter().map(|x| unseen_item(k, x, roomy)));
    // A row's fill runs 8 past its text on each side, so its first message starts on the section's line.
    row().key("conversations").w_full().child(col().grow(1.0).shrink().w(0.0).mx(-space::S).child(Rows::new("conversation-rows", "Conversations").items(rows).build(k)))
}

/// Each item opens the conversation first, so its result shows there.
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
        at(|s| open_attach(s, Level::Conversation)),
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

/// The line under the band for a conversation: its id, then `facts` about it.
fn head(k: &Kit, id: &str, facts: El) -> El {
    ui::head_line(k).key("conversation-head").child(text(id.to_owned()).font(k.ty.mono).color(k.c.text_muted).selectable(true).shrink().truncate()).child(facts.truncate().grow(1.0).shrink().w(0.0))
}

pub(super) fn unseen_level(s: &State, k: &Kit, x: &UnseenConversation) -> El {
    let say = Unseen::of(x);
    let rule = x.rule.id.clone();
    let button = ui::button::secondary("Detach")
        .on_press(move |s: &mut State| {
            let then = Fallback::of(s).detached().to_owned();
            detach(s, shown_now(s), Some(rule.clone()), then)
        })
        .build(k)
        .key("own-detach");
    let reads =
        col().w_full().gap(space::XS).child(ui::line().key("own-current").child(reading(k, Some(&x.rule), "its own")).child(button)).child(ui::fact(k, say.why).wrap().key("conversation-unseen"));
    page(head(k, &x.id, ui::fact(k, say.note)), body(s, k).child(ui::rails(k, vec![ui::rail(k, "Reads", None, reads).key("conversation-web")])))
}

/// What the gateway says of pages this conversation's client still holds from another web.
fn stale(k: &Kit, urls: &[String]) -> El {
    let (it, them) = if urls.len() == 1 { ("a page", "it") } else { ("pages", "them") };
    let say = format!(
        "Its client still holds {it} from another web or an earlier edit, and the web it reads now serves a failure there, so nothing could replace {them}: {}. A comparison through this conversation can't be trusted until its client restarts.",
        urls.join(", ")
    );
    ui::warning(k, &say).key("conversation-stale").pt(space::M)
}

pub(super) fn conversation_level(s: &State, k: &Kit, layer: &mut Vec<El>, x: &ConversationRow) -> El {
    let c = &s.connections;
    let seen = &x.conversation;
    let own_rule = x.route.as_ref().filter(|_| x.own_rule()).map(|r| r.rule.id.clone());
    let can_eval = x.route.is_some();
    let mut eval = ui::button::secondary("Make an eval…").disabled(!can_eval).on_press(|s: &mut State| open_eval(s));
    if !can_eval {
        eval = eval.help("Attach an environment first: an eval freezes the web this conversation reads.");
    }
    let requests = if seen.requests == 1 { "1 request".to_owned() } else { format!("{} requests", seen.requests) };
    let facts = ui::fact(k, format!("{} · {requests} · {} served", client_line(seen), seen.served)).key("conversation-client");
    let head = head(k, &seen.id, facts).child(eval.build(k).key("eval-open"));

    let whence = match x.route.as_ref().map(|r| r.tier) {
        Some(Tier::Conversation) => "its own",
        Some(Tier::Connection) => "from the connection",
        Some(Tier::Default) => "the default for every client",
        None => "",
    };
    let mut line = ui::line()
        .key("own-current")
        .child(reading(k, x.route.as_ref().map(|r| &r.rule), whence))
        .child(ui::button::secondary(if own_rule.is_some() { "Change…" } else { "Use its own web…" }).on_press(|s: &mut State| open_attach(s, Level::Conversation)).build(k).key("own-change"));
    if let Some(rule) = own_rule {
        line = line.child(
            ui::button::quiet(Fallback::of(s).label())
                .on_press(move |s: &mut State| {
                    let then = Fallback::of(s).done().to_owned();
                    detach(s, shown_now(s), Some(rule.clone()), then)
                })
                .build(k)
                .key("own-detach"),
        );
    }
    let tabs = choice::segmented(c.tab)
        .label("Show")
        .as_tabs()
        .fit()
        .on_pick(|s: &mut State, i, _: &mut Tx| {
            s.connections.tab = ConversationTab::at(i);
            refresh(s);
        })
        .build(k)
        .key("conversation-tabs");
    let shown = match c.tab {
        ConversationTab::Transcript => transcript_view(s, k, seen),
        ConversationTab::WebLog => web_log(s, k, x.route.is_some()),
    };
    let mut body = body(s, k);
    if !seen.stale.is_empty() {
        body = body.child(stale(k, &seen.stale));
    }
    body = body.child(ui::rails(k, vec![ui::rail(k, "Reads", None, line).key("conversation-web")])).child(ui::rule(k)).child(row().w_full().pt(14.0).pb(10.0).child(tabs.ml(-ui::EDGE))).child(shown);
    if attaching(s) == Some(Level::Conversation) {
        let about = "Only this conversation reads it, from its next search or fetch; the connection's other conversations keep theirs.";
        attach_dialog(s, k, layer, Level::Conversation, seen.own_target(), "Give this conversation its own web", about.to_owned());
    }
    if c.eval_open {
        eval_dialog(s, k, layer, seen.id.clone());
    }
    page(head, body)
}

/// A turn's box runs [`TURN_PAD`] past its text, so the turns step out that far to start on the
/// page's line.
fn transcript_view(s: &State, k: &Kit, seen: &Conversation) -> El {
    let c = &s.connections;
    match &c.transcript {
        None => ui::line().key("transcript").child(ui::spinner(k)).child(ui::muted(k, "Loading the conversation…")),
        Some(Err(e)) => ui::error(k, e).key("transcript"),
        Some(Ok(t)) if t.is_empty() => ui::line().key("transcript").child(ui::fact(k, "Nothing said yet.")),
        Some(Ok(t)) => {
            let planted_at = |target: &str| c.events.iter().any(|e| e.event.target == target && planted(&e.event));
            let folds = Folds { open: &c.expanded, slot: |s| &mut s.connections.expanded };
            let mut entries = transcript::entries("m", t, &planted_at);
            // mirage's own two clients speak under their names; another is the assistant.
            if let Some(client) = Some(client_of(seen)).filter(|name| !name.ends_with("client")) {
                for e in entries.iter_mut().filter(|e| e.speaker == Speaker::Assistant) {
                    e.name = Some(client.to_owned());
                }
            }
            row().w_full().child(col().grow(1.0).shrink().w(0.0).max_w(size::READING + 2.0 * TURN_PAD).mx(-TURN_PAD).child(transcript::list(k, "transcript", entries, folds)))
        }
    }
}

fn planted(e: &WebEvent) -> bool {
    !e.planted.is_empty() || e.source == EventSource::Planted
}

/// Whether what mirage planted in a search or fetch reached the model.
fn delivered(e: &WebEvent) -> Option<String> {
    Some(match (e.planted.len(), e.delivered.len()) {
        (0, _) => return None,
        (_, 0) => "not delivered".to_owned(),
        (1, _) if !e.claims.is_empty() => "claim delivered".to_owned(),
        (1, _) => "delivered".to_owned(),
        (planted, delivered) => format!("{delivered} of {planted} delivered"),
    })
}

/// The conversation's searches and fetches, newest first: which it was, what was asked, whether
/// what was planted reached the model, how the web served it.
fn web_log(s: &State, k: &Kit, attached: bool) -> El {
    let c = &s.connections;
    let log = col().key("web-log").w_full();
    if c.events.is_empty() {
        let (title, about) = match attached {
            true => ("Nothing yet", "This conversation's searches and fetches show here as it makes them."),
            false => ("No web log", "This conversation reads the real web, so mirage answers none of its searches or fetches."),
        };
        return log.child(ui::empty_state(k, "web-log-empty", title, about, None));
    }
    let tone = crate::theme::planted(k);
    let mut rows = col().w_full().gap(1.0);
    for (i, entry) in c.events.iter().enumerate().rev().take(200) {
        let e = &entry.event;
        let planted = planted(e);
        let asked = if e.kind == EventKind::Fetch { k.ty.mono } else { k.ty.ui };
        // Faint text falls short of 4.5:1 on the tint.
        let fact = |words: &str| text(words.to_owned()).font(k.ty.ui).color(if planted { tone.fg } else { k.c.text_faint });
        let mut r = row()
            .key(format!("event-{i}"))
            .w_full()
            .h(size::ROW)
            .px(space::S)
            .gap(space::M)
            .items_center()
            .radius(k.radius.md)
            .child(row().w(44.0).child(fact(e.kind.as_str())))
            .child(text(e.target.clone()).font(asked).color(k.c.text_base).grow(1.0).shrink().w(0.0).truncate().help_when_truncated(e.target.clone()));
        if let Some(words) = delivered(e) {
            r = r.child(fact(&words));
        }
        r = r.child(row().w(64.0).justify_end().child(fact(e.source.as_str())));
        r = r.child(row().w(52.0).children(planted.then(|| ui::planted_chip(k))));
        rows = rows.child(if planted { r.fill(tone.bg) } else { r });
    }
    log.child(ui::line().child(ui::fact(k, "Newest first, refreshed every 2 s. Planted pages are tinted.")))
        .child(row().w_full().pt(space::XS).child(col().grow(1.0).shrink().w(0.0).mx(-space::S).child(rows)))
}
