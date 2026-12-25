//! Connections: the clients on the gateway, the environment each one reads, and what its
//! conversations say and fetch.
//! The forms on each level are seeded from what is selected when it is selected, so nothing typed or
//! picked for one shows under another.
//! This file holds the list and a connection's level; `setup` how a client connects,
//! `conversation` a conversation's level, and `eval` the Make an eval dialog.

use rune::{El, ScrollSpec, Tx, col, icon, row, text};
use rune_kit::{Kit, Menu, MenuItem, MenuState, Select, SelectAppearance, TextInput};

use crate::backend::gateway::Phase;
use crate::bridge::Generation;
use crate::commands::Command;
use crate::model::*;
use crate::state::{ConnectionsScreen, EVERY_CLIENT, State};
use crate::ui;
use crate::ui::button::{self, Look};
use crate::ui::choice::{self, Choice};
use crate::ui::context::{self, Target, act};
use crate::ui::list_detail::{Column, Item, ListDetail};
use crate::ui::{Crumb, Crumbs};
use mirage_core::Variant;

mod conversation;
mod eval;
mod setup;

use crate::theme::{size, space};
pub(crate) use conversation::leave_conversation;
pub use conversation::{ConversationTab, conversation_menu, select_conversation, select_unseen, unseen_menu};
use conversation::{conversation_level, conversation_title, conversations, leave_conversation_state, unseen_level};
pub use eval::EvalHistory;
use eval::run_new_eval;
pub use setup::ClientKind;
use setup::{Pick, copy, copy_setup, follow_gateway, just_copied, load_setup, setup};

/// One call, so each conversation's rule and tier are of the same moment as its connection's and
/// the default rule.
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
    let on = selected.clone().filter(|name| name != EVERY_CLIENT);
    s.net(
        move |b| {
            if !b.gateway_info().running() {
                return Ok(None); // the detail says why
            }
            let status = b.gateway_status()?;
            let routing = b.routing()?;
            let events = match &conversation {
                Some(c) => b.events_for(c, on.as_deref())?,
                None => Vec::new(),
            };
            let transcript = conversation.filter(|_| transcript).map(|c| b.transcript(&c, on.as_deref()).map(|v| crate::model::api_messages(&v)));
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
                    if let (Some(name), Some(0)) = (s.connections.selected.clone(), used_before)
                        && conversation_count(s, &name) > 0
                    {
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

fn conversations_on<'a>(s: &'a State, name: &str) -> &'a [ConversationRow] {
    let routing = &s.connections.routing;
    if name == EVERY_CLIENT { &routing.loose } else { routing.connection(name).map_or(&[], |x| &x.conversations) }
}

fn unseen_on<'a>(s: &'a State, name: &str) -> &'a [UnseenConversation] {
    let routing = &s.connections.routing;
    if name == EVERY_CLIENT { &routing.waiting } else { routing.connection(name).map_or(&[], |x| &x.unseen) }
}

fn conversation_count(s: &State, name: &str) -> usize {
    conversations_on(s, name).len()
}

fn has_conversations(s: &State, name: &str) -> bool {
    conversation_count(s, name) > 0 || !unseen_on(s, name).is_empty()
}

pub fn select(s: &mut State, name: &str) {
    shown(s, name);
    refresh(s);
}

fn shown(s: &mut State, name: &str) {
    let c = &mut s.connections;
    c.selected = Some(name.to_owned());
    c.actions = MenuState::default();
    c.message = None;
    c.made_eval = None;
    leave_conversation_state(s);
    s.connections.setup_folded = has_conversations(s, name);
    seed_attach(s);
    load_setup(s);
}

fn seed_from(rule: Option<&Rule>, fallback: Option<String>) -> (Option<String>, Variant) {
    match rule {
        Some(r) => (Some(short_name(&r.environment).to_owned()), r.variant),
        None => (fallback, Variant::Tampered),
    }
}

