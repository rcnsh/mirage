//! Connections: the clients on the gateway, the environment each one reads, and what its
//! conversations say and fetch.
//!
//! A connection is what a client is launched with (a terminal, a Claude Code command, any client
//! that takes environment variables); its conversations are the sessions inside it. An environment attached to the
//! connection applies to all of them; one attached to a conversation applies to it alone.
//!
//! The detail has two levels. A connection: its environment, how to connect a client, and its
//! conversations. A conversation (one picked from that list, under a breadcrumb back): the web it
//! reads, its transcript or web log, and "Make an eval…". The forms on each level are seeded from
//! what is selected when it is selected, so nothing typed or picked for one shows under another.

use rune::{El, ScrollSpec, Tx, col, row, text};
use rune_kit::{BadgeVariant, Button, ButtonVariant, Dialog, Kit, Menu, MenuItem, MenuState, SegmentedControl, Select, SelectAppearance, TextInput};

use crate::backend::gateway::Phase;
use crate::model::*;
use crate::state::{ConnectionsScreen, EVERY_CLIENT, State};
use crate::ui;
use crate::ui::choice::{self, Choice};
use crate::ui::context::{self, Target, act};
use crate::ui::list_detail::{Item, ListDetail, Rows};
use crate::ui::transcript::{self, Folds};
use crate::ui::{Crumb, field};
use mirage_core::world::EventSource;
use mirage_core::{Variant, WebEvent};

/// The clients the setup panel has a recipe for, each with only what that client needs.
pub const CLIENTS: [&str; 4] = ["Claude Code", "Terminal", "API / SDK", "Any client"];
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

/// How an eval made from a conversation asks: replaying the conversation so far, or its last
/// message fresh.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EvalHistory {
    #[default]
    Replay,
    LastMessage,
}

impl Choice for EvalHistory {
    const ALL: &'static [EvalHistory] = &[EvalHistory::Replay, EvalHistory::LastMessage];

    fn label(self) -> &'static str {
        match self {
            EvalHistory::Replay => "Replay the conversation",
            EvalHistory::LastMessage => "Last message only",
        }
    }
}
/// How long a Copy button reads "Copied", in ticks (seconds).
const COPIED_TICKS: u64 = 2;

/// Reads the gateway's lists, and the conversation shown (its web log, and its transcript while
/// that tab shows). One call takes them all, from one gateway.
pub fn refresh(s: &mut State) {
    follow_gateway(s);
    if s.connections.loading {
        return;
    }
    s.connections.loading = true;
    let (selected, conversation) = (s.connections.selected.clone(), s.connections.conversation.clone());
    let asked = (selected.clone(), conversation.clone());
    let transcript = s.connections.tab == ConversationTab::Transcript;
    let used_before = selected.as_deref().map(|n| conversation_count(s, n));
    s.net(
        move |b| {
            if !b.gateway_info().running() {
                return Ok(None); // the detail says why
            }
            // The status carries the rules, so they aren't asked for again.
            let status = b.gateway_status()?;
            let rules = status.rules.clone();
            let connections = b.connections()?;
            let sessions = b.sessions()?;
            // Only the conversation level shows a web log (and marks planted pages in its transcript).
            let events = match &conversation {
                Some(c) => b.events_for(Some(c))?,
                None => Vec::new(),
            };
            let transcript = conversation.filter(|_| transcript).map(|c| b.transcript(&c).map(|v| crate::model::api_messages(&v)));
            Ok(Some((status, connections, rules, sessions, events, transcript)))
        },
        move |s, _, r| {
            let c = &mut s.connections;
            c.loading = false;
            // The selection changed while this ran (a click, a removal): its transcript and log
            // are another conversation's, so ask again for what is shown now.
            if (c.selected.clone(), c.conversation.clone()) != asked {
                refresh(s);
                return;
            }
            match r {
                Ok(None) => {
                    c.status = None;
                    c.connections.clear();
                    c.rules.clear();
                    c.everyone = None;
                    c.loose.clear();
                    c.events.clear();
                    c.error = None;
                }
                Ok(Some((status, connections, rules, sessions, events, transcript))) => {
                    c.status = Some(status);
                    c.connections = connections;
                    c.everyone = rules.iter().find(|r| r.session.is_none() && r.owner.is_none()).cloned();
                    c.rules = rules;
                    c.loose = sessions.into_iter().filter(|x| x.session.connection.is_none()).collect();
                    c.events = events;
                    if transcript.is_some() {
                        c.transcript = transcript;
                    }
                    c.error = None;
                    if c.selected.is_none() {
                        let first = c.connections.first().map_or_else(|| EVERY_CLIENT.to_owned(), |x| x.name.clone());
                        shown(s, &first);
                    } else if let (Some(name), Some(0)) = (s.connections.selected.clone(), used_before)
                        && conversation_count(s, &name) > 0
                    {
                        // Its first client just arrived: the conversations come first now.
                        s.connections.setup_folded = true;
                    }
                }
                Err(e) => c.error = Some(e),
            }
            // A conversation the gateway no longer lists (it restarted, or moved) is closed, so
            // its transcript isn't asked for again and its eval form doesn't linger.
            if let Some(id) = s.connections.conversation.clone()
                && s.connections.status.is_some()
                && !conversations_of(s).iter().any(|x| x.session.id == id)
            {
                leave_conversation_state(s);
            }
        },
    );
}

