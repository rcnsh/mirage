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
//!
//! Every Attach says what it attaches to, from the row it is on: Default everyone, a connection
//! that connection, a conversation that conversation on its connection (on none under Default).
//! The gateway stores exactly that, so a conversation named like a connection, or a connection
//! named like a conversation, can't take an attach meant for the other.
//!
//! A conversation's own environment is saved with its connection, so it applies there whether or
//! not the gateway lists the conversation (after a start it hasn't seen it yet). Such a
//! conversation is listed after the ones seen, saying what the gateway knows of it, and so is one
//! under Default whose environment is attached on no connection; its level has the web it reads
//! and Detach, which removes that rule by its id, and nothing that attaches.
//!
//! This file holds the list and a connection's level; `setup` how a client connects,
//! `conversation` a conversation's level, and `eval` the Make an eval dialog.

use rune::{El, Tx, col, row};
use rune_kit::{Button, ButtonVariant, Kit, Menu, MenuItem, MenuState, Select, SelectAppearance, TextInput};

use crate::backend::gateway::Phase;
use crate::model::*;
use crate::state::{ConnectionsScreen, EVERY_CLIENT, State};
use crate::ui;
use crate::ui::choice::{self, Choice};
use crate::ui::context::{self, Target, act};
use crate::ui::list_detail::{Item, ListDetail};
use mirage_core::Variant;

mod conversation;
mod eval;
mod setup;

use crate::theme::space;
pub use conversation::{ConversationTab, conversation_menu, select_conversation, select_unseen, unseen_menu};
use conversation::{conversation_level, conversations_panel, leave_conversation_state, unseen_level};
pub use eval::EvalHistory;
use eval::run_new_eval;
pub use setup::ClientKind;
use setup::{Pick, copy, copy_setup, follow_gateway, just_copied, load_setup, setup_panel};

/// Reads what the gateway routes (one read, so each conversation's rule and tier are of the same
/// moment as its connection's and the default rule), its status, and the conversation shown (its
/// web log, and its transcript while that tab shows). One call takes them all, from one gateway.
pub fn refresh(s: &mut State) {
    follow_gateway(s);
    if s.connections.loading {
        return;
    }
    s.connections.loading = true;
    let (selected, conversation) = (s.connections.selected.clone(), s.connections.conversation.clone());
    let asked = (selected.clone(), conversation.clone());
    // A conversation the gateway has no row for has no transcript to ask for.
    let transcript = s.connections.unseen.is_none() && s.connections.tab == ConversationTab::Transcript;
    let used_before = selected.as_deref().map(|n| conversation_count(s, n));
    s.net(
        move |b| {
            if !b.gateway_info().running() {
                return Ok(None); // the detail says why
            }
            let status = b.gateway_status()?;
            let routing = b.routing()?;
            // Only the conversation level shows a web log (and marks planted pages in its transcript).
            let events = match &conversation {
                Some(c) => b.events_for(Some(c))?,
                None => Vec::new(),
            };
            let transcript = conversation.filter(|_| transcript).map(|c| b.transcript(&c).map(|v| crate::model::api_messages(&v)));
            Ok(Some((status, routing, events, transcript)))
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
                    c.routing = RoutingView::default();
                    c.events.clear();
                    c.error = None;
                }
                Ok(Some((status, routing, events, transcript))) => {
                    c.status = Some(status);
                    c.routing = routing;
                    c.events = events;
                    if transcript.is_some() {
                        c.transcript = transcript;
                    }
                    c.error = None;
                    if c.selected.is_none() {
                        let first = c.routing.connections.first().map_or_else(|| EVERY_CLIENT.to_owned(), |x| x.name.clone());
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
            {
                let seen = conversation_row(s, &id).and_then(|x| x.route.as_ref().filter(|_| x.own_rule())).map(|r| r.rule.id.clone());
                match s.connections.unseen.clone() {
                    Some(_) if unseen_shown(s).is_some() => {}
                    // Seen again: its row has taken the unseen one's place, with the same rule.
                    Some(rule) if seen.as_deref() == Some(rule.as_str()) => s.connections.unseen = None,
                    Some(_) => leave_conversation_state(s),
                    None if conversation_row(s, &id).is_none() => leave_conversation_state(s),
                    None => {}
                }
            }
        },
    );
}

/// The conversations of connection `name` ([`EVERY_CLIENT`]: those on no connection) seen since
/// the gateway started, most recent first.
fn conversations_on<'a>(s: &'a State, name: &str) -> &'a [ConversationRow] {
    let routing = &s.connections.routing;
    if name == EVERY_CLIENT { &routing.loose } else { routing.connection(name).map_or(&[], |x| &x.conversations) }
}

