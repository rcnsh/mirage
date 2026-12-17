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
//! This file holds the list and a connection's level; `setup` how a client connects,
//! `conversation` a conversation's level, and `eval` the Make an eval dialog.

use rune::{El, Tx, col, row};
use rune_kit::{Button, ButtonVariant, Dialog, Kit, Menu, MenuItem, MenuState, Select, SelectAppearance, TextInput};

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

pub use conversation::{ConversationTab, conversation_menu, select_conversation};
use conversation::{conversation_level, conversations_panel, leave_conversation_state};
pub use eval::EvalHistory;
use eval::run_new_eval;
pub use setup::ClientKind;
use setup::{copy, copy_setup, follow_gateway, just_copied, load_setup, setup_panel};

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

/// What a connection reads once its own rule is gone: the default rule's web, else the real web.
fn connection_falls_back(s: &State, connection: &str) -> String {
    match &s.connections.everyone {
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
        for (kind, key, label) in [
            (ClientKind::ClaudeCode, "copy-claude", "Copy Claude Code command"),
            (ClientKind::Terminal, "copy-shell", "Copy terminal command"),
            (ClientKind::ApiSdk, "copy-url", "Copy base URL"),
            (ClientKind::AnyClient, "copy-vars", "Copy variables"),
        ] {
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