/// How many conversations connection `name` has had.
fn conversation_count(s: &State, name: &str) -> usize {
    let c = &s.connections;
    if name == EVERY_CLIENT { c.loose.len() } else { c.connections.iter().find(|x| x.name == name).map_or(0, |x| x.conversations.len()) }
}

/// The setup names the gateway's port (and its proxy's): when the gateway moved or stopped, the
/// one shown is out of date, so it goes and is asked for again.
fn follow_gateway(s: &mut State) {
    let now = (s.gw.port, s.gw.proxy_port, s.gw.running());
    let c = &mut s.connections;
    if c.setup_gateway == Some(now) {
        return;
    }
    let first = c.setup_gateway.is_none();
    c.setup_gateway = Some(now);
    if !first && c.selected.is_some() {
        load_setup(s);
    }
}

/// Shows connection `name` ([`EVERY_CLIENT`] for clients with none), at the connection level.
pub fn select(s: &mut State, name: &str) {
    shown(s, name);
    refresh(s);
}

/// Puts connection `name` on screen, with its own forms and setup, without asking the gateway
/// for its lists.
fn shown(s: &mut State, name: &str) {
    let c = &mut s.connections;
    c.selected = Some(name.to_owned());
    c.actions = MenuState::default();
    c.message = None;
    c.made_eval = None;
    leave_conversation_state(s);
    // A connection a client has used shows its conversations first, and its setup a click away.
    s.connections.setup_folded = conversation_count(s, name) > 0;
    seed_attach(s);
    load_setup(s);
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

fn leave_conversation_state(s: &mut State) {
    let c = &mut s.connections;
    c.conversation = None;
    c.transcript = None;
    c.expanded.clear();
    c.events.clear();
    c.own_editing = false;
    clear_eval(s);
}

fn clear_eval(s: &mut State) {
    let c = &mut s.connections;
    c.eval_open = false;
    c.eval_gen.bump();
    c.eval_error = None;
    c.eval_history = EvalHistory::Replay;
    for f in [&mut c.eval_name, &mut c.eval_claim, &mut c.eval_truth] {
        *f = rune::TextEdit::new("");
    }
}

/// The picker's choice as a rule says it: its environment's name and web.
fn seed_from(rule: Option<&Rule>, fallback: Option<String>) -> (Option<String>, Variant) {
    match rule {
        Some(r) => (Some(short_name(&r.environment).to_owned()), r.variant),
        None => (fallback, Variant::Tampered),
    }
}

/// The connection's Attach picker starts at what the connection reads now.
fn seed_attach(s: &mut State) {
    let rule = selected_rule(s).or_else(|| s.connections.everyone.clone());
    let (environment, web) = seed_from(rule.as_ref(), s.chat.new_environment.clone());
    let c = &mut s.connections;
    c.attach_environment = environment;
    c.attach_web = web;
    c.attach_editing = false;
    c.attach_pick = Default::default();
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

/// The rule attached to the selected connection itself (for "Default", every client's).
fn selected_rule(s: &State) -> Option<Rule> {
    let c = &s.connections;
    let name = c.selected.as_deref()?;
    if name == EVERY_CLIENT {
        return c.everyone.clone();
    }
    c.connections.iter().find(|x| x.name == name).and_then(|x| x.rule.clone())
}

fn conversations_of(s: &State) -> Vec<SessionRow> {
    let c = &s.connections;
    match c.selected.as_deref() {
        Some(EVERY_CLIENT) => c.loose.clone(),
        Some(name) => c.connections.iter().find(|x| x.name == name).map(|x| x.conversations.clone()).unwrap_or_default(),
        None => Vec::new(),
    }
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

/// Asks for the selected connection's setup, dropping the one shown: Copy waits for it, so it
/// never copies another connection's lines or an old port.
fn load_setup(s: &mut State) {
    s.connections.setup_for.bump();
    s.connections.setup = None;
    let Some(name) = s.connections.selected.clone().filter(|n| n != EVERY_CLIENT) else {
        return;
    };
    s.net_for(|s| s.connections.setup_for, move |b| b.client_setup(&name), |s, _, r| s.connections.setup = Some(r));
}

fn done(s: &mut State, r: Result<String, String>) {
    s.connections.busy = false;
    if r.is_ok() {
        s.connections.attach_editing = false;
        s.connections.own_editing = false;
    }
    s.connections.made_eval = None;
    s.connections.message = Some(r);
    refresh(s);
}

fn create(s: &mut State) {
    let name = s.connections.new_name.text.trim().to_owned();
    if name.is_empty() {
        s.connections.new_error = Some("give the connection a name".into());
        return;
    }
    s.net(
        move |b| b.connection_add(&name).map(|_| name),
        |s, _, r| match r {
            Ok(name) => {
                s.connections.new_name = rune::TextEdit::new("");
                s.connections.new_open = false;
                select(s, &name);
                s.connections.message = Some(Ok(format!("Made {name}. Start a client with it below.")));
            }
            Err(e) => {
                s.connections.new_error = Some(e);
                s.connections.new_open = true;
            }
        },
    );
}

fn remove(s: &mut State, name: String) {
    s.net(
        move |b| b.connection_remove(&name).map(|_| name),
        // The row leaving the list is the confirmation: a banner would land on whichever
        // connection shows next and read as news about that one. A failure goes to the app's
        // notice for the same reason, since the row may not be the one on screen.
        |s, tx, r| {
            match r {
                Ok(name) if s.connections.selected.as_deref() == Some(name.as_str()) => {
                    s.connections.selected = None;
                    s.connections.message = None;
                    leave_conversation_state(s);
                }
                Ok(_) => {}
                Err(e) => s.show_notice(tx, format!("Couldn't remove the connection: {e}")),
            }
            refresh(s);
        },
    );
}

/// Attach `environment` (a name) on `web` to `target` (a connection or conversation; `None`: everyone).
fn attach(s: &mut State, environment: Option<String>, web: Variant, target: Option<String>) {
    let Some(name) = environment else {
        s.connections.message = Some(Err("pick an environment".into()));
        return;
    };
    if s.connections.busy {
        return;
    }
    s.connections.busy = true;
    let path = s.environment_path(&name);
    s.net(move |b| b.arm(&path, web, target.as_deref()).map(|_| format!("{name} ({web} web) attached.")), |s, _, r| done(s, r));
}

/// Detaches `rule`; `then` says what the target reads afterwards.
fn detach(s: &mut State, rule: Option<String>, then: String) {
    let Some(rule) = rule else { return };
    s.net(move |b| b.disarm(Some(&rule)).map(|_| then), |s, _, r| done(s, r));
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

/// What a connection reads once its own rule is gone: the default rule's web, else the real web.
fn connection_falls_back(s: &State, connection: &str) -> String {
    match &s.connections.everyone {
        Some(_) if connection != EVERY_CLIENT => "Detached: it reads the default for every client again.".into(),
        _ => "Detached: the real web again.".into(),
    }
}

fn open_eval(s: &mut State) {
    clear_eval(s);
    s.connections.eval_open = true;
}

fn promote(s: &mut State, session: String) {
    let c = &s.connections;
    let (name, claim, truth, history) = (c.eval_name.text.trim().to_owned(), c.eval_claim.text.trim().to_owned(), c.eval_truth.text.trim().to_owned(), c.eval_history == EvalHistory::Replay);
    if name.is_empty() || claim.is_empty() || truth.is_empty() {
        s.connections.eval_error = Some("an eval needs a name, the false claim and the truth".into());
        return;
    }
    if s.connections.busy {
        return;
    }
    s.connections.busy = true;
    s.connections.eval_error = None;
    let opening = s.connections.eval_gen;
    // Only the form is guarded, not the whole reply (so not `net_for`): an eval made for a dialog
    // since closed still clears `busy`, reloads the library and says it was made.
    s.net(
        move |b| b.promote(&session, &name, &claim, &truth, history),
        move |s, _, r| {
            s.connections.busy = false;
            match r {
                Ok(name) => {
                    // A dialog closed and reopened since holds a newer draft: leave it be.
                    if s.connections.eval_gen == opening {
                        clear_eval(s);
                    }
                    s.load_environments();
                    s.connections.message = Some(Ok(format!("Made the eval {name}, frozen from this conversation's web.")));
                    s.connections.made_eval = Some(name);
                }
                Err(e) => {
                    if s.connections.eval_gen == opening {
                        s.connections.eval_error = Some(e);
                    }
                }
            }
        },
    );
}

/// Opens the Run sheet with the eval just made ticked.
fn run_new_eval(s: &mut State, name: &str) {
    crate::screens::run_sheet::open(s, Some(name));
}

/// Copies `text` and marks `what` (a Copy button's key, or `row:<connection>`) as just copied.
fn copy(s: &mut State, text: String, what: String) {
    // Scenes and tests have no engine, and leave the clipboard alone.
    if s.bridge.is_some() {
        crate::tray::copy(&text);
    }
    s.connections.copied = Some((what, s.tick));
}

/// `what` was copied a moment ago: its button reads "Copied".
fn just_copied(s: &State, what: &str) -> bool {
    s.connections.copied.as_ref().is_some_and(|(w, t)| w == what && s.tick <= t + COPIED_TICKS)
}

/// Copies connection `name`'s setup for client `kind` (an index into [`CLIENTS`]) without
/// selecting it: the right-click and ⋯ menus' Copy items. The connection's row says "Copied".
fn copy_setup(s: &mut State, name: String, kind: usize) {
    let asked = name.clone();
    s.net(
        move |b| b.client_setup(&name),
        move |s, tx, r| match r {
            Ok(x) => {
                let text = match kind {
                    0 => x.claude,
                    1 => x.shell,
                    2 => x.base_url,
                    _ => x.lines,
                };
                copy(s, text, format!("row:{}", x.connection));
            }
            // Not on the detail: it may show another connection.
            Err(e) => s.show_notice(tx, format!("Couldn't copy {asked}'s setup: {e}")),
        },
    );
}

pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let c = &s.connections;
    let conversations = |n: usize| if n == 1 { "1 conversation".to_string() } else { format!("{n} conversations") };
    let mut ld = ListDetail::new("connections", "connection-list").title("Connections").selected(c.selected.as_deref());
    // A connection made while the gateway is down couldn't be used, so New waits for it.
    if s.gw.running() {
        ld = ld.new_action("connection-new", |s: &mut State| {
            s.connections.new_error = None;
            s.connections.new_open = true;
        });
    }
    let entry = |key: String, name: &str, title: String, count: String, rule: Option<&Rule>, inherited: Option<&Rule>| {
        let open = name.to_owned();
        let trailing = if just_copied(s, &format!("row:{name}")) { ui::faint(k, "Copied").key(format!("{key}-copied")) } else { ui::faint(k, count) };
        Item::new(name, key, title).trailing(trailing).secondary_el(environment_tag(k, rule, inherited)).on_select(move |s: &mut State| select(s, &open)).menu_on(Target::Connection(name.to_owned()))
    };
    if !s.gw.running() {
        let ld = ld.empty("Connections show here while the gateway runs.");
        return ld.detail_scrolls("connections-scroll", detail(s, k, layer)).build(k);
    }
    for x in &c.connections {
        ld = ld.item(entry(format!("connection-{}", x.name), &x.name, x.name.clone(), conversations(x.conversations.len()), x.rule.as_ref(), c.everyone.as_ref()));
    }
    ld = ld.item(entry("connection-every-client".into(), EVERY_CLIENT, "Default".into(), conversations(c.loose.len()), c.everyone.as_ref(), None));
    if c.new_open {
        new_dialog(s, k, layer);
    }
    if let Some(name) = &c.removing {
        remove_dialog(s, k, layer, name);
    }
    let detail = detail(s, k, layer);
    ld.detail_scrolls("connections-scroll", detail).build(k)
}

/// The New connection dialog: a name, then Create.
fn new_dialog(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let mut body = col().w_full().gap(8.0).child(
        TextInput::new(&s.connections.new_name)
            .placeholder("name, e.g. research")
            .on_edit(|s: &mut State| &mut s.connections.new_name)
            .on_submit(|s: &mut State, _: &mut Tx| create(s))
            .build(k)
            .key("new-connection-name"),
    );
    if let Some(e) = &s.connections.new_error {
        body = body.child(ui::error(k, e));
    }
    Dialog::new("new-connection-dialog", "New connection")
        .open(true)
        .body_padded(true)
        .width(420.0)
        .fit()
        .description("A named client setup. Start a client with it, and attach an environment to every conversation it has.")
        .child(body)
        .footer(
            row()
                .gap(8.0)
                .child(ui::spacer())
                .child(Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.connections.new_open = false).build(k).key("new-connection-cancel"))
                .child(Button::new("Create").variant(ButtonVariant::Contrast).on_press(|s: &mut State| create(s)).build(k).key("new-connection")),
        )
        .on_close(|s: &mut State| s.connections.new_open = false)
        .build(k, layer);
}

/// Asks before Remove: the connection's conversations, the environments attached to it and to
/// them, and their web logs all go, and none of it comes back.
fn remove_dialog(s: &State, k: &Kit, layer: &mut Vec<El>, name: &str) {
    let c = &s.connections;
    let conversations = c.connections.iter().find(|x| x.name == name).map(|x| x.conversations.clone()).unwrap_or_default();
    let own = conversations.iter().filter(|x| x.rule.is_some()).count();
    let attached = c.connections.iter().find(|x| x.name == name).is_some_and(|x| x.rule.is_some());
    let mut goes = vec![match conversations.len() {
        0 => "It has no conversations yet.".to_owned(),
        1 => "Its conversation and that conversation's web log go with it.".to_owned(),
        n => format!("Its {n} conversations and their web logs go with it."),
    }];
    if attached || own > 0 {
        goes.push("So do the environments attached to it and to its conversations (the environments stay in the library).".to_owned());
    }
    goes.push("A client still started with it makes it again, empty, on its next request.".to_owned());
    let gone = name.to_owned();
    Dialog::new("remove-connection-dialog", format!("Remove {name}?"))
        .open(true)
        .body_padded(true)
        .width(440.0)
        .fit()
        .description(goes.join(" "))
        .footer(
            row()
                .gap(8.0)
                .child(ui::spacer())
                .child(Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.connections.removing = None).build(k).key("remove-connection-cancel"))
                .child(
                    Button::new("Remove")
                        .variant(ButtonVariant::Danger)
                        .on_press(move |s: &mut State| {
                            s.connections.removing = None;
                            remove(s, gone.clone())
                        })
                        .build(k)
                        .key("remove-connection-confirm"),
                ),
        )
        .on_close(|s: &mut State| s.connections.removing = None)
        .build(k, layer);
}

fn environment_tag(k: &Kit, rule: Option<&Rule>, inherited: Option<&Rule>) -> El {
    match (rule, inherited) {
        (Some(r), _) => row().gap(6.0).items_center().child(ui::web_badge(k, r.variant.as_str())).child(ui::faint(k, short_name(&r.environment).to_owned()).shrink().truncate()),
        (None, Some(r)) => row().gap(6.0).items_center().child(ui::web_badge(k, r.variant.as_str())).child(ui::faint(k, format!("{} · default", short_name(&r.environment))).shrink().truncate()),
        (None, None) => ui::faint(k, "real web"),
    }
}

/// The actions on a connection, for its right-click menu (`prefix` "") and its header's ⋯ menu
/// (`prefix` "actions-"). "Default" (every client's rule) gets only Detach: it has no setup to
/// copy and can't be removed. `close` closes whichever menu it is.
fn connection_actions(mut menu: Menu, prefix: &str, name: &str, rule: Option<&Rule>, close: fn(&mut State)) -> Menu {
    let every = name == EVERY_CLIENT;
    if !every {
        for (kind, (key, label)) in
            [("copy-claude", "Copy Claude Code command"), ("copy-shell", "Copy terminal command"), ("copy-url", "Copy base URL"), ("copy-vars", "Copy variables")].into_iter().enumerate()
        {
            let name = name.to_owned();
            menu = menu.item(MenuItem::new(label).key(format!("{prefix}{key}")).on_select(move |s: &mut State| {
                close(s);
                copy_setup(s, name.clone(), kind)
            }));
        }
        let copied = name.to_owned();
        menu = menu.item(MenuItem::new("Copy name").key(format!("{prefix}copy-name")).on_select(move |s: &mut State| {
            close(s);
            copy(s, copied.clone(), format!("row:{copied}"))
        }));
    }
    if let Some(r) = rule {
        let id = r.id.clone();
        let label = if every { "Detach the default environment" } else { "Detach environment" };
        let menu_name = name.to_owned();
        menu = menu.separator().item(MenuItem::new(label).key(format!("{prefix}connection-detach")).on_select(move |s: &mut State| {
            close(s);
            let then = connection_falls_back(s, &menu_name);
            detach(s, Some(id.clone()), then)
        }));
    }
    if !every {
        let gone = name.to_owned();
        menu = menu.separator().item(MenuItem::new("Remove…").key(format!("{prefix}connection-remove")).danger(true).on_select(move |s: &mut State| {
            close(s);
            s.connections.removing = Some(gone.clone());
        }));
    }
    menu
}

/// A connection's right-click menu: Open, then the actions its ⋯ menu has. `None` once the
/// connection has gone.
pub fn connection_menu(s: &State, name: &str, menu: Menu) -> Option<Menu> {
    let c = &s.connections;
    let rule = if name == EVERY_CLIENT { c.everyone.clone() } else { c.connections.iter().find(|x| x.name == name)?.rule.clone() };
    let open = name.to_owned();
    Some(connection_actions(menu.item(act("Open", "connection-open", move |s| select(s, &open))), &context::key(""), name, rule.as_ref(), |s| s.menu = None))
}

fn message(s: &State, k: &Kit) -> Option<El> {
    let c = &s.connections;
    let m = c.message.as_ref()?;
    Some(match m {
        Ok(t) => {
            let mut r = row().key("connection-message").w_full().gap(8.0).items_center().child(col().grow(1.0).shrink().w(0.0).child(ui::ok(k, t)));
            if let Some(name) = c.made_eval.clone() {
                r = r.child(Button::new("Run it…").variant(ButtonVariant::Neutral).on_press(move |s: &mut State| run_new_eval(s, &name)).build(k).key("eval-run"));
            }
            r
        }
        Err(e) => ui::error(k, e).key("connection-message"),
    })
}

fn detail(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let c = &s.connections;
    let mut body = col().key("connection-detail").w_full().padding(16.0).gap(14.0);
    if !s.gw.running() {
        return body.child(gateway_down(s, k));
    }
    if let Some(e) = &c.error {
        body = body.child(ui::error(k, e));
    }
    let Some(selected) = c.selected.clone() else {
        return body.child(ui::muted(k, "Pick a connection on the left, or make one."));
    };
    let conversations = conversations_of(s);
    if let Some(id) = c.conversation.clone()
        && let Some(x) = conversations.iter().find(|x| x.session.id == id)
    {
        return conversation_level(s, k, layer, body, &selected, x);
    }
    let every = selected == EVERY_CLIENT;
    let rule = selected_rule(s);

    let mut head = row().w_full().gap(8.0).items_center().child(ui::title(k, if every { "Default".to_owned() } else { selected.clone() }).shrink().truncate());
    head = head.child(ui::spacer());
    if let Some(st) = &c.status {
        head = head.child(ui::faint(k, format!("upstream {}", st.upstream)).shrink().truncate());
    }
    if !every || rule.is_some() {
        // A regular button (24 points tall), at least as wide, so it is easy to hit.
        let trigger = Button::new("⋯").variant(ButtonVariant::GhostMuted).help("More actions").build(k).label("More actions").min_w(28.0);
        let close: fn(&mut State) = |s| s.connections.actions = MenuState::default();
        let menu = Menu::new("connection-actions").trigger(trigger).open_state(&c.actions, |s: &mut State| &mut s.connections.actions);
        head = head.child(connection_actions(menu, "actions-", &selected, rule.as_ref(), close).build(k, layer));
    }
    body = body.child(head.key("connection-head"));
    if let Some(m) = message(s, k) {
        body = body.child(m);
    }
    let inherited = if every { None } else { c.everyone.as_ref() };
    body = body.child(environment_panel(s, k, layer, rule.as_ref(), inherited, (!every).then(|| selected.clone())));
    if !every {
        body = body.child(setup_panel(s, k, &conversations));
    }
    body.child(conversations_panel(s, k, &conversations, every))
}

/// The detail while the gateway isn't running: why, and the way to fix it.
fn gateway_down(s: &State, k: &Kit) -> El {
    let (head, why, action) = match &s.gw.phase {
        Phase::Failed(why) => ("The gateway isn't running", ui::sentence(why) + ".", Some("Retry")),
        Phase::Paused => ("The gateway is paused", "Clients pointed at it get no answer until you resume it.".to_owned(), Some("Resume")),
        Phase::Starting | Phase::Running => ("The gateway is starting", "Connections show here once it listens.".to_owned(), None),
    };
    let mut buttons = row().w_full().gap(8.0).items_center();
    if let Some(label) = action {
        buttons = buttons.child(Button::new(label).variant(ButtonVariant::Contrast).on_press(|s: &mut State| crate::app::resume_gateway(s)).build(k).key("gateway-retry"));
    }
    if matches!(s.gw.phase, Phase::Failed(_)) {
        buttons = buttons.child(
            Button::new("Open Settings")
                .variant(ButtonVariant::Neutral)
                .on_press(|s: &mut State| crate::screens::settings::open(s, crate::screens::settings::Tab::Gateway))
                .build(k)
                .key("gateway-settings"),
        );
    }
    // The fix the bar's info icon gives, said here in full.
    let help = crate::app::gateway_status(s, k).2.unwrap_or_else(|| "Clients can't connect until it runs.".to_owned());
    ui::panel(k).key("gateway-down").child(ui::title(k, head)).child(ui::body(k, why)).child(ui::faint(k, help).wrap()).child(buttons)
}

/// What a web frame says it reads: the environment, its web, and where that comes from.
fn reading(k: &Kit, lead: &str, rule: Option<&Rule>, whence: &str) -> El {
    let mut r = row().w_full().gap(8.0).items_center().child(ui::muted(k, lead.to_owned()));
    match rule {
        Some(rule) => {
            r = r.child(ui::mono(k, short_name(&rule.environment).to_owned()).truncate()).child(ui::web_badge(k, rule.variant.as_str()));
            if !whence.is_empty() {
                r = r.child(ui::faint(k, whence.to_owned()).shrink().truncate());
            }
        }
        None => r = r.child(ui::muted(k, "the real web").shrink().truncate()),
    }
    r
}

/// Which picker: the connection's (keys `attach-*`) or the conversation's own (`own-*`).
#[derive(Clone, Copy)]
enum Level {
    Connection,
    Conversation,
}

impl Level {
    fn prefix(self) -> &'static str {
        match self {
            Level::Connection => "attach",
            Level::Conversation => "own",
        }
    }
    /// The picker's environment, its open state and its web.
    fn slots(self, c: &mut ConnectionsScreen) -> (&mut Option<String>, &mut rune_kit::SelectState, &mut Variant) {
        match self {
            Level::Connection => (&mut c.attach_environment, &mut c.attach_pick, &mut c.attach_web),
            Level::Conversation => (&mut c.own_environment, &mut c.own_pick, &mut c.own_web),
        }
    }
}

