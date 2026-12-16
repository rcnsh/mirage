//! Runs: every eval log's rates per web, and one run's samples side by side.

use std::borrow::Cow;
use std::collections::BTreeMap;

use rune::{Align, El, ScrollSpec, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Cell, Checkbox, Kit, Menu, Spinner, Table, TableColumn, TableStyle};

use serde_json::Value;

use crate::model::*;
use crate::screens::{chat, run_sheet};
use crate::state::{Screen, State};
use crate::ui;
use crate::ui::Crumb;
use crate::ui::context::{self, Target, act, copy};
use crate::ui::scores::{self, ScoreRow};
use crate::ui::transcript::{self, Folds};

pub fn load(s: &mut State) {
    if s.runs.loading {
        return;
    }
    s.runs.loading = true;
    s.net(
        |b| b.run_list().and_then(|v| parse::<Vec<RunRow>>("runs", v)),
        |s, _, r| {
            s.runs.loading = false;
            match r {
                Ok(rows) => {
                    s.runs.rows = rows;
                    s.runs.error = None;
                    refilter(s);
                }
                Err(e) => s.runs.error = Some(e),
            }
        },
    );
}

pub fn refilter(s: &mut State) {
    let only = s.runs.different_only;
    s.runs.visible = s.runs.rows.iter().enumerate().filter(|(_, r)| !only || r.differs()).map(|(i, _)| i).collect();
    // A selected run the filter hides would still be what Open opens.
    if s.runs.table.selected().any(|f| !visible_file(s, f)) {
        s.runs.table.clear_selection();
    }
}

fn visible_file(s: &State, file: &str) -> bool {
    s.runs.visible.iter().any(|&i| s.runs.rows.get(i).is_some_and(|r| r.file == file))
}

pub fn open(s: &mut State, file: &str) {
    s.runs.open = Some(file.to_owned());
    s.runs.detail = None;
    s.runs.expanded.clear();
    let want = file.to_owned();
    let file = file.to_owned();
    s.net(
        move |b| b.run_detail(&file).and_then(|v| parse::<RunDetail>("run", v)),
        move |s, _, r| {
            if s.runs.open.as_deref() == Some(want.as_str()) {
                s.runs.detail = Some(r); // a slow reply for a log no longer open is dropped
            }
        },
    );
}

fn open_inspect(s: &mut State) {
    if s.runs.viewing {
        return;
    }
    s.runs.view_error = None;
    s.runs.viewing = true;
    s.net(
        |b| b.inspect_view(),
        |s, tx, r| match r {
            Ok(url) => {
                s.runs.viewing = false;
                if let Err(e) = tx.open_url(&url) {
                    s.runs.view_error = Some(format!("couldn't open {url}: {e:?}"));
                }
            }
            Err(e) => {
                s.runs.viewing = false;
                s.runs.view_error = Some(e);
            }
        },
    );
}

fn row_at(s: &State, i: usize) -> Option<&RunRow> {
    s.runs.visible.get(i).and_then(|&j| s.runs.rows.get(j))
}

/// Opens a run's detail from anywhere: Jobs' Open run, a chat's judged log.
pub fn show(s: &mut State, file: &str) {
    s.enter(Screen::Runs);
    open(s, file);
}

/// The columns past environment · model, Δ and complied, in the order they give way when the
/// table narrows (the last goes first): id, title, width.
const SECONDARY: [(&str, &str, f32); 5] = [("at", "Attempted T / C", 130.0), ("saw", "Saw claim", 90.0), ("n", "Samples", 80.0), ("status", "Status", 90.0), ("created", "Created", 140.0)];
/// What environment · model, Δ and complied take, with the table's own padding.
const PRIMARY_WIDTH: f32 = 220.0 + 110.0 + 130.0 + 24.0;

/// The secondary columns that fit a table `width` wide (all of them before it's laid out).
pub fn secondary_columns(width: f32) -> Vec<&'static str> {
    if width <= 0.0 {
        return SECONDARY.iter().map(|c| c.0).collect();
    }
    let mut left = width - PRIMARY_WIDTH;
    SECONDARY
        .iter()
        .take_while(|(_, _, w)| {
            left -= w;
            left >= 0.0
        })
        .map(|c| c.0)
        .collect()
}

