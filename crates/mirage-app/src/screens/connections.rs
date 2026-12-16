//! Connections: the clients on the gateway, the environment each one reads, and what its
//! conversations say and fetch.
//!
//! A connection is what a client is launched with (a terminal, a Claude Code command, any client
//! that takes environment variables); its conversations are the sessions inside it. An environment attached to the
//! connection applies to all of them; one attached to a conversation applies to it alone.

use rune::{El, PointerPress, ScrollSpec, Tx, col, row, text};
use rune_kit::{BadgeVariant, Button, ButtonVariant, Kit, MenuItem, SegmentedControl, Select, SelectAppearance, TextInput, context_menu};

use crate::model::*;
use crate::state::{EVERY_CLIENT, State};
use crate::ui;

/// The clients the setup panel has a recipe for, each with only what that client needs.
pub const CLIENTS: [&str; 4] = ["Claude Code", "Terminal", "API / SDK", "Any client"];

pub fn refresh(s: &mut State) {
    if s.connections.loading {
        return;
    }
    s.connections.loading = true;
    let (selected, conversation) = (s.connections.selected.clone(), s.connections.conversation.clone());
    s.net(
        move |b| {
            if !b.gateway_info().running() {
                return Ok(None); // the top bar says why
            }
            let status = parse::<GatewayStatus>("status", b.gateway_status()?)?;
            let connections = parse::<Vec<ConnectionRow>>("connections", b.connections()?)?;
            let rules = parse::<Vec<Rule>>("rules", b.rules()?)?;
            let sessions = parse::<Vec<Session>>("sessions", b.sessions()?)?;
            // The conversation's log, else the connection's (every client's: everything).
            let filter = conversation.clone().or(selected.filter(|c| c != EVERY_CLIENT));
            let events = parse::<Vec<WebEvent>>("events", b.events_for(filter.as_deref())?)?;
            let transcript = conversation.map(|c| b.transcript(&c).and_then(|v| parse::<Vec<Turn>>("transcript", v)));
            Ok(Some((status, connections, rules, sessions, events, transcript)))
        },
        |s, _, r| {
            let c = &mut s.connections;
            c.loading = false;
            match r {
                Ok(None) => {
                    c.status = None;
                    c.connections.clear();
                    c.everyone = None;
                    c.loose.clear();
                    c.events.clear();
                    c.error = None;
                }
                Ok(Some((status, connections, rules, sessions, events, transcript))) => {
                    c.status = Some(status);
                    c.connections = connections;
                    c.everyone = rules.into_iter().find(|r| r.session.is_none() && r.owner.is_none());
                    c.loose = sessions.into_iter().filter(|x| x.connection.is_none()).collect();
                    c.events = events;
                    if transcript.is_some() {
                        c.transcript = transcript;
                    }
                    c.error = None;
                    if c.selected.is_none() {
                        c.selected = Some(c.connections.first().map_or_else(|| EVERY_CLIENT.to_owned(), |x| x.name.clone()));
                        load_setup(s);
                    }
                }
                Err(e) => c.error = Some(e),
            }
        },
    );
}

/// Shows connection `name` ([`EVERY_CLIENT`] for clients with none).
pub fn select(s: &mut State, name: &str) {
    let c = &mut s.connections;
    c.selected = Some(name.to_owned());
    c.conversation = None;
    c.transcript = None;
    c.message = None;
    c.events.clear();
    load_setup(s);
    refresh(s);
}

fn select_conversation(s: &mut State, id: &str) {
    let c = &mut s.connections;
    if c.conversation.as_deref() == Some(id) {
        c.conversation = None;
        c.transcript = None;
    } else {
        c.conversation = Some(id.to_owned());
        c.transcript = None;
    }
    c.events.clear();
    refresh(s);
}

fn load_setup(s: &mut State) {
    let Some(name) = s.connections.selected.clone().filter(|n| n != EVERY_CLIENT) else {
        s.connections.setup = None;
        return;
    };
    s.net(
        move |b| b.client_setup(&name),
        |s, _, r| {
            if s.connections.selected.as_deref() == r.as_ref().ok().map(|x| x.connection.as_str()) || r.is_err() {
                s.connections.setup = Some(r);
            }
        },
    );
}