fn seed_attach(s: &mut State) {
    let rule = selected_inherits(s).map(|r| r.rule);
    let (environment, web) = seed_from(rule.as_ref(), s.chat.new_environment.clone());
    let c = &mut s.connections;
    c.attach_environment = environment;
    c.attach_web = web;
    c.attach_editing = false;
    c.attach_pick = Default::default();
}

fn rule_on<'a>(s: &'a State, name: &str) -> Option<&'a Rule> {
    let routing = &s.connections.routing;
    if name == EVERY_CLIENT { routing.default.as_ref() } else { routing.connection(name)?.rule.as_ref() }
}

fn selected_rule(s: &State) -> Option<&Rule> {
    rule_on(s, s.connections.selected.as_deref()?)
}

fn selected_inherits(s: &State) -> Option<Route> {
    let c = &s.connections;
    c.routing.inherited(c.selected.as_deref().filter(|name| *name != EVERY_CLIENT))
}

fn conversations_of(s: &State) -> &[ConversationRow] {
    s.connections.selected.as_deref().map_or(&[], |name| conversations_on(s, name))
}

fn unseen_of(s: &State) -> &[UnseenConversation] {
    s.connections.selected.as_deref().map_or(&[], |name| unseen_on(s, name))
}

fn conversation_row<'a>(s: &'a State, id: &str) -> Option<&'a ConversationRow> {
    conversations_of(s).iter().find(|x| x.conversation.id == id)
}

/// By the rule, not the conversation's id, which a conversation the gateway has seen can share.
fn unseen_row<'a>(s: &'a State, rule: &str) -> Option<&'a UnseenConversation> {
    unseen_of(s).iter().find(|x| x.rule.id == rule)
}

fn unseen_shown(s: &State) -> Option<&UnseenConversation> {
    s.connections.unseen.as_deref().and_then(|rule| unseen_row(s, rule))
}

/// What showed when an action was asked for: its answer belongs to that, not to whatever shows
/// when the answer comes.
pub(super) type Shown = (Option<String>, Option<String>);

pub(super) fn shown_now(s: &State) -> Shown {
    (s.connections.selected.clone(), s.connections.conversation.clone())
}

pub(super) fn named(shown: &Shown) -> String {
    match shown {
        (_, Some(conversation)) => format!("conversation {conversation}"),
        (Some(name), None) if name != EVERY_CLIENT => name.clone(),
        _ => "the default".into(),
    }
}