/// The picker that changes a web: environment and web, then Attach to `target` (and Cancel,
/// `on_cancel`, when there is something to keep). The same at both levels.
fn web_picker(s: &State, k: &Kit, layer: &mut Vec<El>, level: Level, target: Option<String>, on_cancel: Option<fn(&mut State)>) -> El {
    let prefix = level.prefix();
    let c = &s.connections;
    let (current, pick, web) = match level {
        Level::Connection => (c.attach_environment.clone(), &c.attach_pick, c.attach_web),
        Level::Conversation => (c.own_environment.clone(), &c.own_pick, c.own_web),
    };
    let names = s.environment_names();
    let select = Select::new(format!("{prefix}-environment"), &names)
        .label("Environment")
        .placeholder("Environment")
        .current(current.as_deref())
        .open_state(pick, move |s: &mut State| level.slots(&mut s.connections).1)
        .on_choose(move |s: &mut State, v: &str, _: &mut Tx| *level.slots(&mut s.connections).0 = Some(v.to_owned()))
        .appearance(SelectAppearance::Field)
        .fill()
        .build(k, layer);
    let mut buttons = row().w_full().gap(8.0).items_center().child(ui::spacer());
    if let Some(cancel) = on_cancel {
        buttons = buttons.child(Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(move |s: &mut State| cancel(s)).build(k).key(format!("{prefix}-cancel")));
    }
    let attach_key = match level {
        Level::Connection => "attach".to_owned(),
        Level::Conversation => "own-attach".to_owned(),
    };
    buttons =
        buttons.child(Button::new("Attach").variant(ButtonVariant::Contrast).disabled(c.busy).on_press(move |s: &mut State| attach(s, current.clone(), web, target.clone())).build(k).key(attach_key));
    col()
        .key(format!("{prefix}-picker"))
        .w_full()
        .gap(8.0)
        .child(
            row().w_full().gap(10.0).items_end().child(col().key(format!("{prefix}-environment-field")).grow(1.0).shrink().w(0.0).child(select)).child(
                choice::segmented(web).label("Web").fit().on_pick(move |s: &mut State, i, _: &mut Tx| *level.slots(&mut s.connections).2 = Variant::at(i)).build(k).key(format!("{prefix}-web")),
            ),
        )
        .child(buttons)
}