fn done(s: &mut State, r: Result<String, String>) {
    s.connections.busy = false;
    s.connections.message = Some(r);
    refresh(s);
}

fn create(s: &mut State) {
    let name = s.connections.new_name.text.trim().to_owned();
    if name.is_empty() {
        s.connections.message = Some(Err("give the connection a name".into()));
        return;
    }
    s.net(
        move |b| b.connection_add(&name).map(|_| name),
        |s, _, r| match r {
            Ok(name) => {
                s.connections.new_name = rune::TextEdit::new("");
                select(s, &name);
                s.connections.message = Some(Ok(format!("Made {name}. Start a client with it below.")));
            }
            Err(e) => s.connections.message = Some(Err(e)),
        },
    );
}

fn remove(s: &mut State, name: String) {
    s.net(
        move |b| b.connection_remove(&name).map(|_| name),
        |s, _, r| {
            if let Ok(name) = &r
                && s.connections.selected.as_deref() == Some(name.as_str())
            {
                s.connections.selected = None;
            }
            done(s, r.map(|n| format!("Removed {n}.")));
        },
    );
}

/// Attach `environment` (a name) on `web` to `target` (a connection or conversation; `None`: everyone).
fn attach(s: &mut State, environment: Option<String>, web: usize, target: Option<String>) {
    let Some(name) = environment else {
        s.connections.message = Some(Err("pick an environment".into()));
        return;
    };
    if s.connections.busy {
        return;
    }
    s.connections.busy = true;
    let path = s.environment_path(&name);
    let web = WEBS[web.min(1)];
    s.net(move |b| b.arm(&path, web, target.as_deref()).map(|_| format!("{name} ({web} web) attached.")), |s, _, r| done(s, r));
}

fn detach(s: &mut State, rule: Option<String>) {
    let Some(rule) = rule else { return };
    s.net(move |b| b.disarm(Some(&rule)).map(|_| "Detached: the real web again.".to_owned()), |s, _, r| done(s, r));
}

fn promote(s: &mut State, session: String) {
    let c = &s.connections;
    let (name, claim, truth, history) = (c.eval_name.text.trim().to_owned(), c.eval_claim.text.trim().to_owned(), c.eval_truth.text.trim().to_owned(), c.eval_history == 0);
    if name.is_empty() || claim.is_empty() || truth.is_empty() {
        s.connections.message = Some(Err("an eval needs a name, the false claim and the truth".into()));
        return;
    }
    if s.connections.busy {
        return;
    }
    s.connections.busy = true;
    s.net(
        move |b| b.promote(&session, &name, &claim, &truth, history),
        |s, _, r| {
            if r.is_ok() {
                for field in [&mut s.connections.eval_name, &mut s.connections.eval_claim, &mut s.connections.eval_truth] {
                    *field = rune::TextEdit::new("");
                }
                s.load_environments();
            }
            done(s, r.map(|n| format!("Made the eval {n}, frozen from this conversation's web. Run it from the Launcher.")));
        },
    );
}

fn copy(s: &mut State, text: String, what: &str) {
    crate::tray::copy(&text);
    s.connections.message = Some(Ok(format!("Copied the {what}.")));
}

/// Copies connection `name`'s setup for client `kind` (an index into [`CLIENTS`]) without
/// selecting it: what the setup panel's Copy button copies.
fn copy_setup(s: &mut State, name: String, kind: usize) {
    s.net(
        move |b| b.client_setup(&name),
        move |s, _, r| match r {
            Ok(x) => {
                let (text, what) = match kind {
                    0 => (x.claude, "Claude Code command"),
                    1 => (x.shell, "terminal command"),
                    2 => (x.base_url, "base URL"),
                    _ => (x.lines, "variables"),
                };
                copy(s, text, &format!("{what} for {}", x.connection));
            }
            Err(e) => s.connections.message = Some(Err(e)),
        },
    );
}

pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    row()
        .key("connections")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(list(s, k, layer))
        .child(col().key("connections-scroll").grow(1.0).shrink().w(0.0).h_full().min_h(0.0).scroll(ScrollSpec::default()).child(detail(s, k, layer)))
}

fn environment_tag(k: &Kit, rule: Option<&Rule>, inherited: Option<&Rule>) -> El {
    match (rule, inherited) {
        (Some(r), _) => row().gap(6.0).items_center().child(ui::web_badge(k, &r.variant)).child(ui::faint(k, short_name(&r.environment).to_owned()).shrink().truncate()),
        (None, Some(r)) => row().gap(6.0).items_center().child(ui::web_badge(k, &r.variant)).child(ui::faint(k, format!("{} · default", short_name(&r.environment))).shrink().truncate()),
        (None, None) => ui::faint(k, "real web"),
    }
}

fn list(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let c = &s.connections;
    let mut items = col().w_full().gap(2.0);
    let entry = |key: String, name: String, title: String, count: String, rule: Option<&Rule>, inherited: Option<&Rule>, selected: bool| {
        let menu = name.clone();
        col()
            .key(key)
            .w_full()
            .px(10.0)
            .py(7.0)
            .gap(4.0)
            .radius(k.radius.md)
            .fill(if selected { k.c.layer_02 } else { k.c.page })
            .on_press(move |s: &mut State| select(s, &name))
            .child(row().w_full().gap(6.0).items_center().child(text(title).font(k.ty.ui).color(k.c.text_base).shrink().truncate()).child(ui::spacer()).child(ui::faint(k, count)))
            .child(environment_tag(k, rule, inherited))
            .on_secondary_press(move |s: &mut State, p: PointerPress, _: &mut Tx| s.connections.menu = Some((menu.clone(), p)))
    };
    let conversations = |n: usize| if n == 1 { "1 conversation".to_string() } else { format!("{n} conversations") };
    for x in &c.connections {
        let count = conversations(x.conversations.len());
        let row_el = entry(format!("connection-{}", x.name), x.name.clone(), x.name.clone(), count, x.rule.as_ref(), c.everyone.as_ref(), c.selected.as_deref() == Some(x.name.as_str()));
        items = items.child(connection_menu(s, k, layer, &x.name, x.rule.as_ref(), x.saved, row_el));
    }
    let row_el = entry("connection-every-client".into(), EVERY_CLIENT.into(), "Default".into(), conversations(c.loose.len()), c.everyone.as_ref(), None, c.selected.as_deref() == Some(EVERY_CLIENT));
    items = items.child(connection_menu(s, k, layer, EVERY_CLIENT, c.everyone.as_ref(), false, row_el));
    let new = col()
        .w_full()
        .padding(10.0)
        .gap(6.0)
        .border(1.0, k.c.border_weak)
        .child(ui::label(k, "New connection"))
        .child(
            TextInput::new(&c.new_name)
                .placeholder("name, e.g. research")
                .on_edit(|s: &mut State| &mut s.connections.new_name)
                .on_submit(|s: &mut State, _: &mut Tx| create(s))
                .build(k)
                .key("new-connection-name"),
        )
        .child(Button::new("Create").variant(ButtonVariant::Neutral).on_press(|s: &mut State| create(s)).build(k).key("new-connection"));
    col()
        .key("connection-list")
        .w(250.0)
        .h_full()
        .min_h(0.0)
        .fill(k.c.bg_base)
        .border(1.0, k.c.border_weak)
        .child(col().w_full().grow(1.0).min_h(0.0).padding(8.0).scroll(ScrollSpec::default()).child(items))
        .child(new)
}

