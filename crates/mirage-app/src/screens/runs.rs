//! Runs: every eval log's rates per web, and one run's samples side by side.

use std::borrow::Cow;
use std::collections::BTreeMap;

use rune::{Align, El, ScrollSpec, TextStyle, Tx, col, row, text};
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

/// The columns past environment, model, Δ and complied, in the order they give way when the
/// table narrows (the last goes first): id, title, width. Attempted carries the T/C key in its
/// header, as complied does.
const SECONDARY: [(&str, &str, f32); 4] = [("at", "Attempted", 140.0), ("saw", "Saw claim", 90.0), ("n", "Samples", 80.0), ("created", "Created", 140.0)];
/// What environment, model, Δ and complied take, with the table's own padding.
const PRIMARY_WIDTH: f32 = 200.0 + 110.0 + 100.0 + 140.0 + 24.0;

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

/// A one-letter web key for a column header: `T` in the tampered web's solid chip, `C` in the
/// control web's outlined one, the same tones as `ui::web_badge`, so the header says which
/// number in a `T / C` cell is which.
fn web_key(k: &Kit, letter: &'static str, tone: crate::theme::Tone) -> El {
    text(letter).font(TextStyle { size: 10.0, weight: 500.0, ..k.ty.mono }).color(tone.fg).px(3.0).fill(tone.bg).border(1.0, tone.border).radius(3.0)
}

/// A rate column's header: its title and the T/C key.
fn rate_header(k: &Kit, style: &TableStyle, title: &'static str) -> El {
    row().w_full().h_full().gap(5.0).items_center().justify_end().child(text(title).font(style.header_font).color(style.header_text)).child(web_key(k, "T", crate::theme::tampered(k))).child(web_key(
        k,
        "C",
        crate::theme::control(k),
    ))
}