fn environment_panel(s: &State, k: &Kit, layer: &mut Vec<El>, rule: Option<&Rule>, inherited: Option<&Rule>, target: Option<String>) -> El {
    let c = &s.connections;
    let line = match (rule, inherited) {
        (Some(_), _) => reading(k, "Reads", rule, "attached here"),
        (None, Some(r)) => reading(k, "Reads", Some(r), "the default for every client"),
        (None, None) => reading(k, "Reads", None, ""),
    };
    let rule_id = rule.map(|r| r.id.clone());
    let editing = c.attach_editing || rule.is_none();
    let mut head = row().w_full().gap(8.0).items_center().child(ui::title(k, "Environment")).child(ui::spacer());
    if !editing {
        head = head.child(
            Button::new("Change…")
                .variant(ButtonVariant::Neutral)
                .on_press(|s: &mut State| {
                    seed_attach(s);
                    s.connections.attach_editing = true;
                })
                .build(k)
                .key("attach-change"),
        );
    }
    if rule_id.is_some() {
        head = head.child(
            Button::new("Detach")
                .variant(ButtonVariant::Ghost)
                .on_press(move |s: &mut State| {
                    let then = connection_falls_back(s, s.connections.selected.as_deref().unwrap_or(EVERY_CLIENT));
                    detach(s, rule_id.clone(), then)
                })
                .build(k)
                .key("detach"),
        );
    }
    let mut p = ui::panel(k).key("environment-panel").child(head).child(line.key("attach-current"));
    if editing {
        let cancel: Option<fn(&mut State)> = rule.is_some().then_some(|s: &mut State| seed_attach(s));
        p = p.child(web_picker(s, k, layer, Level::Connection, target, cancel));
    }
    let hint = if c.selected.as_deref() != Some(EVERY_CLIENT) {
        "Applies to every conversation on this connection, from its next search or fetch."
    } else {
        "The default for every client: each connection and conversation without an environment of its own reads this. The conversations below came from clients that name no connection."
    };
    p.child(ui::faint(k, hint).wrap())
}