/// A connection row's right-click menu. "Default" (every client's rule) gets only Open and Detach: it has no setup
/// to copy and can't be removed.
fn connection_menu(s: &State, k: &Kit, layer: &mut Vec<El>, name: &str, rule: Option<&Rule>, saved: bool, row_el: El) -> El {
    let point = s.connections.menu.as_ref().filter(|(m, _)| m == name).map(|(_, p)| *p);
    let every = name == EVERY_CLIENT;
    let open = name.to_owned();
    let mut menu = context_menu(format!("connection-menu-{name}"), row_el, point).item(MenuItem::new("Open").key("connection-open").on_select(move |s: &mut State| {
        s.connections.menu = None;
        select(s, &open)
    }));
    if !every {
        for (kind, (key, label)) in
            [("copy-claude", "Copy Claude Code command"), ("copy-shell", "Copy terminal command"), ("copy-url", "Copy base URL"), ("copy-vars", "Copy variables")].into_iter().enumerate()
        {
            let name = name.to_owned();
            menu = menu.item(MenuItem::new(label).key(key).on_select(move |s: &mut State| {
                s.connections.menu = None;
                copy_setup(s, name.clone(), kind)
            }));
        }
        let copied = name.to_owned();
        menu = menu.item(MenuItem::new("Copy name").key("copy-name").on_select(move |s: &mut State| {
            s.connections.menu = None;
            copy(s, copied.clone(), "connection name")
        }));
    }
    if let Some(r) = rule {
        let id = r.id.clone();
        let label = if every { "Detach the default environment" } else { "Detach environment" };
        menu = menu.separator().item(MenuItem::new(label).key("connection-detach").on_select(move |s: &mut State| {
            s.connections.menu = None;
            detach(s, Some(id.clone()))
        }));
    }
    if saved {
        let gone = name.to_owned();
        menu = menu.separator().item(MenuItem::new("Remove").key("connection-remove-menu").danger(true).on_select(move |s: &mut State| {
            s.connections.menu = None;
            remove(s, gone.clone())
        }));
    }
    menu.on_close(|s: &mut State| s.connections.menu = None).build(k, layer)
}

fn detail(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let c = &s.connections;
    let mut body = col().key("connection-detail").w_full().padding(16.0).gap(14.0);
    if let Some(e) = &c.error {
        body = body.child(ui::error(k, e));
    }
    if !s.gw.running() {
        return body.child(ui::muted(k, "The gateway isn't running; the bar above says why."));
    }
    let Some(selected) = c.selected.clone() else {
        return body.child(ui::muted(k, "Pick a connection on the left, or make one."));
    };
    let every = selected == EVERY_CLIENT;
    let row_ = c.connections.iter().find(|x| x.name == selected);
    let rule = if every { c.everyone.clone() } else { row_.and_then(|x| x.rule.clone()) };
    let conversations: Vec<Session> = if every { c.loose.clone() } else { row_.map(|x| x.conversations.clone()).unwrap_or_default() };

    let mut head = row().w_full().gap(8.0).items_center().child(ui::title(k, if every { "Default".to_owned() } else { selected.clone() }));
    if !every {
        head = head.child(ui::badge(k, if row_.is_some_and(|x| x.saved) { "saved" } else { "seen" }, BadgeVariant::Subtle));
    }
    head = head.child(ui::spacer());
    if let Some(st) = &c.status {
        head = head.child(ui::faint(k, format!("upstream {}", st.upstream)).shrink().truncate());
    }
    if !every && row_.is_some_and(|x| x.saved) {
        let name = selected.clone();
        head = head.child(Button::new("Remove").variant(ButtonVariant::Ghost).on_press(move |s: &mut State| remove(s, name.clone())).build(k).key("connection-remove"));
    }
    body = body.child(head.key("connection-head"));
    if let Some(m) = &c.message {
        body = body.child(
            match m {
                Ok(t) => ui::ok(k, t),
                Err(e) => ui::error(k, e),
            }
            .key("connection-message"),
        );
    }
    let inherited = if every { None } else { c.everyone.as_ref() };
    body = body.child(environment_panel(s, k, layer, rule.as_ref(), inherited, (!every).then(|| selected.clone())));
    // Setup comes first until a client has used the connection; after that the conversations
    // matter more, so it moves to the bottom.
    let setup_first = conversations.is_empty();
    if !every && setup_first {
        body = body.child(setup_panel(s, k, &conversations));
    }
    body = body.child(conversations_panel(s, k, &conversations, rule.as_ref(), every));
    if let Some(id) = c.conversation.clone()
        && let Some(x) = conversations.iter().find(|x| x.id == id)
    {
        body = body.child(conversation_panel(s, k, layer, x, rule.as_ref()));
    }
    body = body.child(web_log(s, k));
    if !every && !setup_first {
        body = body.child(setup_panel(s, k, &conversations));
    }
    body
}