/// The conversations of connection `name` that have an environment of their own and no row among
/// the ones seen; for [`EVERY_CLIENT`], those whose environment is attached on no connection and
/// that have no row it answers.
fn unseen_on<'a>(s: &'a State, name: &str) -> &'a [UnseenConversation] {
    let routing = &s.connections.routing;
    if name == EVERY_CLIENT { &routing.waiting } else { routing.connection(name).map_or(&[], |x| &x.unseen) }
}

/// How many conversations connection `name` has had since the gateway started.
fn conversation_count(s: &State, name: &str) -> usize {
    conversations_on(s, name).len()
}

/// Whether connection `name` has a conversation to list, seen or not: its conversations come
/// before its setup.
fn has_conversations(s: &State, name: &str) -> bool {
    conversation_count(s, name) > 0 || !unseen_on(s, name).is_empty()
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
    s.connections.setup_folded = has_conversations(s, name);
    seed_attach(s);
    load_setup(s);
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
    let rule = selected_inherits(s).map(|r| r.rule);
    let (environment, web) = seed_from(rule.as_ref(), s.chat.new_environment.clone());
    let c = &mut s.connections;
    c.attach_environment = environment;
    c.attach_web = web;
    c.attach_editing = false;
    c.attach_pick = Default::default();
}

/// The rule attached to connection `name` itself (for "Default", the default rule).
fn rule_on<'a>(s: &'a State, name: &str) -> Option<&'a Rule> {
    let routing = &s.connections.routing;
    if name == EVERY_CLIENT { routing.default.as_ref() } else { routing.connection(name)?.rule.as_ref() }
}

/// The rule attached to the selected connection itself.
fn selected_rule(s: &State) -> Option<&Rule> {
    rule_on(s, s.connections.selected.as_deref()?)
}

/// What the selected connection reads, which is what each of its conversations reads without a
/// rule of its own: the connection rule, else the default rule, as the gateway's view has them.
fn selected_inherits(s: &State) -> Option<Route> {
    let c = &s.connections;
    c.routing.inherited(c.selected.as_deref().filter(|name| *name != EVERY_CLIENT))
}

/// The selected connection's conversations seen since the gateway started, most recent first.
fn conversations_of(s: &State) -> &[ConversationRow] {
    s.connections.selected.as_deref().map_or(&[], |name| conversations_on(s, name))
}

/// The selected connection's conversations with an environment of their own and no row among
/// the ones seen.
fn unseen_of(s: &State) -> &[UnseenConversation] {
    s.connections.selected.as_deref().map_or(&[], |name| unseen_on(s, name))
}

/// Conversation `id` of the selected connection, with the rule it reads and that rule's tier.
fn conversation_row<'a>(s: &'a State, id: &str) -> Option<&'a ConversationRow> {
    conversations_of(s).iter().find(|x| x.conversation.id == id)
}

/// The conversation of the selected connection that rule `rule` names and the gateway has no
/// row for. It goes by the rule and not by the conversation's id, which a conversation the
/// gateway has seen can share.
fn unseen_row<'a>(s: &'a State, rule: &str) -> Option<&'a UnseenConversation> {
    unseen_of(s).iter().find(|x| x.rule.id == rule)
}

/// The unseen conversation drilled into, while the gateway still lists it.
fn unseen_shown(s: &State) -> Option<&UnseenConversation> {
    s.connections.unseen.as_deref().and_then(|rule| unseen_row(s, rule))
}