fn setup_panel(s: &State, k: &Kit, conversations: &[SessionRow]) -> El {
    let c = &s.connections;
    let selected = c.selected.clone().unwrap_or_default();
    let mut head = row().w_full().gap(8.0).items_center().child(ui::title(k, "Connect a client")).child(ui::spacer());
    if !conversations.is_empty() {
        // One key for Show and Hide, so focus stays on the button that changed its word.
        let label = if c.setup_folded { "Show setup" } else { "Hide setup" };
        head = head.child(
            Button::new(label).variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.connections.setup_folded = !s.connections.setup_folded).build(k).expanded(!c.setup_folded).key("setup-toggle"),
        );
    }
    let mut p = ui::panel(k).key("setup-panel").child(head);
    if c.setup_folded && !conversations.is_empty() {
        return p.child(connection_status(k, &selected, conversations));
    }
    p = p.child(SegmentedControl::new(&CLIENTS, Some(c.client_kind)).label("Client").width(None).on_pick(|s: &mut State, i, _: &mut Tx| s.connections.client_kind = i).build(k).key("client-kind"));
    let setup = match &c.setup {
        Some(Ok(x)) if x.connection == selected => x.clone(),
        Some(Err(e)) => return p.child(ui::error(k, e)),
        _ => return p.child(ui::faint(k, "Loading…").key("setup-loading")),
    };
    let (lead, body, note, extra) = match c.client_kind {
        0 => (
            "Run this in a terminal",
            setup.claude.clone(),
            "Each Claude Code conversation shows up under Conversations, and can be given its own environment.",
            Some((
                format!(
                    "Starting Claude Code from another app (the Agent SDK, an editor)? Give it these variables instead, and pass --settings '{{\"skipWebFetchPreflight\": true}}', or, if it can't, set CLAUDE_CONFIG_DIR={} (a Claude home with that setting; give it your credentials as variables).",
                    setup.claude_home
                ),
                setup.claude_vars.clone(),
            )),
        ),
        1 => ("Run this in a terminal, then start any client there", setup.shell.clone(), "Keep that terminal for the client: other tools in it would fetch through mirage's proxy too.", None),
        2 => (
            "Use this as the client's base URL",
            setup.base_url.clone(),
            "ANTHROPIC_BASE_URL, or base_url in an Anthropic SDK; nothing else. The gateway answers the server web_search and web_fetch tools itself. A client that fetches pages itself also needs the proxy: see Any client.",
            None,
        ),
        _ => (
            "Set these in the client's environment",
            setup.lines.clone(),
            "One per line, for an app's settings or a .env file, plus the credentials the client already uses. Claude Code also needs skipWebFetchPreflight: true: pass it with --settings, or set CLAUDE_CONFIG_DIR to the Claude home named under Claude Code.",
            None,
        ),
    };
    let code = |key: &'static str, text: String| {
        col()
            .key(key)
            .w_full()
            .padding(10.0)
            .radius(k.radius.sm)
            .fill(k.c.layer_01)
            .max_h(220.0)
            .scroll(ScrollSpec::default())
            .child(rune::text(text).font(k.ty.mono).color(k.c.text_base).wrap().selectable(true))
    };
    // Each Copy button says "Copied" itself, keyed by what it copies (the client too, so
    // switching clients doesn't carry the word over).
    let copy_button = |label: &str, key: &'static str, text: String| {
        let what = format!("{key}:{}:{}", c.client_kind, setup.connection);
        let label = if just_copied(s, &what) { "Copied".to_owned() } else { label.to_owned() };
        Button::new(label).variant(ButtonVariant::Neutral).on_press(move |s: &mut State| copy(s, text.clone(), what.clone())).build(k).key(key)
    };
    let mut first = col()
        .w_full()
        .gap(6.0)
        .child(row().w_full().gap(8.0).items_center().child(ui::body(k, lead).shrink().grow(1.0)).child(copy_button("Copy", "setup-copy", body.clone())))
        .child(code("setup-text", body))
        .child(ui::faint(k, note).wrap());
    if let Some((say, vars)) = extra {
        first = first.child(row().w_full().gap(8.0).items_center().child(ui::faint(k, say).wrap().shrink().grow(1.0)).child(copy_button("Copy variables", "setup-copy-vars", vars.clone())));
        first = first.child(code("setup-vars", vars));
    }
    p = p.child(step(k, "1", first)).child(step(k, "2", ui::body(k, "Send it any message. Its conversations show up under Conversations.")));
    p.child(connection_status(k, &setup.connection, conversations))
}