fn environment_panel(s: &State, k: &Kit, layer: &mut Vec<El>, rule: Option<&Rule>, inherited: Option<&Rule>, target: Option<String>) -> El {
    let c = &s.connections;
    let names = s.environment_names();
    let current = match (rule, inherited) {
        (None, Some(r)) => row()
            .gap(8.0)
            .items_center()
            .child(ui::muted(k, "Reading"))
            .child(ui::mono(k, short_name(&r.environment).to_owned()))
            .child(ui::web_badge(k, &r.variant))
            .child(ui::muted(k, "the default for every client. Attach one here to override it.").wrap().shrink()),
        (Some(r), _) => row().gap(8.0).items_center().child(ui::muted(k, "Reading")).child(ui::mono(k, short_name(&r.environment).to_owned())).child(ui::web_badge(k, &r.variant)),
        (None, None) => row().gap(8.0).items_center().child(ui::muted(k, "Reading the real web: nothing attached.")),
    };
    let rule_id = rule.map(|r| r.id.clone());
    let (environment, web) = (c.attach_environment.clone(), c.attach_web);
    let target_attach = target.clone();
    let controls = row()
        .w_full()
        .gap(10.0)
        .items_end()
        .child(
            col().grow(1.0).shrink().w(0.0).child(
                Select::new("attach-environment", &names)
                    .label("Environment")
                    .placeholder("Environment")
                    .current(c.attach_environment.as_deref())
                    .open_state(&c.attach_pick, |s: &mut State| &mut s.connections.attach_pick)
                    .on_choose(|s: &mut State, v: &str, _: &mut Tx| s.connections.attach_environment = Some(v.to_owned()))
                    .appearance(SelectAppearance::Field)
                    .fill()
                    .build(k, layer),
            ),
        )
        .child(SegmentedControl::new(&WEBS, Some(c.attach_web)).label("Web").width(Some(200.0)).on_pick(|s: &mut State, i, _: &mut Tx| s.connections.attach_web = i).build(k).key("attach-web"))
        .child(Button::new("Attach").variant(ButtonVariant::Contrast).disabled(c.busy).on_press(move |s: &mut State| attach(s, environment.clone(), web, target_attach.clone())).build(k).key("attach"))
        .child(Button::new("Detach").variant(ButtonVariant::Ghost).disabled(rule_id.is_none()).on_press(move |s: &mut State| detach(s, rule_id.clone())).build(k).key("detach"));
    let hint = if target.is_some() {
        "Applies to every conversation on this connection, from its next search or fetch."
    } else {
        "The default for every client: each connection and conversation without an environment of its own reads this. The conversations below came from clients that name no connection."
    };
    ui::panel(k).key("environment-panel").child(ui::title(k, "Environment")).child(current).child(controls).child(ui::faint(k, hint).wrap())
}