/// While `from` is on screen the answer goes in its banner; once the user has moved on, to another
/// row or a newer Attach dialog, a success says nothing and a failure goes to the app's notice,
/// naming what it was for.
fn done(s: &mut State, tx: &mut Tx, from: Shown, opening: Generation, r: Result<String, String>) {
    s.connections.busy = false;
    if shown_now(s) != from || s.connections.attach_opening != opening {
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
    if s.connections.creating {
        return;
    }
    let name = s.connections.new_name.text.trim().to_owned();
    if name.is_empty() {
        s.connections.new_error = Some("give the connection a name".into());
        return;
    }
    let (asked, named) = (s.connections.new_dialog, name.clone());
    s.connections.creating = true;
    s.connections.new_error = None;
    s.net(
        move |b| b.connection_add(&name),
        move |s, tx, r| {
            s.connections.creating = false;
            let left = !s.connections.new_open || s.connections.new_dialog != asked;
            if r.is_ok() && (!left || s.connections.new_name.text.trim() == named) {
                s.connections.new_name = rune::TextEdit::new("");
            }
            match r {
                // The dialog that asked is gone: list the connection without taking the user to it.
                Ok(_) if left => {
                    refresh(s);
                    s.show_notice(tx, format!("Made {named}."));
                }
                Err(e) if left => s.show_notice(tx, format!("Making {named} failed: {e}")),
                Ok(_) => {
                    s.connections.new_open = false;
                    select(s, &named);
                    s.connections.message = Some(Ok(format!("Made {named}. Start a client with it below.")));
                }
                Err(e) => s.connections.new_error = Some(e),
            }
        },
    );
}

fn remove(s: &mut State, name: String) {
    s.net(
        move |b| b.connection_remove(&name).map(|_| name),
        // The row leaving the list is the confirmation: a banner would land on whichever connection
        // shows next.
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
    let (from, opening) = (shown_now(s), s.connections.attach_opening);
    s.net(move |b| b.arm(&path, web, &target).map(|_| format!("{name} ({web} web) attached.")), move |s, tx, r| done(s, tx, from, opening, r));
}

/// `from` is what shows, or the connection whose right-click menu it was. A rule the gateway no
/// longer has (another operator got there first) says so.
fn detach(s: &mut State, from: Shown, rule: Option<String>, then: String) {
    let Some(rule) = rule else { return };
    let opening = s.connections.attach_opening;
    s.net(move |b| b.disarm(Some(&rule)).map(|removed| if removed == 0 { "It was already detached; nothing changed.".into() } else { then }), move |s, tx, r| done(s, tx, from, opening, r));
}

fn connection_falls_back(s: &State, connection: &str) -> String {
    match &s.connections.routing.default {
        Some(_) if connection != EVERY_CLIENT => "Detached: it reads the default for every client again.".into(),
        _ => "Detached: the real web again.".into(),
    }
}

fn list(s: &State, k: &Kit) -> ListDetail {
    let c = &s.connections;
    let mut ld = ListDetail::new("connections", "connection-list", "Connections")
        .columns([Column::share("Name", 1.0, 140.0), Column::share("Reads", 2.0, 200.0), Column::fixed("Conversations", 110.0).end()])
        .selected(c.selected.as_deref());
    // A connection made while the gateway is down couldn't be used, so it shows none and New waits for it.
    if !s.gw.running() {
        return ld;
    }
    ld = ld.new_action(button::command(Look::Primary, "New connection", s, k, &Command::NewConnection).build(k).key("connection-new"));
    let entry = |key: String, name: &str, title: String, count: usize, rule: Option<&Rule>, inherited: Option<&Rule>| {
        let open = name.to_owned();
        let mut item = Item::new(name, key, title)
            .cells([reads_cell(k, rule, inherited), text(count.to_string()).font(k.ty.ui).color(k.c.text_muted)])
            .on_select(move |s: &mut State| select(s, &open))
            .menu_on(Target::Connection(name.to_owned()));
        if just_copied(s, &format!("row:{name}")) {
            item = item.mark(icon(&ui::icons::CHECK, 12.0).color(k.c.success.icon), "Copied");
        }
        item
    };
    let default = c.routing.default.as_ref();
    for x in &c.routing.connections {
        ld = ld.item(entry(format!("connection-{}", x.name), &x.name, x.name.clone(), x.conversations.len(), x.rule.as_ref(), default));
    }
    ld.item(entry("connection-every-client".into(), EVERY_CLIENT, "Default".into(), c.routing.loose.len(), default, None))
}

/// The connections, for the sidebar.
pub fn nested(s: &State, k: &Kit) -> Option<El> {
    list(s, k).nested(k)
}

/// Back to the list of connections.
pub fn close(s: &mut State) {
    s.connections.selected = None;
    s.connections.message = None;
    leave_conversation_state(s);
}

pub(crate) fn open_new(s: &mut State) {
    s.connections.new_error = None;
    s.connections.new_open = true;
    s.connections.new_dialog.bump();
}

pub(crate) fn in_conversation(s: &State) -> bool {
    conversation_title(s).is_some()
}

/// Each connection as the palette names it: what opens it, and its title.
pub(crate) fn listed(s: &State) -> Vec<(String, String)> {
    if !s.gw.running() {
        return Vec::new();
    }
    names(s).into_iter().map(|name| (name.clone(), if name == EVERY_CLIENT { "Default".to_owned() } else { name })).collect()
}

fn names(s: &State) -> Vec<String> {
    s.connections.routing.connections.iter().map(|x| x.name.clone()).chain([EVERY_CLIENT.to_owned()]).collect()
}

pub fn crumbs(s: &State) -> Crumbs {
    let c = &s.connections;
    let Some(selected) = c.selected.as_deref().filter(|_| s.gw.running()) else { return Crumbs::screen("Connections") };
    let name = if selected == EVERY_CLIENT { "Default" } else { selected };
    let up = Crumb::link("connection-crumbs-0", "Connections", |s: &mut State| close(s));
    if let Some(here) = conversation_title(s) {
        return Crumbs::open("conversation-crumbs", vec![up, Crumb::link("conversation-crumbs-0", name, |s: &mut State| leave_conversation(s)), Crumb::here(here)]);
    }
    Crumbs::open("connection-crumbs", vec![up, Crumb::here(name)]).step(names(s), selected, select)
}

pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let c = &s.connections;
    let mut ld = list(s, k);
    if c.new_open {
        new_dialog(s, k, layer);
    }
    if let Some(name) = &c.removing {
        remove_dialog(s, k, layer, name);
    }
    // A stopped gateway has no connections to list: the page says why and offers the fix.
    if !s.gw.running() {
        return ld.detail("connection-main", gateway_down(s, k)).build(k);
    }
    if c.selected.is_some() {
        return ld.detail("connection-main", detail(s, k, layer)).build(k);
    }
    if let Some(e) = &c.error {
        ld = ld.notice(ui::error(k, e));
    }
    ld.build(k)
}

fn new_dialog(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let input = TextInput::new(&s.connections.new_name)
        .placeholder("name, e.g. research")
        .label("Name")
        .on_edit(|s: &mut State| &mut s.connections.new_name)
        .on_submit(|s: &mut State, _: &mut Tx| create(s))
        .build(k)
        .key("new-connection-name");
    let mut field = col().w_full().gap(space::S).child(input);
    if let Some(e) = &s.connections.new_error {
        field = field.child(ui::error(k, e));
    }
    ui::dialog("new-connection-dialog", "New connection", 440.0)
        .description("A named client setup. Start a client with it, and attach an environment to every conversation it has.")
        .child(ui::field_row(k, "Name", field))
        .footer(ui::dialog_footer([
            ui::cancel(k, |s: &mut State| s.connections.new_open = false).key("new-connection-cancel"),
            button::confirm(k, button::primary("Create").disabled(s.connections.creating).on_press(|s: &mut State| create(s))).key("new-connection"),
        ]))
        .on_close(|s: &mut State| s.connections.new_open = false)
        .build(k, layer);
}

fn remove_dialog(s: &State, k: &Kit, layer: &mut Vec<El>, name: &str) {
    let conversations = conversations_on(s, name);
    // A rule a conversation only inherits (the default rule) stays.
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
            ui::button::danger(k, "Remove")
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

/// What a connection reads, for the list view: its own environment, the default's, or the real web.
fn reads_cell(k: &Kit, rule: Option<&Rule>, inherited: Option<&Rule>) -> El {
    let named = |r: &Rule, name: String| row().gap(space::S).items_center().child(ui::web_chip(k, r.variant.as_str())).child(text(name).font(k.ty.ui).color(k.c.text_muted).shrink().truncate());
    match (rule, inherited) {
        (Some(r), _) => named(r, short_name(&r.environment).to_owned()),
        (None, Some(r)) => named(r, format!("{} · default", short_name(&r.environment))),
        (None, None) => text("the real web").font(k.ty.ui).color(k.c.text_faint),
    }
}

/// "Default" gets only Detach: it has no setup to copy and can't be removed.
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

pub fn connection_menu(s: &State, name: &str, menu: Menu) -> Option<Menu> {
    if name != EVERY_CLIENT {
        s.connections.routing.connection(name)?;
    }
    let open = name.to_owned();
    Some(connection_actions(menu.item(act("Open", "connection-open", move |s| select(s, &open))), &context::key(""), name, rule_on(s, name), |s| s.menu = None))
}

/// How the last action went. A failed attach says so in its dialog while that is open.
fn message(s: &State, k: &Kit) -> Option<El> {
    let c = &s.connections;
    Some(match c.message.as_ref()? {
        Ok(t) => {
            let mut r = row().key("connection-message").w_full().gap(space::S).items_center().child(col().grow(1.0).shrink().w(0.0).child(ui::ok(k, t)));
            if let Some(name) = c.made_eval.clone() {
                r = r.child(ui::button::secondary("Run it…").on_press(move |s: &mut State| run_new_eval(s, &name)).build(k).key("eval-run"));
            }
            r
        }
        Err(_) if attaching(s).is_some() => return None,
        Err(e) => ui::error(k, e).key("connection-message"),
    })
}

/// Where the gateway sends what it doesn't answer: each upstream's name, then its URL.
fn upstreams(status: &GatewayStatus) -> Vec<(&'static str, &str)> {
    std::iter::once(("Upstream", status.upstream.as_str())).chain(status.openai_upstream.as_deref().map(|openai| ("OpenAI API keys", openai))).collect()
}

/// A level's page: its head line, then what scrolls under it.
fn page(head: El, body: El) -> El {
    col().w_full().h_full().min_h(0.0).child(head).child(col().key("connections-scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(body))
}

/// What scrolls on a level's page, starting with what the gateway and the last action said.
fn body(s: &State, k: &Kit) -> El {
    let mut body = col().key("connection-detail").w_full().max_w(size::PAGE + 2.0 * size::INSET).px(size::INSET).pb(space::XXL);
    if let Some(e) = &s.connections.error {
        body = body.child(ui::error(k, e).pt(space::M));
    }
    body.children(message(s, k).map(|m| m.pt(space::M)))
}

fn detail(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let c = &s.connections;
    let Some(selected) = c.selected.clone() else { return col() };
    if c.unseen.is_some() {
        if let Some(x) = unseen_shown(s) {
            return unseen_level(s, k, x);
        }
    } else if let Some(x) = c.conversation.as_deref().and_then(|id| conversation_row(s, id)) {
        return conversation_level(s, k, layer, x);
    }
    let every = selected == EVERY_CLIENT;
    let rule = selected_rule(s);

    let mut about = row().key("gateway-upstreams").gap(6.0).items_center().grow(1.0).shrink().w(0.0);
    if every {
        about = about.child(ui::fact(k, "Clients that name no connection"));
    }
    for (i, (name, url)) in c.status.iter().flat_map(upstreams).enumerate() {
        let name = if every || i > 0 { format!("· {name}") } else { name.to_owned() };
        about = about.child(ui::fact(k, name)).child(text(url.to_owned()).font(k.ty.mono).color(k.c.text_faint).shrink().truncate());
    }
    let mut head = ui::head_line(k).key("connection-head").child(about);
    if !every || rule.is_some() {
        let close: fn(&mut State) = |s| s.connections.actions = MenuState::default();
        let menu = Menu::new("connection-actions")
            .trigger(ui::button::icon(&ui::icons::MORE, "More actions").build(k).key("connection-more"))
            .open_state(&c.actions, |s: &mut State| &mut s.connections.actions);
        head = head.child(connection_actions(menu, "actions-", &selected, rule, close).build(k, layer));
    }

    let inherited = if every { None } else { c.routing.default.as_ref() };
    let seen = conversations_of(s);
    let mut sections = vec![ui::rail(k, "Reads", None, reads(s, k, rule, inherited)).key("environment-panel")];
    if !every {
        sections.push(ui::rail(k, "Connect a client", None, setup(s, k, seen, has_conversations(s, &selected))).key("setup-panel"));
    }
    sections.push(ui::rail(k, "Conversations", None, conversations(k, seen, unseen_of(s), every)).key("conversations-panel"));
    if attaching(s) == Some(Level::Connection) {
        let target = if every { RuleTarget::Everyone } else { RuleTarget::Connection { name: selected.clone() } };
        let (title, about) = if every {
            ("Set the default environment", "Each connection and conversation without an environment of its own reads it, from its next search or fetch.".to_owned())
        } else {
            ("Attach an environment", format!("Applies to every conversation on {selected}, from its next search or fetch."))
        };
        attach_dialog(s, k, layer, Level::Connection, target, title, about);
    }
    page(head, body(s, k).child(ui::rails(k, sections)))
}

fn gateway_down(s: &State, k: &Kit) -> El {
    let (head, why, action) = match &s.gw.phase {
        Phase::Failed(why) => ("The gateway isn't running", ui::sentence(&why.to_string()) + ".", Some("Retry")),
        Phase::Paused => ("The gateway is paused", "Clients pointed at it get no answer until you resume it.".to_owned(), Some("Resume")),
        Phase::Starting | Phase::Running => ("The gateway is starting", "Connections show here once it listens.".to_owned(), None),
    };
    let failed = matches!(s.gw.phase, Phase::Failed(_));
    let mut fix = col().grow(1.0).shrink().w(0.0).gap(space::M);
    // Paused and starting say all there is in their sentence; a failure has a way out to name.
    if let Some(help) = crate::app::gateway_says(s, k).help.filter(|_| failed) {
        fix = fix.child(ui::fact(k, help).wrap());
    }
    let mut buttons = row().gap(space::S).items_center();
    if let Some(label) = action {
        buttons = buttons.child(ui::button::primary(label).on_press(|s: &mut State| crate::app::resume_gateway(s)).build(k).key("gateway-retry"));
    }
    if failed {
        buttons =
            buttons.child(ui::button::secondary("Open Settings").on_press(|s: &mut State| crate::screens::settings::open(s, crate::screens::settings::Tab::Gateway)).build(k).key("gateway-settings"));
    }
    let fix = (failed || action.is_some()).then(|| fix.child(buttons));
    col().w_full().px(size::INSET).child(ui::empty_state(k, "gateway-down", head, &why, fix))
}

/// What a level reads and where that comes from: its web's chip, the environment in mono, then
/// `whence`. With no rule it reads the real web.
fn reading(k: &Kit, rule: Option<&Rule>, whence: &str) -> El {
    let words = row().gap(space::S).items_center().grow(1.0).shrink().w(0.0);
    let Some(rule) = rule else { return words.child(text("The real web").font(k.ty.ui).color(k.c.text_base)) };
    words
        .child(ui::web_chip(k, rule.variant.as_str()))
        .child(ui::mono(k, short_name(&rule.environment).to_owned()).shrink().truncate())
        .child(ui::fact(k, whence.to_owned()).ml(space::S).shrink().truncate())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    fn slots(self, c: &mut ConnectionsScreen) -> (&mut Option<String>, &mut rune_kit::SelectState, &mut Variant) {
        match self {
            Level::Connection => (&mut c.attach_environment, &mut c.attach_pick, &mut c.attach_web),
            Level::Conversation => (&mut c.own_environment, &mut c.own_pick, &mut c.own_web),
        }
    }
    fn seed(self, s: &mut State) {
        match self {
            Level::Connection => seed_attach(s),
            Level::Conversation => conversation::seed_own(s),
        }
    }
}

/// The level whose Attach dialog is open: the connection's while no conversation is, a
/// conversation's only for one the gateway has a row for.
fn attaching(s: &State) -> Option<Level> {
    let c = &s.connections;
    match c.conversation.as_deref() {
        None => c.attach_editing.then_some(Level::Connection),
        Some(id) => (c.own_editing && c.unseen.is_none() && conversation_row(s, id).is_some()).then_some(Level::Conversation),
    }
}

/// Opens a level's Attach dialog on what the level reads now.
fn open_attach(s: &mut State, level: Level) {
    level.seed(s);
    let c = &mut s.connections;
    c.message = None;
    c.attach_opening.bump();
    match level {
        Level::Connection => c.attach_editing = true,
        Level::Conversation => c.own_editing = true,
    }
}

/// Closing takes the dialog's refusal with it, which was about what it held.
fn close_attach(s: &mut State, level: Level) {
    level.seed(s);
    if matches!(s.connections.message, Some(Err(_))) {
        s.connections.message = None;
    }
}

/// Attach… and Change…: the environment and the web `target` reads from then on.
fn attach_dialog(s: &State, k: &Kit, layer: &mut Vec<El>, level: Level, target: RuleTarget, title: &str, about: String) {
    let prefix = level.prefix();
    let c = &s.connections;
    let (current, pick, web) = match level {
        Level::Connection => (c.attach_environment.clone(), &c.attach_pick, c.attach_web),
        Level::Conversation => (c.own_environment.clone(), &c.own_pick, c.own_web),
    };
    let names = s.environment_names();
    let mut popups = Vec::new();
    let select = Select::new(format!("{prefix}-environment"), &names)
        .label("Environment")
        .placeholder("Pick an environment")
        .current(current.as_deref())
        .open_state(pick, move |s: &mut State| level.slots(&mut s.connections).1)
        .on_choose(move |s: &mut State, v: &str, _: &mut Tx| *level.slots(&mut s.connections).0 = Some(v.to_owned()))
        .appearance(SelectAppearance::Field)
        .fill()
        .build(k, &mut popups);
    let webs = choice::segmented(web).label("Web").fit().on_pick(move |s: &mut State, i, _: &mut Tx| *level.slots(&mut s.connections).2 = Variant::at(i)).build(k).key(format!("{prefix}-web"));
    let form = col().key(format!("{prefix}-picker")).w_full().gap(space::L).child(ui::field_row(k, "Environment", select).key(format!("{prefix}-environment-field"))).child(ui::field_row(
        k,
        "Web",
        row().child(webs),
    ));
    let attach_key = match level {
        Level::Connection => "attach",
        Level::Conversation => "own-attach",
    };
    let buttons = ui::dialog_footer([
        ui::cancel(k, move |s: &mut State| close_attach(s, level)).key(format!("{prefix}-cancel")),
        button::confirm(k, button::primary("Attach").disabled(c.busy).on_press(move |s: &mut State| attach(s, current.clone(), web, target.clone()))).key(attach_key),
    ]);
    let footer = match &c.message {
        Some(Err(e)) => col().w_full().gap(space::S).child(ui::error(k, e).key(format!("{prefix}-error"))).child(buttons),
        _ => buttons,
    };
    ui::dialog(&format!("{prefix}-dialog"), title, 460.0).description(about).child(form).footer(footer).on_close(move |s: &mut State| close_attach(s, level)).build(k, layer);
    layer.extend(popups);
}

/// A connection's Reads section: what it reads, what that applies to, and the buttons that change it.
fn reads(s: &State, k: &Kit, rule: Option<&Rule>, inherited: Option<&Rule>) -> El {
    let every = s.connections.selected.as_deref() == Some(EVERY_CLIENT);
    let words = match (rule, inherited) {
        (Some(_), _) => reading(k, rule, "attached here"),
        (None, Some(_)) => reading(k, inherited, "the default for every client"),
        (None, None) => reading(k, None, ""),
    };
    let mut line = ui::line()
        .key("attach-current")
        .child(words)
        .child(ui::button::secondary(if rule.is_some() { "Change…" } else { "Attach…" }).on_press(|s: &mut State| open_attach(s, Level::Connection)).build(k).key("attach-change"));
    if let Some(id) = rule.map(|r| r.id.clone()) {
        line = line.child(
            ui::button::quiet("Detach")
                .on_press(move |s: &mut State| {
                    let then = connection_falls_back(s, s.connections.selected.as_deref().unwrap_or(EVERY_CLIENT));
                    detach(s, shown_now(s), Some(id.clone()), then)
                })
                .build(k)
                .key("detach"),
        );
    }
    let hint = match (every, rule.is_some()) {
        (false, true) => "Applies to every conversation on this connection, from its next search or fetch.",
        (false, false) => "Attach an environment and every conversation on this connection reads it.",
        (true, true) => {
            "The default for every client: each connection and conversation without an environment of its own reads this. The conversations below came from clients that name no connection."
        }
        (true, false) => "Attach an environment and each connection and conversation without one of its own reads it. The conversations below came from clients that name no connection.",
    };
    col().w_full().gap(space::XS).child(line).child(ui::fact(k, hint).wrap())
}