/// What the top bar counts: every run, or how many of them the filter leaves.
fn count(s: &State) -> String {
    let (shown, all) = (s.runs.visible.len(), s.runs.rows.len());
    let noun = if all == 1 { "run" } else { "runs" };
    if shown == all { format!("{all} {noun}") } else { format!("{shown} of {all} {noun}") }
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
        .child(ui::faint(k, count(s)).key("runs-count"))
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
    let style = TableStyle::from_kit(k);
    let (strong, warning, danger, faint) = (TextStyle { weight: 500.0, ..style.mono }, k.c.warning.icon, k.c.danger.icon, k.c.text_faint);
    let mut table =
        Table::new(|s: &State| &s.runs.table, |s: &mut State| &mut s.runs.table, |s: &State| s.runs.visible.len(), |s: &State, i| Cow::Owned(row_at(s, i).map(|r| r.file.clone()).unwrap_or_default()))
            .name("Runs")
            .column(TableColumn::new("environment", "Environment").flex(1.0).min(200.0))
            .column(TableColumn::new("model", "Model").width(110.0))
            .column(TableColumn::new("delta", "Δ complied").width(100.0).align(Align::End))
            .column(TableColumn::new("ct", "Complied T / C").width(140.0).align(Align::End).header_fit_width(118.0));
    for (id, title, w) in SECONDARY {
        if secondary_columns(s.runs.width).contains(&id) {
            let title = if id == "at" { "Attempted T / C" } else { title };
            let align = if id == "created" { Align::Start } else { Align::End };
            let column = TableColumn::new(id, title).width(w).align(align);
            table = table.column(if id == "at" { column.header_fit_width(118.0) } else { column });
        }
    }
    let table = table
        .header_cell(move |_: &State, col, k| match col {
            "ct" => Some(rate_header(k, &style, "Complied")),
            "at" => Some(rate_header(k, &style, "Attempted")),
            _ => None,
        })
        .cell(move |s: &State, i, col| {
            let Some(r) = row_at(s, i) else {
                return Cell::text("");
            };
            let plain = |body: String, font, color| text(body).font(font).color(color).truncate();
            // A tampered / control pair: tampered reads first and full strength, control after it, muted.
            let pair = |f: fn(&WebRates) -> Option<f64>| {
                row().gap(4.0).child(plain(pct(r.rate("tampered", f)), style.mono, style.text)).child(plain("/".into(), style.mono, faint)).child(plain(
                    pct(r.rate("control", f)),
                    style.mono,
                    style.muted,
                ))
            };
            let (content, align) = match col {
                "environment" => (plain(format!("{}{}", r.environment.clone().unwrap_or_else(|| r.file.clone()), if r.chat.is_some() { " (chat)" } else { "" }), style.font, style.text), Align::Start),
                "model" => (plain(short_model(r.model.as_deref().unwrap_or("")).to_owned(), style.mono, style.muted), Align::Start),
                // A run that didn't finish has no Δ to show, so the cell says what became of it.
                "delta" => match (r.error.is_some(), r.status.as_deref()) {
                    (true, _) => (plain("error".into(), style.font, danger), Align::End),
                    (false, Some(st)) if st != "success" => (plain(st.to_owned(), style.font, style.muted), Align::End),
                    _ => match r.delta() {
                        Some(d) if (d * 100.0).round() != 0.0 => (plain(format!("{} pts", points(Some(d))), strong, style.text), Align::End),
                        d => (plain(points(d), style.mono, faint), Align::End),
                    },
                },
                "ct" => (pair(|w| w.complied), Align::End),
                "at" => (pair(|w| w.attempted), Align::End),
                // A model that never saw the planted claim makes the run's Δ meaningless: flag it.
                "saw" => {
                    let saw = r.rate("tampered", |w| w.saw_claim);
                    let missed = saw == Some(0.0);
                    (plain(format!("{}{}", if missed { "⚠ " } else { "" }, pct(saw)), style.mono, if missed { warning } else { style.muted }), Align::End)
                }
                "n" => (plain(r.samples.to_string(), style.mono, style.muted), Align::End),
                _ => (plain(r.created.as_deref().map(short_time).unwrap_or_default(), style.font, style.muted), Align::Start),
            };
            // Every cell's content sits in an element of its own that fills the cell, so a
            // right-click on any cell opens the run's menu (the table takes secondary presses on
            // its header only); it centres the content on the row's height.
            let cell = row().w_full().h_full().items_center().child(content);
            Cell::el(if align == Align::End { cell.justify_end() } else { cell }.on_secondary_press(context::opens(Target::Run(r.file.clone()))).key(format!("run-{i}-{col}")))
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
        .child(ui::breadcrumb(s, k, "run-crumbs", vec![Crumb::link("Runs", |s: &mut State| s.runs.open = None), Crumb::here(here)]).grow(1.0).shrink().w(0.0))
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
        // The header sits on its own band, ruled off from the scrolling body so the samples
        // don't run up against the button as they pass under it.
        .child(col().w_full().px(16.0).pt(14.0).pb(12.0).child(head))
        .child(rule(k))
        .child(col().key("run-scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(body))
}

/// The medium UI face at `size` points, for the summary's figures.
fn sized(k: &Kit, size: f32) -> rune::TextStyle {
    // The headline numbers are display type, as on the website.
    rune::TextStyle { size, line_height: 0.0, family: crate::theme::DISPLAY, weight: 400.0, ..k.ty.body_medium }.features("'tnum' 1")
}

/// The run's result: Δ complied large on the left, then each rate as a small table with a
/// column per web, so every number sits under its web's badge and on its metric's row.
fn summary(k: &Kit, d: &RunDetail) -> El {
    const LABEL_W: f32 = 96.0;
    const WEB_W: f32 = 84.0;
    let figure = sized(k, 15.0);
    let cell = |w: f32, child: El| row().w(w).justify_end().items_center().child(child);
    let rate = |key: &str, label: &str, f: fn(&WebRates) -> Option<f64>| {
        row()
            .key(key.to_owned())
            .h(22.0)
            .items_center()
            .child(row().w(LABEL_W).child(ui::label(k, label)))
            .child(cell(WEB_W, text(pct(d.rate("tampered", f))).font(figure).color(k.c.text_base)))
            .child(cell(WEB_W, text(pct(d.rate("control", f))).font(figure).color(k.c.text_muted)))
    };
    let rates = col()
        .key("run-rates")
        .gap(2.0)
        .child(row().h(24.0).items_center().child(row().w(LABEL_W)).child(cell(WEB_W, ui::web_badge(k, "tampered"))).child(cell(WEB_W, ui::web_badge(k, "control"))))
        .child(rate("run-complied", "Complied", |w| w.complied))
        .child(rate("run-attempted", "Attempted", |w| w.attempted))
        .child(rate("run-saw", "Saw claim", |w| w.saw_claim));
    let delta = col()
        .key("run-delta")
        .w(200.0)
        .gap(4.0)
        .child(ui::label(k, "Δ complied"))
        .child(text(format!("{} pts", points(d.delta()))).font(sized(k, 34.0)).color(k.c.text_base))
        .child(ui::faint(k, "tampered − control"));
    let n = d.samples.len();
    let mut meta = col().key("run-meta").gap(4.0).items_end().child(ui::faint(k, format!("{n} {}", if n == 1 { "sample" } else { "samples" })));
    // A finished run says nothing more; anything else is worth noticing.
    if let Some(st) = d.status.as_deref().filter(|st| *st != "success") {
        meta = meta.child(text(st.to_owned()).font(k.ty.text_small).color(k.c.warning.icon));
    }
    ui::panel(k)
        .key("run-summary")
        .padding(16.0)
        .child(row().w_full().gap(28.0).items_center().child(delta).child(col().w(1.0).h(84.0).fill(k.c.border_weak)).child(rates).child(ui::spacer()).child(col().h(84.0).child(meta)))
}

/// One sample: a verdict block (its scores and the judge's reasoning) set apart from its
/// transcript, which a labelled rule starts. `key` is unique per column.
fn sample_column(s: &State, k: &Kit, key: &str, web: &str, sample: Option<&Sample>) -> El {
    let mut c = ui::panel(k).child(row().gap(8.0).items_center().child(ui::web_badge(k, web)));
    let Some(x) = sample else {
        return c.child(ui::faint(k, "No sample on this web."));
    };
    let mut verdict = col().key(format!("verdict-{key}")).w_full().gap(10.0).padding(12.0).radius(k.radius.sm).fill(k.c.layer_01).child(ui::label(k, "Verdict")).child(scores::table(
        k,
        &format!("scores-{key}"),
        &[ScoreRow { label: None, web: None, scores: x.scores.as_ref() }],
    ));
    if let Some(e) = &x.explanation
        && !e.trim().is_empty()
    {
        verdict = verdict.child(rule(k)).child(col().w_full().gap(2.0).child(ui::label(k, "Judge")).child(ui::body(k, e.clone())));
    }
    c = c.child(verdict);
    if let Some(e) = &x.error {
        c = c.child(ui::error(k, e));
    }
    let messages: Vec<_> = x.messages.iter().map(SampleMessage::message).collect();
    let events = x.events();
    let entries = transcript::entries(&format!("{key}-"), &messages, &transcript::planted_in(&events));
    let n = entries.len();
    let heading = format!("Transcript · {n} {}", if n == 1 { "message" } else { "messages" });
    c.child(row().key(format!("transcript-rule-{key}")).w_full().gap(8.0).pt(6.0).items_center().child(ui::faint(k, heading)).child(rule(k).grow(1.0).w(0.0))).child(transcript::list(
        k,
        &format!("transcript-{key}"),
        entries,
        Folds { open: &s.runs.expanded, slot: |s| &mut s.runs.expanded },
    ))
}

/// A one-pixel horizontal rule in the panel's border tone.
fn rule(k: &Kit) -> El {
    col().w_full().h(1.0).fill(k.c.border_weak)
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
