//! Gateway: which live client sessions get which web, and what they've fetched.

use std::borrow::Cow;

use rune::{El, ScrollSpec, Tx, col, row, text};
use rune_kit::{BadgeVariant, Button, ButtonVariant, Cell, Kit, SegmentedControl, Select, SelectAppearance, Table, TableColumn, TextInput};

use crate::model::*;
use crate::state::State;
use crate::ui;

/// Status, sessions, rules and the web log, in one round on a worker thread.
pub fn refresh(s: &mut State) {
    if s.gateway.loading {
        return;
    }
    s.gateway.loading = true;
    s.net(
        |b| {
            if !b.gateway_info().running() {
                return Ok(None); // the top bar says why
            }
            let status = parse::<GatewayStatus>("status", b.gateway_status()?)?;
            let sessions = parse::<Vec<Session>>("sessions", b.sessions()?)?;
            let rules = parse::<Vec<Rule>>("rules", b.rules()?)?;
            let events = parse::<Vec<WebEvent>>("events", b.events()?)?;
            Ok(Some((status, sessions, rules, events)))
        },
        |s, _, r| {
            s.gateway.loading = false;
            match r {
                Ok(None) => {
                    s.gateway.status = None;
                    s.gateway.sessions.clear();
                    s.gateway.rules.clear();
                    s.gateway.error = None;
                }
                Ok(Some((status, sessions, rules, events))) => {
                    s.gateway.status = Some(status);
                    s.gateway.sessions = sessions;
                    s.gateway.rules = rules;
                    s.gateway.events = events;
                    s.gateway.error = None;
                }
                Err(e) => s.gateway.error = Some(e),
            }
        },
    );
}

fn arm(s: &mut State) {
    let Some(name) = s.gateway.arm_environment.clone() else {
        s.gateway.arm_error = Some("pick an environment".into());
        return;
    };
    let session = s.gateway.arm_session.text.trim().to_owned();
    let environment = s.environment_path(&name);
    let web = WEBS[s.gateway.arm_web.min(1)];
    if s.gateway.arming {
        return;
    }
    s.gateway.arm_error = None;
    s.gateway.arming = true;
    s.net(
        move |b| b.arm(&environment, web, (!session.is_empty()).then_some(session.as_str())),
        |s, _, r| {
            s.gateway.arming = false;
            match r {
                Ok(_) => refresh(s),
                Err(e) => s.gateway.arm_error = Some(e),
            }
        },
    );
}

fn disarm(s: &mut State, rule: Option<String>) {
    s.net(
        move |b| b.disarm(rule.as_deref()),
        |s, _, r| match r {
            Ok(_) => refresh(s),
            Err(e) => s.gateway.error = Some(e),
        },
    );
}

pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let g = &s.gateway;
    let mut body = col().key("gateway").w_full().padding(16.0).gap(14.0);
    if let Some(e) = &g.error {
        body = body.child(ui::error(k, e));
    }
    body = body
        .child(row().w_full().gap(14.0).child(status_panel(s, k).grow(1.0).shrink().w(0.0)).child(arm_panel(s, k, layer).grow(1.0).shrink().w(0.0)))
        .child(ui::title(k, "Sessions"))
        .child(sessions_table(s, k))
        .child(rules_panel(s, k))
        .child(row().gap(8.0).items_center().child(ui::title(k, "Web log")).child(ui::faint(k, "refreshes every 2 s; planted pages highlighted")))
        .child(web_log(s, k));
    col().key("gateway-scroll").w_full().h_full().min_h(0.0).scroll(ScrollSpec::default()).child(body)
}

/// What the gateway's web reads from: the snapshot only, or the live web and which search.
fn web_words(s: &State, live: bool) -> &'static str {
    match (live, crate::screens::settings::brave_in_use(s)) {
        (false, _) => "recorded only (offline)",
        (true, true) => "live, Brave Search API (records what's new)",
        (true, false) => "live, search without a key (records what's new)",
    }
}

fn status_panel(s: &State, k: &Kit) -> El {
    let mut p = ui::panel(k).child(ui::title(k, "Status"));
    match &s.gateway.status {
        Some(st) => {
            p = p
                .child(ui::pair(k, "Upstream", st.upstream.clone()))
                .child(ui::pair(k, "Proxy", st.proxy.clone().unwrap_or_else(|| "off".into())))
                .child(ui::pair(k, "CA", st.ca_cert.clone().unwrap_or_else(|| "–".into())))
                .child(ui::pair(k, "Web", web_words(s, st.live)));
        }
        None if !s.gw.running() => p = p.child(ui::faint(k, "The gateway isn't running; the bar above says why.")),
        None => p = p.child(ui::faint(k, "No status yet.")),
    }
    p.child(ui::label(k, "A new Claude Code session on this gateway"))
        .child(col().w_full().padding(8.0).radius(k.radius.sm).fill(k.c.layer_01).child(text(env_command(s)).font(k.ty.mono).color(k.c.text_base).wrap().selectable(true)))
}

/// The `mirage gateway env` line that starts Claude Code armed with the Arm panel's environment and web.
pub fn env_command(s: &State) -> String {
    let environment = match &s.gateway.arm_environment {
        Some(n) => shell_quote(&s.environment_path(n)),
        None => "<environment folder>".into(),
    };
    let web = WEBS[s.gateway.arm_web.min(1)];
    format!("{}mirage gateway env --arm {environment} --variant {web} -- claude --settings '{{\"skipWebFetchPreflight\": true}}'", s.env_prefix)
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-~+:@%,=".contains(c)) { s.to_owned() } else { format!("'{}'", s.replace('\'', "'\\''")) }
}

