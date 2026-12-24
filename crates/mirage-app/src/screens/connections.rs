//! Connections: the clients on the gateway, the environment each one reads, and what its
//! conversations say and fetch.
//! The forms on each level are seeded from what is selected when it is selected, so nothing typed or
//! picked for one shows under another.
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
use crate::ui::{Crumb, Crumbs};
use mirage_core::Variant;

mod conversation;
mod eval;
mod setup;

use crate::theme::space;
pub use conversation::{ConversationTab, conversation_menu, select_conversation, select_unseen, unseen_menu};
use conversation::{conversation_level, conversation_title, conversations_panel, leave_conversation, leave_conversation_state, unseen_level};
pub use eval::EvalHistory;
use eval::run_new_eval;
pub use setup::ClientKind;
use setup::{Pick, copy, copy_setup, follow_gateway, just_copied, load_setup, setup_panel};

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

/// While `from` is on screen the answer goes in its banner; once the user has moved on, a success
/// says nothing and a failure goes to the app's notice, naming what it was for.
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
    let from = shown_now(s);
    s.net(move |b| b.arm(&path, web, &target).map(|_| format!("{name} ({web} web) attached.")), move |s, tx, r| done(s, tx, from, r));
}

/// `from` is what shows, or the connection whose right-click menu it was. A rule the gateway no
/// longer has (another operator got there first) says so.
fn detach(s: &mut State, from: Shown, rule: Option<String>, then: String) {
    let Some(rule) = rule else { return };
    s.net(move |b| b.disarm(Some(&rule)).map(|removed| if removed == 0 { "It was already detached; nothing changed.".into() } else { then }), move |s, tx, r| done(s, tx, from, r));
}

fn connection_falls_back(s: &State, connection: &str) -> String {
    match &s.connections.routing.default {
        Some(_) if connection != EVERY_CLIENT => "Detached: it reads the default for every client again.".into(),
        _ => "Detached: the real web again.".into(),
    }
}

fn list(s: &State, k: &Kit) -> ListDetail {
    let c = &s.connections;
    let conversations = |n: usize| if n == 1 { "1 conversation".to_string() } else { format!("{n} conversations") };
    let mut ld = ListDetail::new("connections", "connection-list", "Connections").heads("Name", "Reads").selected(c.selected.as_deref());
    // A connection made while the gateway is down couldn't be used, so it shows none and New waits for it.
    if !s.gw.running() {
        return ld;
    }
    ld = ld.new_action("connection-new", "New connection", |s: &mut State| {
        s.connections.new_error = None;
        s.connections.new_open = true;
    });
    let entry = |key: String, name: &str, title: String, count: String, rule: Option<&Rule>, inherited: Option<&Rule>| {
        let open = name.to_owned();
        let trailing = if just_copied(s, &format!("row:{name}")) { ui::faint(k, "Copied").key(format!("{key}-copied")) } else { ui::faint(k, count) };
        Item::new(name, key, title).trailing(trailing).secondary_el(environment_tag(k, rule, inherited)).on_select(move |s: &mut State| select(s, &open)).menu_on(Target::Connection(name.to_owned()))
    };
    let default = c.routing.default.as_ref();
    for x in &c.routing.connections {
        ld = ld.item(entry(format!("connection-{}", x.name), &x.name, x.name.clone(), conversations(x.conversations.len()), x.rule.as_ref(), default));
    }
    ld.item(entry("connection-every-client".into(), EVERY_CLIENT, "Default".into(), conversations(c.routing.loose.len()), default, None))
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
    let [previous, next] = crate::shell::steps(&names(s), selected, select);
    Crumbs::open("connection-crumbs", vec![up, Crumb::here(name)]).step(previous, next)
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
    // A stopped gateway has no connections to list: the detail says why and offers the fix.
    if !s.gw.running() || c.selected.is_some() {
        return ld.detail_scrolls("connections-scroll", detail(s, k, layer)).build(k);
    }
    if let Some(e) = &c.error {
        ld = ld.notice(ui::error(k, e));
    }
    ld.build(k)
}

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
            ui::button::primary("Create").on_press(|s: &mut State| create(s)).build(k).key("new-connection"),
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