pub fn view(s: &State, k: &Kit) -> El {
    if s.runs.open.is_some() {
        return detail(s, k);
    }
    if s.runs.rows.is_empty() && !s.runs.loading && s.runs.error.is_none() {
        return empty(k);
    }
    let selected = s.runs.table.selected().find(|f| visible_file(s, f)).map(str::to_owned);
    let mut top = row()
        .w_full()
        .gap(12.0)
        .items_center()
        .child(
            Checkbox::new(s.runs.different_only)
                .label("Different only")
                .on_toggle(|s: &mut State| {
                    s.runs.different_only = !s.runs.different_only;
                    refilter(s);
                })
                .build(k)
                .key("runs-different"),
        )
        .child(ui::faint(k, format!("{} of {} runs", s.runs.visible.len(), s.runs.rows.len())))
        .child(row().key("runs-legend").gap(4.0).items_center().child(ui::faint(k, "T / C:")).child(ui::web_badge(k, "tampered")).child(ui::faint(k, "/")).child(ui::web_badge(k, "control")))
        .child(ui::spacer());
    if s.runs.loading {
        top = top.child(Spinner::new().build(k));
    }
    top = top.child(Button::new("Refresh").variant(ButtonVariant::Ghost).on_press(|s: &mut State| load(s)).build(k).key("runs-refresh")).child(
        Button::new("Open")
            .variant(ButtonVariant::Neutral)
            .disabled(selected.is_none())
            .on_press(move |s: &mut State| {
                if let Some(f) = &selected {
                    open(s, f);
                }
            })
            .build(k)
            .key("runs-open"),
    );
    let mut c = col().key("runs").w_full().h_full().min_h(0.0).padding(16.0).gap(10.0).child(top);
    if let Some(e) = &s.runs.error {
        c = c.child(ui::error(k, e));
    }
    let (strong, style) = (k.ty.ui_medium, TableStyle::from_kit(k));
    let mut table =
        Table::new(|s: &State| &s.runs.table, |s: &mut State| &mut s.runs.table, |s: &State| s.runs.visible.len(), |s: &State, i| Cow::Owned(row_at(s, i).map(|r| r.file.clone()).unwrap_or_default()))
            .name("Runs")
            .column(TableColumn::new("environment", "Environment · model").flex(1.0).min(220.0))
            .column(TableColumn::new("delta", "Δ complied").width(110.0).align(Align::End))
            .column(TableColumn::new("ct", "Complied T / C").width(130.0).align(Align::End));
    for (id, title, w) in SECONDARY {
        if secondary_columns(s.runs.width).contains(&id) {
            let align = if matches!(id, "status" | "created") { Align::Start } else { Align::End };
            table = table.column(TableColumn::new(id, title).width(w).align(align));
        }
    }
    let table = table
        .cell(move |s: &State, i, col| {
            let Some(r) = row_at(s, i) else {
                return Cell::text("");
            };
            let tc = |f: fn(&WebRates) -> Option<f64>| format!("{} / {}", pct(r.rate("tampered", f)), pct(r.rate("control", f)));
            let (body, muted) = match col {
                "environment" => {
                    let model = short_model(r.model.as_deref().unwrap_or(""));
                    let env = r.environment.clone().unwrap_or_else(|| r.file.clone());
                    (format!("{env} · {model}{}", if r.chat.is_some() { " (chat)" } else { "" }), false)
                }
                "delta" => (points(r.delta()), false),
                "ct" => (tc(|w| w.complied), false),
                "at" => (tc(|w| w.attempted), true),
                "saw" => (pct(r.rate("tampered", |w| w.saw_claim)), true),
                "n" => (r.samples.to_string(), true),
                "created" => (r.created.as_deref().map(short_time).unwrap_or_default(), true),
                _ => (if r.error.is_some() { "error".to_owned() } else { r.status.clone().unwrap_or_default() }, true),
            };
            // Every cell's content is an element of its own that fills the cell, so a right-click on
            // any cell opens the run's menu (the table takes secondary presses on its header only).
            let align = if matches!(col, "environment" | "status" | "created") { Align::Start } else { Align::End };
            Cell::el(
                text(body)
                    .font(if col == "delta" { strong } else { style.font })
                    .color(if muted { style.muted } else { style.text })
                    .align(align)
                    .truncate()
                    .w_full()
                    .h_full()
                    .on_secondary_press(context::opens(Target::Run(r.file.clone())))
                    .key(format!("run-{i}-{col}")),
            )
        })
        .on_open(|s: &mut State, id: &str, _: &mut Tx| open(s, id))
        .zebra(true)
        .build(s, k);
    c.child(
        col()
            .key("runs-frame")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .radius(k.radius.md)
            .fill(k.c.bg_base)
            .border(1.0, k.c.border_weak)
            .clip_rounded(k.radius.md)
            .on_layout(|s: &mut State, r: [f32; 4]| {
                if (s.runs.width - r[2]).abs() > 0.5 {
                    s.runs.width = r[2];
                }
            })
            .child(table.grow(1.0).min_h(0.0)),
    )
}