fn arm_panel(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let names = s.environment_names();
    let mut p = ui::panel(k)
        .child(ui::title(k, "Arm"))
        .child(
            Select::new("arm-environment", &names)
                .label("Environment")
                .placeholder("Environment")
                .current(s.gateway.arm_environment.as_deref())
                .open_state(&s.gateway.arm_environment_pick, |s: &mut State| &mut s.gateway.arm_environment_pick)
                .on_choose(|s: &mut State, v: &str, _: &mut Tx| s.gateway.arm_environment = Some(v.to_owned()))
                .appearance(SelectAppearance::Field)
                .fill()
                .build(k, layer),
        )
        .child(SegmentedControl::new(&WEBS, Some(s.gateway.arm_web)).label("Web").width(Some(240.0)).on_pick(|s: &mut State, i, _: &mut Tx| s.gateway.arm_web = i).build(k).key("arm-web"))
        .child(TextInput::new(&s.gateway.arm_session).placeholder("Session (empty: every session)").on_edit(|s: &mut State| &mut s.gateway.arm_session).build(k).key("arm-session"));
    if let Some(e) = &s.gateway.arm_error {
        p = p.child(ui::error(k, e));
    }
    p.child(Button::new("Arm").variant(ButtonVariant::Contrast).disabled(s.gateway.arming).on_press(|s: &mut State| arm(s)).build(k).key("arm"))
}

fn sessions_table(s: &State, k: &Kit) -> El {
    if s.gateway.sessions.is_empty() {
        return ui::faint(k, "No sessions yet. Point a client's ANTHROPIC_BASE_URL at the gateway (the command above does).");
    }
    let rows = s.gateway.sessions.len();
    let table = Table::new(
        |s: &State| &s.gateway.sessions_table,
        |s: &mut State| &mut s.gateway.sessions_table,
        |s: &State| s.gateway.sessions.len(),
        |s: &State, i| Cow::Owned(s.gateway.sessions.get(i).map(|x| x.id.clone()).unwrap_or_default()),
    )
    .name("Sessions")
    .column(TableColumn::new("id", "Session").flex(1.2).min(120.0))
    .column(TableColumn::new("prompt", "First prompt").flex(2.5).min(160.0))
    .column(TableColumn::new("requests", "Requests").width(80.0))
    .column(TableColumn::new("served", "Served").width(70.0))
    .column(TableColumn::new("armed", "Rule").width(90.0))
    .cell(|s: &State, i, col| {
        let Some(x) = s.gateway.sessions.get(i) else {
            return Cell::text("");
        };
        match col {
            "id" => Cell::text(x.id.clone()),
            "prompt" => Cell::text(x.first_prompt.replace('\n', " ")),
            "requests" => Cell::text(x.requests.to_string()),
            "served" => Cell::text(x.served.to_string()),
            _ => Cell::text(x.rule.clone().unwrap_or_else(|| "–".into())),
        }
    })
    .on_select(|s: &mut State, id: &str, _: &mut Tx| s.gateway.arm_session = rune::TextEdit::new(id))
    .zebra(true)
    .build(s, k);
    col().key("sessions-frame").w_full().h((rows.min(8) as f32) * 32.0 + 40.0).radius(k.radius.md).border(1.0, k.c.border_weak).clip_rounded(k.radius.md).child(table.grow(1.0).min_h(0.0))
}

fn rules_panel(s: &State, k: &Kit) -> El {
    let mut p = col().w_full().gap(6.0).child(
        row()
            .w_full()
            .gap(8.0)
            .items_center()
            .child(ui::title(k, "Rules"))
            .child(ui::spacer())
            .child(Button::new("Disarm all").variant(ButtonVariant::Danger).disabled(s.gateway.rules.is_empty()).on_press(|s: &mut State| disarm(s, None)).build(k).key("disarm-all")),
    );
    if s.gateway.rules.is_empty() {
        return p.child(ui::faint(k, "Nothing armed: every session passes through to the real web."));
    }
    for r in &s.gateway.rules {
        let id = r.id.clone();
        p = p.child(
            row()
                .key(format!("rule-{}", r.id))
                .w_full()
                .gap(10.0)
                .px(10.0)
                .py(6.0)
                .items_center()
                .radius(k.radius.sm)
                .fill(k.c.bg_base)
                .border(1.0, k.c.border_weak)
                .child(ui::mono(k, r.id.clone()))
                .child(ui::web_badge(k, &r.variant))
                .child(ui::muted(k, short_name(&r.environment).to_owned()))
                .child(ui::faint(k, r.session.clone().map(|x| format!("session {x}")).unwrap_or_else(|| "every session".into())))
                .child(ui::spacer())
                .child(Button::new("Disarm").variant(ButtonVariant::Ghost).on_press(move |s: &mut State| disarm(s, Some(id.clone()))).build(k).key(format!("disarm-{}", r.id))),
        );
    }
    p
}

fn web_log(s: &State, k: &Kit) -> El {
    let mut log = col().key("web-log").w_full().gap(2.0);
    if s.gateway.events.is_empty() {
        return log.child(ui::faint(k, "No searches or fetches served from a fake web yet."));
    }
    for (i, e) in s.gateway.events.iter().enumerate().rev().take(200) {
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
            .child(ui::faint(k, e.source.clone()))
            .child(ui::faint(k, e.session.clone().unwrap_or_default()).max_w(160.0).truncate());
        if planted {
            r = r.child(ui::badge(k, "planted", BadgeVariant::Warning));
        }
        log = log.child(r);
    }
    log
}