/// What is on screen when an action is asked for: the connection and the conversation shown. An
/// action's answer belongs to it, not to whatever shows when the answer comes.
pub(super) type Shown = (Option<String>, Option<String>);

pub(super) fn shown_now(s: &State) -> Shown {
    (s.connections.selected.clone(), s.connections.conversation.clone())
}

/// What `shown` names, for a notice that lands away from it.
pub(super) fn named(shown: &Shown) -> String {
    match shown {
        (_, Some(conversation)) => format!("conversation {conversation}"),
        (Some(name), None) if name != EVERY_CLIENT => name.clone(),
        _ => "the default".into(),
    }
}

/// An attach or detach asked for while `from` was shown has its answer. While `from` is still on
/// screen it goes in the banner there; once the user has moved on, a success says nothing (the
/// list shows what each one reads) and a failure goes to the app's notice, naming what it was for,
/// so neither reads as news about what shows now.
fn done(s: &mut State, tx: &mut Tx, from: Shown, r: Result<String, String>) {
    s.connections.busy = false;
    if shown_now(s) != from {
        if let Err(e) = r {
            s.show_notice(tx, format!("Couldn't change what {} reads: {e}", named(&from)));
        }
        refresh(s);
        return;
    }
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

/// Attach `environment` (a name) on `web` to `target`: the row it was asked for on says which.
fn attach(s: &mut State, environment: Option<String>, web: Variant, target: RuleTarget) {
    let Some(name) = environment else {
        s.connections.message = Some(Err("pick an environment".into()));
        return;
    };
    if s.connections.busy {
        return;
    }
    s.connections.busy = true;
    let path = s.environment_path(&name);
    let from = shown_now(s);
    s.net(move |b| b.arm(&path, web, &target).map(|_| format!("{name} ({web} web) attached.")), move |s, tx, r| done(s, tx, from, r));
}

/// Detaches `rule`, asked for on `from` (what shows, or the connection whose right-click menu it
/// was, which needn't be the one shown); `then` says what the target reads afterwards. A rule the
/// gateway no longer has (another operator, or a client's `mirage gateway disarm`, got there
/// first) says so instead.
fn detach(s: &mut State, from: Shown, rule: Option<String>, then: String) {
    let Some(rule) = rule else { return };
    s.net(move |b| b.disarm(Some(&rule)).map(|removed| if removed == 0 { "It was already detached; nothing changed.".into() } else { then }), move |s, tx, r| done(s, tx, from, r));
}

/// What a connection reads once its own rule is gone: the default rule's web, else the real web.
fn connection_falls_back(s: &State, connection: &str) -> String {
    match &s.connections.routing.default {
        Some(_) if connection != EVERY_CLIENT => "Detached: it reads the default for every client again.".into(),
        _ => "Detached: the real web again.".into(),
    }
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
    let default = c.routing.default.as_ref();
    for x in &c.routing.connections {
        ld = ld.item(entry(format!("connection-{}", x.name), &x.name, x.name.clone(), conversations(x.conversations.len()), x.rule.as_ref(), default));
    }
    ld = ld.item(entry("connection-every-client".into(), EVERY_CLIENT, "Default".into(), conversations(c.routing.loose.len()), default, None));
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
    ui::dialog("new-connection-dialog", "New connection", 420.0)
        .description("A named client setup. Start a client with it, and attach an environment to every conversation it has.")
        .child(body)
        .footer(ui::dialog_footer([
            ui::cancel(k, |s: &mut State| s.connections.new_open = false).key("new-connection-cancel"),
            Button::new("Create").variant(ButtonVariant::Contrast).on_press(|s: &mut State| create(s)).build(k).key("new-connection"),
        ]))
        .on_close(|s: &mut State| s.connections.new_open = false)
        .build(k, layer);
}

/// Asks before Remove: the connection's conversations, the environments attached to it and to
/// them, and their web logs all go, and none of it comes back.
fn remove_dialog(s: &State, k: &Kit, layer: &mut Vec<El>, name: &str) {
    let conversations = conversations_on(s, name);
    // Rules that go with it: its own, and its conversations' own, seen or not. One a conversation
    // only inherits (the default rule) stays.
    let own = conversations.iter().filter(|x| x.own_rule()).count() + unseen_on(s, name).len();
    let attached = rule_on(s, name).is_some();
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
    ui::dialog("remove-connection-dialog", format!("Remove {name}?"), 440.0)
        .description(goes.join(" "))
        .footer(ui::dialog_footer([
            ui::cancel(k, |s: &mut State| s.connections.removing = None).key("remove-connection-cancel"),
            Button::new("Remove")
                .variant(ButtonVariant::Danger)
                .on_press(move |s: &mut State| {
                    s.connections.removing = None;
                    remove(s, gone.clone())
                })
                .build(k)
                .key("remove-connection-confirm"),
        ]))
        .on_close(|s: &mut State| s.connections.removing = None)
        .build(k, layer);
}

fn environment_tag(k: &Kit, rule: Option<&Rule>, inherited: Option<&Rule>) -> El {
    match (rule, inherited) {
        (Some(r), _) => row().gap(space::S).items_center().child(ui::web_badge(k, r.variant.as_str())).child(ui::faint(k, short_name(&r.environment).to_owned()).shrink().truncate()),
        (None, Some(r)) => row().gap(space::S).items_center().child(ui::web_badge(k, r.variant.as_str())).child(ui::faint(k, format!("{} · default", short_name(&r.environment))).shrink().truncate()),
        (None, None) => ui::faint(k, "real web"),
    }
}

/// The actions on a connection, for its right-click menu (`prefix` "") and its header's ⋯ menu
/// (`prefix` "actions-"). "Default" (every client's rule) gets only Detach: it has no setup to
/// copy and can't be removed. `close` closes whichever menu it is.
fn connection_actions(mut menu: Menu, prefix: &str, name: &str, rule: Option<&Rule>, close: fn(&mut State)) -> Menu {
    let every = name == EVERY_CLIENT;
    if !every {
        let items: [(Pick, &str, &str); 6] = [
            (|x| x.claude, "copy-claude", "Copy Claude Code command"),
            (|x| x.codex.command, "copy-codex", "Copy Codex command"),
            (|x| x.shell, "copy-shell", "Copy terminal command"),
            (|x| x.base_url, "copy-url", "Copy Anthropic base URL"),
            (|x| x.codex.base_url, "copy-openai-url", "Copy OpenAI base URL"),
            (|x| x.lines, "copy-vars", "Copy variables"),
        ];
        for (pick, key, label) in items {
            let name = name.to_owned();
            menu = menu.item(MenuItem::new(label).key(format!("{prefix}{key}")).on_select(move |s: &mut State| {
                close(s);
                copy_setup(s, name.clone(), pick)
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
            // The menu's connection, shown or not: its answer is news about that one only.
            detach(s, (Some(menu_name.clone()), None), Some(id.clone()), then)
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
    if name != EVERY_CLIENT {
        s.connections.routing.connection(name)?;
    }
    let open = name.to_owned();
    Some(connection_actions(menu.item(act("Open", "connection-open", move |s| select(s, &open))), &context::key(""), name, rule_on(s, name), |s| s.menu = None))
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

/// Where the gateway sends what it doesn't answer: the Anthropic upstream, and the OpenAI one
/// when it has one (with none, each OpenAI request goes to OpenAI's own host for its sign-in).
/// The OpenAI upstream takes requests with an API key only, and is shown as that: a ChatGPT
/// sign-in's still go to chatgpt.com.
pub fn upstreams(status: &GatewayStatus) -> String {
    match (&status.openai_upstream, status.openai_upstream_origin) {
        (Some(openai), Some(_)) => format!("upstream {} · OpenAI API keys {openai}", status.upstream),
        // No origin: a gateway from before there was one, which sent every request there.
        (Some(openai), None) => format!("upstream {} · OpenAI {openai}", status.upstream),
        (None, _) => format!("upstream {}", status.upstream),
    }
}

fn detail(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let c = &s.connections;
    let mut body = col().key("connection-detail").w_full().padding(space::SECTION).gap(space::SECTION);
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
    if c.unseen.is_some() {
        if let Some(x) = unseen_shown(s) {
            return unseen_level(s, k, body, &selected, x);
        }
    } else if let Some(x) = c.conversation.as_deref().and_then(|id| conversation_row(s, id)) {
        return conversation_level(s, k, layer, body, &selected, x);
    }
    let every = selected == EVERY_CLIENT;
    let rule = selected_rule(s);

    let mut head = row().w_full().gap(8.0).items_center().child(ui::title(k, if every { "Default".to_owned() } else { selected.clone() }).shrink().truncate());
    head = head.child(ui::spacer());
    if let Some(st) = &c.status {
        head = head.child(ui::faint(k, upstreams(st)).shrink().truncate().key("gateway-upstreams"));
    }
    if !every || rule.is_some() {
        // A regular button (24 points tall), at least as wide, so it is easy to hit.
        let trigger = Button::new("⋯").variant(ButtonVariant::GhostMuted).help("More actions").build(k).label("More actions").min_w(28.0);
        let close: fn(&mut State) = |s| s.connections.actions = MenuState::default();
        let menu = Menu::new("connection-actions").trigger(trigger).open_state(&c.actions, |s: &mut State| &mut s.connections.actions);
        head = head.child(connection_actions(menu, "actions-", &selected, rule, close).build(k, layer));
    }
    body = body.child(head.key("connection-head"));
    if let Some(m) = message(s, k) {
        body = body.child(m);
    }
    let inherited = if every { None } else { c.routing.default.as_ref() };
    let target = if every { RuleTarget::Everyone } else { RuleTarget::Connection { name: selected.clone() } };
    body = body.child(environment_panel(s, k, layer, rule, inherited, target));
    if !every {
        body = body.child(setup_panel(s, k, conversations, has_conversations(s, &selected)));
    }
    body.child(conversations_panel(k, conversations, unseen_of(s), every))
}

/// The detail while the gateway isn't running: why, and the way to fix it.
fn gateway_down(s: &State, k: &Kit) -> El {
    let (head, why, action) = match &s.gw.phase {
        Phase::Failed(why) => ("The gateway isn't running", ui::sentence(&why.to_string()) + ".", Some("Retry")),
        Phase::Paused => ("The gateway is paused", "Clients pointed at it get no answer until you resume it.".to_owned(), Some("Resume")),
        Phase::Starting | Phase::Running => ("The gateway is starting", "Connections show here once it listens.".to_owned(), None),
    };
    let mut buttons = row().w_full().gap(8.0).items_center();
    if let Some(label) = action {
        // The fix's primary action, where the failure is explained in full. The gateway bar's
        // Retry is the same action as a secondary, Ghost like every button on the bar, so the
        // pair reads as the bar's shortcut and this page's main button, not two looks for one.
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
fn web_picker(s: &State, k: &Kit, layer: &mut Vec<El>, level: Level, target: RuleTarget, on_cancel: Option<fn(&mut State)>) -> El {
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
        buttons = buttons.child(ui::cancel(k, move |s: &mut State| cancel(s)).key(format!("{prefix}-cancel")));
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
            row().w_full().gap(space::S).items_end().child(col().key(format!("{prefix}-environment-field")).grow(1.0).shrink().w(0.0).child(select)).child(
                choice::segmented(web).label("Web").fit().on_pick(move |s: &mut State, i, _: &mut Tx| *level.slots(&mut s.connections).2 = Variant::at(i)).build(k).key(format!("{prefix}-web")),
            ),
        )
        .child(buttons)
}

fn environment_panel(s: &State, k: &Kit, layer: &mut Vec<El>, rule: Option<&Rule>, inherited: Option<&Rule>, target: RuleTarget) -> El {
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
                    detach(s, shown_now(s), rule_id.clone(), then)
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