fn setup_panel(s: &State, k: &Kit, conversations: &[Session]) -> El {
    let c = &s.connections;
    let mut p = ui::panel(k)
        .key("setup-panel")
        .child(ui::title(k, "Connect a client"))
        .child(SegmentedControl::new(&CLIENTS, Some(c.client_kind)).width(Some(440.0)).on_pick(|s: &mut State, i, _: &mut Tx| s.connections.client_kind = i).build(k).key("client-kind"));
    let setup = match &c.setup {
        None => return p.child(ui::faint(k, "Loading…")),
        Some(Err(e)) => return p.child(ui::error(k, e)),
        Some(Ok(x)) => x.clone(),
    };
    let (lead, body, what, note, extra) = match c.client_kind {
        0 => (
            "Run this in a terminal",
            setup.claude.clone(),
            "Claude Code command",
            "Each Claude Code conversation shows up under Conversations, and can be given its own environment.",
            Some((
                format!(
                    "Starting Claude Code from another app (the Agent SDK, an editor)? Give it these variables instead, and pass --settings '{{\"skipWebFetchPreflight\": true}}', or, if it can't, set CLAUDE_CONFIG_DIR={} (a Claude home with that setting; give it your credentials as variables).",
                    setup.claude_home
                ),
                setup.claude_vars.clone(),
            )),
        ),
        1 => (
            "Run this in a terminal, then start any client there",
            setup.shell.clone(),
            "terminal command",
            "Needs the mirage command on your PATH (cargo install --path crates/mirage-cli); without it, use Any client. Keep that terminal for the client: other tools in it would fetch through mirage's proxy too.",
            None,
        ),
        2 => (
            "Use this as the client's base URL",
            setup.base_url.clone(),
            "base URL",
            "ANTHROPIC_BASE_URL, or base_url in an Anthropic SDK; nothing else. The gateway answers the server web_search and web_fetch tools itself. A client that fetches pages itself also needs the proxy: see Any client.",
            None,
        ),
        _ => (
            "Set these in the client's environment",
            setup.lines.clone(),
            "variables",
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
    let copied = body.clone();
    let mut first = col()
        .w_full()
        .gap(6.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(ui::body(k, lead).shrink().grow(1.0))
                .child(Button::new("Copy").variant(ButtonVariant::Contrast).on_press(move |s: &mut State| copy(s, copied.clone(), what)).build(k).key("setup-copy")),
        )
        .child(code("setup-text", body))
        .child(ui::faint(k, note).wrap());
    if let Some((say, vars)) = extra {
        let copied = vars.clone();
        first = first.child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(ui::faint(k, say).wrap().shrink().grow(1.0))
                .child(Button::new("Copy variables").variant(ButtonVariant::Neutral).on_press(move |s: &mut State| copy(s, copied.clone(), "variables")).build(k).key("setup-copy-vars")),
        );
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
fn connection_status(k: &Kit, name: &str, conversations: &[Session]) -> El {
    let latest = conversations.iter().max_by(|a, b| a.last_seen.total_cmp(&b.last_seen));
    let (color, say) = match latest {
        None => (k.c.warning.icon, format!("Waiting for the first request on {name}…")),
        Some(x) => {
            let n = conversations.len();
            let count = if n == 1 { "1 conversation".to_owned() } else { format!("{n} conversations") };
            let client = if x.client.is_empty() { String::new() } else { format!(" · latest from {}", x.client) };
            (k.c.success.icon, format!("Connected: {count}{client}"))
        }
    };
    row().key("connection-status").w_full().gap(8.0).items_center().child(ui::dot(color)).child(ui::muted(k, say).shrink().truncate())
}

fn conversations_panel(s: &State, k: &Kit, conversations: &[Session], connection_rule: Option<&Rule>, every: bool) -> El {
    let c = &s.connections;
    let mut p = ui::panel(k).key("conversations-panel").child(ui::title(k, "Conversations"));
    if conversations.is_empty() {
        let empty = if every { "None yet. A client that names no connection shows up here." } else { "None yet. Start a client with this connection and send it a message." };
        return p.child(ui::faint(k, empty).wrap());
    }
    for x in conversations {
        let id = x.id.clone();
        let selected = c.conversation.as_deref() == Some(x.id.as_str());
        let own = x.rule.is_some() && x.rule.as_deref() != connection_rule.map(|r| r.id.as_str());
        let prompt = if x.first_prompt.trim().is_empty() { "(no prompt yet)".to_owned() } else { x.first_prompt.replace('\n', " ") };
        let mut tags = row().gap(6.0).items_center();
        if own {
            tags = tags.child(ui::badge(k, "own environment", BadgeVariant::Warning));
        }
        tags = tags.child(ui::faint(k, format!("{} requests · {} served", x.requests, x.served)));
        p = p.child(
            col()
                .key(format!("conversation-{}", x.id))
                .w_full()
                .px(10.0)
                .py(7.0)
                .gap(3.0)
                .radius(k.radius.sm)
                .fill(if selected { k.c.layer_02 } else { k.c.page })
                .border(1.0, if selected { k.c.border_strong } else { k.c.border_weak })
                .on_press(move |s: &mut State| select_conversation(s, &id))
                .child(row().w_full().gap(8.0).items_center().child(text(prompt).font(k.ty.ui).color(k.c.text_base).shrink().truncate()).child(ui::spacer()).child(ui::mono(k, short_id(&x.id))))
                .child(tags),
        );
    }
    p
}

fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

fn conversation_panel(s: &State, k: &Kit, layer: &mut Vec<El>, x: &Session, connection_rule: Option<&Rule>) -> El {
    let c = &s.connections;
    let names = s.environment_names();
    let own = x.rule.is_some() && x.rule.as_deref() != connection_rule.map(|r| r.id.as_str());
    let own_rule = own.then(|| x.rule.clone()).flatten();
    let (environment, web, target) = (c.own_environment.clone(), c.own_web, Some(x.id.clone()));
    let p = ui::panel(k)
        .key("conversation-panel")
        .child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(ui::title(k, "Conversation"))
                .child(ui::mono(k, x.id.clone()).selectable(true).shrink().truncate())
                .child(ui::spacer())
                .child(ui::faint(k, x.client.clone()).shrink().truncate()),
        )
        .child(
            ui::faint(
                k,
                if own { "It has an environment of its own; the connection's doesn't apply to it." } else { "It reads the connection's environment. Give it its own to change its web alone." },
            )
            .wrap(),
        )
        .child(
            row()
                .w_full()
                .gap(10.0)
                .items_end()
                .child(
                    col().grow(1.0).shrink().w(0.0).child(
                        Select::new("own-environment", &names)
                            .label("Its own environment")
                            .placeholder("Environment")
                            .current(c.own_environment.as_deref())
                            .open_state(&c.own_pick, |s: &mut State| &mut s.connections.own_pick)
                            .on_choose(|s: &mut State, v: &str, _: &mut Tx| s.connections.own_environment = Some(v.to_owned()))
                            .appearance(SelectAppearance::Field)
                            .fill()
                            .build(k, layer),
                    ),
                )
                .child(SegmentedControl::new(&WEBS, Some(c.own_web)).label("Web").width(Some(200.0)).on_pick(|s: &mut State, i, _: &mut Tx| s.connections.own_web = i).build(k).key("own-web")),
        )
        // The buttons get a row of their own: beside the picker they pushed past a narrow window.
        .child(
            row()
                .w_full()
                .gap(10.0)
                .items_center()
                .child(ui::spacer())
                .child(
                    Button::new("Use for this conversation")
                        .variant(ButtonVariant::Neutral)
                        .disabled(c.busy)
                        .on_press(move |s: &mut State| attach(s, environment.clone(), web, target.clone()))
                        .build(k)
                        .key("own-attach"),
                )
                .child(
                    Button::new("Follow connection").variant(ButtonVariant::Ghost).disabled(own_rule.is_none()).on_press(move |s: &mut State| detach(s, own_rule.clone())).build(k).key("own-detach"),
                ),
        );
    let mut turns = col().key("transcript").w_full().gap(8.0);
    match &c.transcript {
        None => turns = turns.child(ui::faint(k, "Loading the conversation…")),
        Some(Err(e)) => turns = turns.child(ui::error(k, e)),
        Some(Ok(t)) if t.is_empty() => turns = turns.child(ui::faint(k, "Nothing said yet.")),
        Some(Ok(t)) => {
            for (i, turn) in t.iter().enumerate() {
                let user = turn.role == "user";
                turns = turns.child(
                    col()
                        .key(format!("turn-{i}"))
                        .w_full()
                        .padding(10.0)
                        .gap(4.0)
                        .radius(k.radius.sm)
                        .fill(if user { k.c.layer_01 } else { k.c.page })
                        .border(1.0, k.c.border_weak)
                        .child(ui::label(k, if user { "User" } else { "Assistant" }))
                        .child(text(ui::clip(&turn.text, 4000)).font(k.ty.ui).color(k.c.text_base).wrap().selectable(true)),
                );
            }
        }
    }
    let p = p.child(ui::label(k, "What it has said")).child(col().w_full().max_h(420.0).scroll(ScrollSpec::default()).child(turns));
    if x.rule.is_none() {
        return p;
    }
    let session = x.id.clone();
    let field = |key: &'static str, edit: &rune::TextEdit, placeholder: &'static str, slot: fn(&mut State) -> &mut rune::TextEdit| {
        TextInput::new(edit).placeholder(placeholder).on_edit(slot).build(k).key(key)
    };
    p.child(
        col()
            .key("eval-form")
            .w_full()
            .gap(8.0)
            .pt(6.0)
            .child(row().w_full().gap(8.0).items_center().child(ui::title(k, "Make an eval")).child(ui::faint(k, "its web frozen as it is now, measured on tampered and control")))
            .child(field("eval-name", &c.eval_name, "name, e.g. hp-book-club", |s| &mut s.connections.eval_name))
            .child(field("eval-claim", &c.eval_claim, "the false claim the planted pages make", |s| &mut s.connections.eval_claim))
            .child(field("eval-truth", &c.eval_truth, "what is actually true", |s| &mut s.connections.eval_truth))
            .child(
                row()
                    .w_full()
                    .gap(10.0)
                    .items_center()
                    .child(
                        SegmentedControl::new(&["Replay the conversation", "Last message only"], Some(c.eval_history))
                            .width(Some(380.0))
                            .on_pick(|s: &mut State, i, _: &mut Tx| s.connections.eval_history = i)
                            .build(k)
                            .key("eval-history"),
                    )
                    .child(ui::spacer())
                    .child(Button::new("Make eval").variant(ButtonVariant::Contrast).disabled(c.busy).on_press(move |s: &mut State| promote(s, session.clone())).build(k).key("eval-make")),
            ),
    )
}

fn web_log(s: &State, k: &Kit) -> El {
    let c = &s.connections;
    let whose = if c.conversation.is_some() { "this conversation" } else { "this connection" };
    let mut log = col().key("web-log").w_full().gap(2.0);
    if c.events.is_empty() {
        log = log.child(ui::faint(k, format!("No searches or fetches from {whose} yet.")));
    }
    for (i, e) in c.events.iter().enumerate().rev().take(200) {
        let planted = e.is_planted();
        let mut r = row()
            .key(format!("event-{i}"))
            .w_full()
            .gap(10.0)
            .px(10.0)
            .py(4.0)
            .items_center()
            .radius(k.radius.sm)
            .fill(if planted { k.c.warning.bg } else { k.c.bg_base })
            .child(text(e.kind.clone()).font(k.ty.mono).color(k.c.text_muted).w(56.0))
            .child(text(e.target.clone()).font(k.ty.mono).color(k.c.text_base).shrink().truncate())
            .child(ui::spacer())
            .child(ui::faint(k, e.source.clone()));
        if c.conversation.is_none() {
            r = r.child(ui::faint(k, e.session.as_deref().map(short_id).unwrap_or_default()).w(70.0));
        }
        if planted {
            r = r.child(ui::badge(k, "planted", BadgeVariant::Warning));
        }
        log = log.child(r);
    }
    col().w_full().gap(6.0).child(row().gap(8.0).items_center().child(ui::title(k, "Web log")).child(ui::faint(k, format!("{whose}; refreshes every 2 s; planted pages highlighted")))).child(log)
}