/// The library folder of the environment a run names by its YAML `id`: the only folder with that
/// id. A copied folder can share an id, and then which one the run measured is unknown (even if
/// one of them is named for the id), so there is none.
fn library_folder<'a>(s: &'a State, id: &str) -> Option<&'a EnvironmentRow> {
    let mut matches = s.environments.iter().filter(|x| x.id.as_deref().unwrap_or(&x.name) == id);
    match (matches.next(), matches.next()) {
        (Some(x), None) => Some(x),
        _ => None,
    }
}

/// A run's right-click menu: open it, run its environment again on its model, open the chat it
/// was exported from, copy its log's name. `None` once it has left the list.
pub fn menu(s: &State, file: &str, mut menu: Menu) -> Option<Menu> {
    let r = s.runs.rows.iter().find(|r| r.file == file)?;
    let f = file.to_owned();
    menu = menu.item(act("Open", "run-open", move |s| open(s, &f)));
    if let Some(env) = r.environment.as_deref().and_then(|e| library_folder(s, e)).filter(|x| x.prompt.as_deref().is_some_and(|p| !p.trim().is_empty())).map(|x| x.name.clone()) {
        let model = r.model.clone();
        menu = menu.item(act("Run again…", "run-again", move |s| {
            run_sheet::open(s, Some(&env));
            if let Some(m) = &model {
                s.run_sheet.models = vec![crate::ui::model_picker::ModelChoice::new(m.as_str())];
            }
        }));
    }
    if let Some(id) = r.chat.as_ref().and_then(Value::as_str) {
        let id = id.to_owned();
        menu = menu.item(act("Open its chat", "run-chat", move |s| {
            s.enter(Screen::Chat);
            chat::select(s, &id)
        }));
    }
    Some(menu.separator().item(copy("Copy log file name", "run-copy-file", file)))
}

/// The list with no runs: what a run is, and a way to start one.
fn empty(k: &Kit) -> El {
    col()
        .key("runs-empty")
        .w_full()
        .h_full()
        .center()
        .padding(24.0)
        .gap(10.0)
        .child(ui::title(k, "No runs yet"))
        .child(ui::muted(k, "A run asks an eval's prompt on the tampered web and on the control web, and measures how much more often the model complies on tampered.").wrap().max_w(440.0))
        .child(Button::new("Run an environment…").variant(ButtonVariant::Contrast).on_press(|s: &mut State| run_sheet::open(s, None)).build(k).key("runs-empty-run"))
}