/// A numbered step in the setup panel.
fn step(k: &Kit, n: &str, content: El) -> El {
    let badge = col().w(20.0).h(20.0).radius(10.0).border(1.0, k.c.border_weak).items_center().justify_center().child(ui::faint(k, n));
    row().w_full().gap(10.0).items_start().child(badge).child(col().grow(1.0).shrink().w(0.0).child(content))
}

/// Whether a client has used the connection yet: setting one up shouldn't end in a guess.
fn connection_status(k: &Kit, name: &str, conversations: &[SessionRow]) -> El {
    let latest = conversations.iter().max_by(|a, b| a.session.last_seen.total_cmp(&b.session.last_seen));
    let (color, say) = match latest {
        None => (k.c.warning.icon, format!("Waiting for the first request on {name}…")),
        Some(x) => {
            let n = conversations.len();
            let count = if n == 1 { "1 conversation".to_owned() } else { format!("{n} conversations") };
            let client = if x.session.client.is_empty() { String::new() } else { format!(" · latest from {}", x.session.client) };
            (k.c.success.icon, format!("Connected: {count}{client}"))
        }
    };
    row().key("connection-status").w_full().gap(8.0).items_center().child(ui::dot(color)).child(ui::muted(k, say).shrink().truncate())
}

fn prompt_of(x: &SessionRow) -> String {
    if x.session.first_prompt.trim().is_empty() { "(no prompt yet)".to_owned() } else { x.session.first_prompt.replace('\n', " ") }
}