fn environment_tag(k: &Kit, rule: Option<&Rule>, inherited: Option<&Rule>) -> El {
    match (rule, inherited) {
        (Some(r), _) => row().gap(space::S).items_center().child(ui::web_chip(k, r.variant.as_str())).child(ui::faint(k, short_name(&r.environment).to_owned()).shrink().truncate()),
        (None, Some(r)) => row().gap(space::S).items_center().child(ui::web_chip(k, r.variant.as_str())).child(ui::faint(k, format!("{} · default", short_name(&r.environment))).shrink().truncate()),
        (None, None) => ui::faint(k, "real web"),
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

pub fn upstreams(status: &GatewayStatus) -> String {
    match &status.openai_upstream {
        Some(openai) => format!("upstream {} · OpenAI API keys {openai}", status.upstream),
        None => format!("upstream {}", status.upstream),
    }
}

fn detail(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let c = &s.connections;
    let mut body = col().key("connection-detail").w_full().px(crate::theme::size::INSET).pb(space::XXL).gap(space::SECTION);
    if !s.gw.running() {
        return body.child(gateway_down(s, k));
    }
    if let Some(e) = &c.error {
        body = body.child(ui::error(k, e));
    }
    let Some(selected) = c.selected.clone() else { return body };
    let conversations = conversations_of(s);
    if c.unseen.is_some() {
        if let Some(x) = unseen_shown(s) {
            return unseen_level(s, k, body, x);
        }
    } else if let Some(x) = c.conversation.as_deref().and_then(|id| conversation_row(s, id)) {
        return conversation_level(s, k, layer, body, x);
    }
    let every = selected == EVERY_CLIENT;
    let rule = selected_rule(s);

    let mut head = row().w_full().gap(8.0).items_center().child(ui::title(k, if every { "Default".to_owned() } else { selected.clone() }).shrink().truncate());
    head = head.child(ui::spacer());
    if let Some(st) = &c.status {
        head = head.child(ui::faint(k, upstreams(st)).shrink().truncate().key("gateway-upstreams"));
    }
    if !every || rule.is_some() {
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

fn gateway_down(s: &State, k: &Kit) -> El {
    let (head, why, action) = match &s.gw.phase {
        Phase::Failed(why) => ("The gateway isn't running", ui::sentence(&why.to_string()) + ".", Some("Retry")),
        Phase::Paused => ("The gateway is paused", "Clients pointed at it get no answer until you resume it.".to_owned(), Some("Resume")),
        Phase::Starting | Phase::Running => ("The gateway is starting", "Connections show here once it listens.".to_owned(), None),
    };
    let mut buttons = row().w_full().gap(8.0).items_center();
    if let Some(label) = action {
        buttons = buttons.child(ui::button::primary(label).on_press(|s: &mut State| crate::app::resume_gateway(s)).build(k).key("gateway-retry"));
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
    let help = crate::app::gateway_says(s, k).help.unwrap_or_else(|| "Clients can't connect until it runs.".to_owned());
    ui::panel(k).key("gateway-down").child(ui::title(k, head)).child(ui::body(k, why)).child(ui::faint(k, help).wrap()).child(buttons)
}

fn reading(k: &Kit, lead: &str, rule: Option<&Rule>, whence: &str) -> El {
    let mut r = row().w_full().gap(8.0).items_center().child(ui::muted(k, lead.to_owned()));
    match rule {
        Some(rule) => {
            r = r.child(ui::mono(k, short_name(&rule.environment).to_owned()).truncate()).child(ui::web_chip(k, rule.variant.as_str()));
            if !whence.is_empty() {
                r = r.child(ui::faint(k, whence.to_owned()).shrink().truncate());
            }
        }
        None => r = r.child(ui::muted(k, "the real web").shrink().truncate()),
    }
    r
}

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
    fn slots(self, c: &mut ConnectionsScreen) -> (&mut Option<String>, &mut rune_kit::SelectState, &mut Variant) {
        match self {
            Level::Connection => (&mut c.attach_environment, &mut c.attach_pick, &mut c.attach_web),
            Level::Conversation => (&mut c.own_environment, &mut c.own_pick, &mut c.own_web),
        }
    }
}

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
    buttons = buttons.child(ui::button::primary("Attach").disabled(c.busy).on_press(move |s: &mut State| attach(s, current.clone(), web, target.clone())).build(k).key(attach_key));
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
