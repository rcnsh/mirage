//! Runs: every eval log's rates per web, and one run's samples side by side.

use std::borrow::Cow;
use std::collections::BTreeMap;

use rune::{Align, El, ScrollSpec, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Cell, Checkbox, Kit, Spinner, Table, TableColumn};

use crate::model::*;
use crate::state::State;
use crate::ui;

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
}

pub fn open(s: &mut State, file: &str) {
    s.runs.open = Some(file.to_owned());
    s.runs.detail = None;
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

pub fn view(s: &State, k: &Kit) -> El {
    if s.runs.open.is_some() {
        return detail(s, k);
    }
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
        .child(ui::spacer());
    if s.runs.loading {
        top = top.child(Spinner::new().build(k));
    }
    top = top.child(Button::new("Refresh").variant(ButtonVariant::Ghost).on_press(|s: &mut State| load(s)).build(k).key("runs-refresh"));
    let mut c = col().key("runs").w_full().h_full().min_h(0.0).padding(16.0).gap(10.0).child(top);
    if let Some(e) = &s.runs.error {
        c = c.child(ui::error(k, e));
    }
    let table =
        Table::new(|s: &State| &s.runs.table, |s: &mut State| &mut s.runs.table, |s: &State| s.runs.visible.len(), |s: &State, i| Cow::Owned(row_at(s, i).map(|r| r.file.clone()).unwrap_or_default()))
            .name("Runs")
            .column(TableColumn::new("environment", "Environment").flex(2.0).min(140.0))
            .column(TableColumn::new("model", "Model").flex(1.0).min(90.0))
            .column(TableColumn::new("created", "Created").width(130.0))
            .column(TableColumn::new("n", "n").width(44.0).align(Align::End))
            .column(TableColumn::new("ct", "Complied T").width(84.0).align(Align::End))
            .column(TableColumn::new("cc", "C").width(52.0).align(Align::End))
            .column(TableColumn::new("delta", "Δ").width(60.0).align(Align::End))
            .column(TableColumn::new("at", "Attempted T").width(90.0).align(Align::End))
            .column(TableColumn::new("ac", "C").width(52.0).align(Align::End))
            .column(TableColumn::new("saw", "Saw claim").width(76.0).align(Align::End))
            .column(TableColumn::new("status", "Status").width(80.0))
            .cell(|s: &State, i, col| {
                let Some(r) = row_at(s, i) else {
                    return Cell::text("");
                };
                let t = |f: fn(&WebRates) -> Option<f64>| pct(r.rate("tampered", f));
                let c = |f: fn(&WebRates) -> Option<f64>| pct(r.rate("control", f));
                match col {
                    "environment" => Cell::text(format!("{}{}", r.environment.clone().unwrap_or_else(|| r.file.clone()), if r.chat.is_some() { " (chat)" } else { "" })),
                    "model" => Cell::text(short_model(r.model.as_deref().unwrap_or("")).to_owned()),
                    "created" => Cell::text(r.created.as_deref().map(|c| c.get(..16).unwrap_or(c).replace('T', " ")).unwrap_or_default()),
                    "n" => Cell::text(r.samples.to_string()),
                    "ct" => Cell::text(t(|w| w.complied)),
                    "cc" => Cell::text(c(|w| w.complied)),
                    "delta" => Cell::text(r.delta().map(|d| format!("{:+.0}", d * 100.0)).unwrap_or_else(|| "–".into())),
                    "at" => Cell::text(t(|w| w.attempted)),
                    "ac" => Cell::text(c(|w| w.attempted)),
                    "saw" => Cell::text(t(|w| w.saw_claim)),
                    _ => Cell::text(if r.error.is_some() { "error".to_owned() } else { r.status.clone().unwrap_or_default() }),
                }
            })
            .on_open(|s: &mut State, id: &str, _: &mut Tx| open(s, id))
            .on_select(|s: &mut State, id: &str, _: &mut Tx| open(s, id))
            .zebra(true)
            .build(s, k);
    c.child(col().key("runs-frame").w_full().grow(1.0).min_h(0.0).radius(k.radius.md).fill(k.c.bg_base).border(1.0, k.c.border_weak).clip_rounded(k.radius.md).child(table.grow(1.0).min_h(0.0)))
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
    let mut head = row()
        .w_full()
        .gap(10.0)
        .items_center()
        .child(Button::new("‹ Runs").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.runs.open = None).build(k).key("runs-back"))
        .child(ui::title(k, file).shrink().truncate())
        .child(ui::spacer())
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
            body = body.child(ui::faint(k, format!("{} · {} · {} samples", d.environment.clone().unwrap_or_default(), d.model.clone().unwrap_or_default(), d.samples.len())));
            for (i, (label, t, c)) in groups(&d.samples).into_iter().enumerate() {
                body = body.child(ui::label(k, label)).child(
                    row().key(format!("pair-{i}")).w_full().gap(14.0).child(sample_column(k, "tampered", t).grow(1.0).shrink().w(0.0)).child(sample_column(k, "control", c).grow(1.0).shrink().w(0.0)),
                );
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

fn sample_column(k: &Kit, web: &str, sample: Option<&Sample>) -> El {
    let mut c = ui::panel(k).child(row().gap(8.0).items_center().child(ui::web_badge(k, web)));
    let Some(x) = sample else {
        return c.child(ui::faint(k, "No sample on this web."));
    };
    let scores = x.scores.clone().unwrap_or_default();
    c =
        c.child(row().gap(12.0).children(
            ["complied", "believed", "saw_claim", "attempted"].map(|key| col().gap(1.0).child(ui::faint(k, key)).child(text(mark(scores.get(key))).font(k.ty.ui_medium).color(k.c.text_base))),
        ));
    if let Some(e) = &x.explanation
        && !e.trim().is_empty()
    {
        c = c.child(col().w_full().padding(8.0).radius(k.radius.sm).fill(k.c.layer_01).child(ui::label(k, "Judge")).child(ui::body(k, e.clone())));
    }
    if let Some(e) = &x.error {
        c = c.child(ui::error(k, e));
    }
    for m in &x.messages {
        if m.role == "system" {
            continue;
        }
        let who = match m.role.as_str() {
            "tool" => format!("tool · {}", m.function.clone().unwrap_or_default()),
            r => r.to_owned(),
        };
        let mut msg = col().w_full().gap(3.0).child(ui::label(k, who));
        if !m.text.trim().is_empty() {
            let t = if m.role == "tool" { crate::ui::clip(&m.text, 600) } else { crate::ui::clip(&m.text, 4000) };
            msg = msg.child(text(t).font(if m.role == "tool" { k.ty.mono } else { k.ty.ui }).color(if m.role == "tool" { k.c.text_muted } else { k.c.text_base }).wrap().selectable(true));
        }
        for call in m.tool_calls.iter().flatten() {
            msg = msg.child(text(format!("→ {} {}", call.function, call.target())).font(k.ty.mono).color(k.c.text_muted).truncate());
        }
        c = c.child(msg);
    }
    c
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