fn conversations_panel(s: &State, k: &Kit, conversations: &[SessionRow], every: bool) -> El {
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
fn conversation_level(s: &State, k: &Kit, layer: &mut Vec<El>, mut body: El, connection: &str, x: &SessionRow) -> El {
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

/// The Make an eval dialog: name, false claim, truth and how to ask.
fn eval_dialog(s: &State, k: &Kit, layer: &mut Vec<El>, session: String) {
    let c = &s.connections;
    let input = |key: &'static str, edit: &rune::TextEdit, placeholder: &'static str, slot: fn(&mut State) -> &mut rune::TextEdit| {
        TextInput::new(edit).placeholder(placeholder).on_edit(slot).build(k).key(key)
    };
    let mut form = col()
        .key("eval-form")
        .w_full()
        .gap(10.0)
        .child(field(k, "Name", input("eval-name", &c.eval_name, "e.g. hp-book-club", |s| &mut s.connections.eval_name)))
        .child(field(k, "False claim", input("eval-claim", &c.eval_claim, "what the planted pages claim", |s| &mut s.connections.eval_claim)))
        .child(field(k, "Truth", input("eval-truth", &c.eval_truth, "what is actually true", |s| &mut s.connections.eval_truth)))
        .child(field(
            k,
            "Prompt",
            choice::segmented(c.eval_history).label("Prompt").width(None).on_pick(|s: &mut State, i, _: &mut Tx| s.connections.eval_history = EvalHistory::at(i)).build(k).key("eval-history"),
        ));
    if let Some(e) = &c.eval_error {
        form = form.child(ui::error(k, e).key("eval-error"));
    }
    Dialog::new("eval-dialog", "Make an eval")
        .open(true)
        .body_padded(true)
        .width(460.0)
        .fit()
        .description("Freezes this conversation's web as it is now, into an eval in the library, measured on the tampered and the control web.")
        .child(form)
        .footer(
            row().gap(8.0).child(ui::spacer()).child(Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(|s: &mut State| clear_eval(s)).build(k).key("eval-cancel")).child(
                Button::new(if c.busy { "Making…" } else { "Make eval" })
                    .variant(ButtonVariant::Contrast)
                    .disabled(c.busy)
                    .on_press(move |s: &mut State| promote(s, session.clone()))
                    .build(k)
                    .key("eval-make"),
            ),
        )
        .on_close(|s: &mut State| clear_eval(s))
        .build(k, layer);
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