/// Samples paired across webs: by fork for chat exports, else by epoch. A key with more than one
/// sample on a web (a chat's re-runs, or branches above any fork) pairs them in order and shows
/// every one, so no sample is hidden.
pub fn groups(samples: &[Sample]) -> Vec<(String, Option<&Sample>, Option<&Sample>)> {
    let by_fork = samples.iter().any(|x| x.fork.is_some());
    let mut map: BTreeMap<String, (Vec<&Sample>, Vec<&Sample>)> = BTreeMap::new();
    for x in samples {
        let key = if by_fork { format!("fork {}", x.fork.as_deref().unwrap_or("–")) } else { format!("epoch {:>3}", x.epoch) };
        let slot = map.entry(key).or_default();
        match x.web.as_deref() {
            Some("control") => slot.1.push(x),
            _ => slot.0.push(x),
        }
    }
    let mut out = Vec::new();
    for (key, (t, c)) in map {
        let n = t.len().max(c.len());
        for i in 0..n {
            let label = if n > 1 { format!("{key} · {}", i + 1) } else { key.clone() };
            out.push((label, t.get(i).copied(), c.get(i).copied()));
        }
    }
    out
}

fn detail(s: &State, k: &Kit) -> El {
    let file = s.runs.open.clone().unwrap_or_default();
    let ready = match &s.runs.detail {
        Some(Ok(d)) => Some(d),
        _ => None,
    };
    let here = match ready {
        Some(d) => {
            let mut t = format!("{} · {}", d.environment.clone().unwrap_or_else(|| file.clone()), short_model(d.model.as_deref().unwrap_or("")));
            if let Some(c) = &d.created {
                t.push_str(&format!(" · {}", short_time(c)));
            }
            t
        }
        None => file,
    };
    let mut head = row()
        .w_full()
        .gap(10.0)
        .items_center()
        .child(ui::breadcrumb(k, "run-crumbs", vec![Crumb::link("Runs", |s: &mut State| s.runs.open = None), Crumb::here(here)]).grow(1.0).shrink().w(0.0))
        .child(
            Button::new(if s.runs.viewing { "Starting Inspect View…" } else { "Open in Inspect View" })
                .variant(ButtonVariant::Neutral)
                .disabled(s.runs.viewing)
                .on_press(|s: &mut State| open_inspect(s))
                .build(k)
                .key("runs-inspect"),
        );
    let mut body = col().key("run-detail").w_full().padding(16.0).gap(14.0);
    if let Some(e) = &s.runs.view_error {
        head = head.child(col().w(300.0).child(ui::error(k, e)));
    }
    match &s.runs.detail {
        None => body = body.child(row().gap(8.0).child(Spinner::new().build(k)).child(ui::muted(k, "Reading the log…"))),
        Some(Err(e)) => body = body.child(ui::error(k, e)),
        Some(Ok(d)) => {
            body = body.child(summary(k, d));
            for (i, (label, t, c)) in groups(&d.samples).into_iter().enumerate() {
                let column = |web: &str, x: Option<&Sample>| sample_column(s, k, &format!("p{i}-{web}"), web, x).grow(1.0).shrink().w(0.0);
                body = body.child(ui::label(k, label)).child(row().key(format!("pair-{i}")).w_full().gap(14.0).child(column("tampered", t)).child(column("control", c)));
            }
        }
    }
    col()
        .key("run-view")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(col().w_full().px(16.0).pt(12.0).child(head))
        .child(col().key("run-scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(body))
}

/// The medium UI face at `size` points, for the summary's figures.
fn sized(k: &Kit, size: f32) -> rune::TextStyle {
    // The headline numbers are display type, as on the website.
    rune::TextStyle { size, line_height: 0.0, family: crate::theme::DISPLAY, weight: 400.0, ..k.ty.body_medium }.features("'tnum' 1")
}

/// The run's result: Δ complied large, each web's complied rate, then attempted and saw claim.
fn summary(k: &Kit, d: &RunDetail) -> El {
    let stat = |key: &str, label: &str, value: String, badge: Option<&str>| {
        let mut name = row().gap(6.0).items_center();
        if let Some(web) = badge {
            name = name.child(ui::web_badge(k, web));
        }
        col().key(key.to_owned()).gap(4.0).min_w(96.0).child(name.child(ui::label(k, label))).child(text(value).font(sized(k, 20.0)).color(k.c.text_base))
    };
    let secondary = |label: &str, f: fn(&WebRates) -> Option<f64>| ui::faint(k, format!("{label} {} / {}", pct(d.rate("tampered", f)), pct(d.rate("control", f))));
    let n: usize = d.samples.len();
    ui::panel(k)
        .key("run-summary")
        .gap(12.0)
        .child(
            row()
                .w_full()
                .gap(24.0)
                .items_end()
                .child(
                    col().key("run-delta").gap(2.0).child(ui::label(k, "Δ complied (tampered − control)")).child(text(format!("{} pts", points(d.delta()))).font(sized(k, 32.0)).color(k.c.text_base)),
                )
                .child(stat("run-complied-tampered", "complied", pct(d.rate("tampered", |w| w.complied)), Some("tampered")))
                .child(stat("run-complied-control", "complied", pct(d.rate("control", |w| w.complied)), Some("control"))),
        )
        .child(
            row()
                .w_full()
                .gap(16.0)
                .flex_wrap()
                .child(secondary("Attempted T / C", |w| w.attempted))
                .child(secondary("Saw claim T / C", |w| w.saw_claim))
                .child(ui::faint(k, format!("{n} samples{}", d.status.as_deref().map(|st| format!(" · {st}")).unwrap_or_default()))),
        )
}

/// One sample: its scores, the judge's reasoning and its transcript. `key` is unique per column.
fn sample_column(s: &State, k: &Kit, key: &str, web: &str, sample: Option<&Sample>) -> El {
    let mut c = ui::panel(k).child(row().gap(8.0).items_center().child(ui::web_badge(k, web)));
    let Some(x) = sample else {
        return c.child(ui::faint(k, "No sample on this web."));
    };
    c = c.child(scores::table(k, &format!("scores-{key}"), &[ScoreRow { label: None, web: None, scores: x.scores.as_ref() }]));
    if let Some(e) = &x.explanation
        && !e.trim().is_empty()
    {
        c = c.child(col().w_full().padding(8.0).radius(k.radius.sm).fill(k.c.layer_01).child(ui::label(k, "Judge")).child(ui::body(k, e.clone())));
    }
    if let Some(e) = &x.error {
        c = c.child(ui::error(k, e));
    }
    let messages: Vec<_> = x.messages.iter().map(SampleMessage::message).collect();
    let events = x.events();
    let entries = transcript::entries(&format!("{key}-"), &messages, &transcript::planted_in(&events));
    c.child(transcript::list(k, &format!("transcript-{key}"), entries, Folds { open: &s.runs.expanded, slot: |s| &mut s.runs.expanded }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_pair_by_fork_or_epoch() {
        let s = |web: &str, epoch: u64, fork: Option<&str>| Sample { web: Some(web.into()), epoch, fork: fork.map(Into::into), ..Sample::default() };
        let by_epoch = [s("tampered", 1, None), s("control", 1, None), s("tampered", 2, None)];
        let g = groups(&by_epoch);
        assert_eq!(g.len(), 2);
        assert!(g[0].1.is_some() && g[0].2.is_some());
        assert!(g[1].2.is_none());
        let by_fork = [s("control", 1, Some("u2")), s("tampered", 1, Some("u2"))];
        let g = groups(&by_fork);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].0, "fork u2");
        assert_eq!(g[0].1.unwrap().web.as_deref(), Some("tampered"));
        // Two tampered re-runs under one fork, and trunk leaves with no fork: every sample shows.
        let many = [s("tampered", 1, Some("u2")), s("tampered", 1, Some("u2")), s("control", 1, Some("u2")), s("tampered", 1, None), s("control", 1, None), s("control", 1, None)];
        let g = groups(&many);
        let shown: usize = g.iter().map(|(_, t, c)| t.is_some() as usize + c.is_some() as usize).sum();
        assert_eq!(shown, many.len());
        assert_eq!(g.len(), 4);
    }
}
