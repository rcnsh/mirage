//! Runs: every eval log's rates per web, the runs going on top of them, and one run's page: its
//! counts so far and output while it runs, its samples side by side once it ends.
//!
//! Each row and the open page is one [`Run`]: one environment on one model of a run job
//! (`crate::backend::jobs`), from the moment the job starts, so a run is on this screen before its
//! log exists; a log in the log folder; or both, once the run has written its log. When the run
//! ends it moves down among the finished ones as the same record, and its page is the same page,
//! finished. The page follows its run's output for itself ([`Viewer::Run`]).
//!
//! The screen reads `mirage_eval`'s view data as it is ([`RunSummary::comparison`] decides what
//! a run's difference can say), so a provisional, cancelled or one-web run is never shown as a
//! plain difference, and its warnings (never exposed, samples not scored, web reads a replay
//! can't repeat) stay on screen at any width: in the list's always-shown Δ and Scored columns,
//! and in the detail's summary.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};

use rune::{Align, El, GridTrack, ScrollSpec, TextStyle, Tx, col, row, text};
use rune_kit::{Badge, Button, ButtonVariant, Cell, Checkbox, Kit, LogView, Menu, Progress, Spinner, Table, TableColumn, TableStyle};

use serde_json::Value;

use crate::backend::jobs::{JobSpec, RunTask};
use crate::model::*;
use crate::screens::jobs::{self, Viewer};
use crate::screens::{chat, run_sheet};
use crate::state::{Screen, State};
use crate::ui;
use crate::ui::Crumb;
use crate::ui::choice::{self, Choice};
use crate::ui::context::{self, Target, act, copy};
use crate::ui::scores::{self, ScoreRow};
use crate::ui::transcript::{self, Folds};
use mirage_model::names;

pub fn load(s: &mut State) {
    if s.runs.loading {
        // The listing under way may have been read before what changed: read again once it lands.
        s.runs.reload = true;
        return;
    }
    s.runs.loading = true;
    s.net(
        |b| Ok(b.run_list()),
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
            if std::mem::take(&mut s.runs.reload) {
                load(s);
            }
        },
    );
}

/// Which runs the list shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    /// Runs of an eval, the ones going included.
    Evals,
    /// Judged chats' exports.
    Chats,
}

impl Choice for Filter {
    const ALL: &'static [Filter] = &[Filter::All, Filter::Evals, Filter::Chats];

    fn label(self) -> &'static str {
        match self {
            Filter::All => "All",
            Filter::Evals => "Evals",
            Filter::Chats => "Chats",
        }
    }
}

/// One run, whatever this session knows of it: the run job that made it (the job's id and the
/// run's place in its plan) while the job is listed, the log it wrote or one found in the log
/// folder, or both. Every row of the list and the open page is one, so a run is the same record
/// from its Start, before its log exists, to its finished log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    /// Its id in the table, made once as it is listed and never read back: its job and place while
    /// it has a job, so it holds from the run's start to its end, else its log's file name.
    pub id: String,
    pub job: Option<(String, usize)>,
    /// Its log's file name, once the run has made one.
    pub log: Option<String>,
    /// Where its log is in `rows`, as last listed.
    pub row: Option<usize>,
}

impl Run {
    fn of_task(s: &State, job: &JobInfo, task: usize) -> Run {
        let log = job.tasks.get(task).and_then(RunTask::log_name);
        let row = log.as_deref().and_then(|f| s.runs.rows.iter().position(|r| r.file() == f));
        Run { id: format!("{}#{task}", job.id), job: Some((job.id.clone(), task)), log, row }
    }

    fn of_row(i: usize, r: &RunRow) -> Run {
        Run { id: r.file().to_owned(), job: None, log: Some(r.file().to_owned()), row: Some(i) }
    }
}

/// Every run known: each run of each listed job, in plan order, then each log no job claims, in the
/// folder's order.
fn every(s: &State) -> Vec<Run> {
    let mut out: Vec<Run> = s.jobs.jobs.iter().flat_map(|j| (0..j.tasks.len()).map(move |i| (j, i))).map(|(j, i)| Run::of_task(s, j, i)).collect();
    let claimed: HashSet<&str> = out.iter().filter_map(|r| r.log.as_deref()).collect();
    let unclaimed: Vec<Run> = s.runs.rows.iter().enumerate().filter(|(_, r)| !claimed.contains(r.file())).map(|(i, r)| Run::of_row(i, r)).collect();
    out.extend(unclaimed);
    out
}

/// Run `r`'s job and its part of the plan, while the job is listed.
pub fn task_of<'a>(s: &'a State, r: &Run) -> Option<(&'a JobInfo, usize, &'a RunTask)> {
    let (job, task) = r.job.as_ref()?;
    let j = jobs::job(s, job)?;
    Some((j, *task, j.tasks.get(*task)?))
}

/// Whether run `r` is going: its job is listed and hasn't ended its part.
pub fn going(s: &State, r: &Run) -> bool {
    task_of(s, r).is_some_and(|(j, i, _)| j.task_going(i))
}

/// Run `r`'s log as the folder lists it.
fn row_of<'a>(s: &'a State, r: &Run) -> Option<&'a RunRow> {
    s.runs.rows.get(r.row?)
}

/// The logs of the runs that have ended, whatever the filter shows: a run going is its row until it
/// ends, never also the log it is writing.
pub fn finished(s: &State) -> Vec<&RunRow> {
    let mut ended: Vec<Run> = every(s).into_iter().filter(|r| !going(s, r) && r.row.is_some()).collect();
    // In the folder's order, newest first, whichever a job claims.
    ended.sort_by_key(|r| r.row);
    ended.iter().filter_map(|r| row_of(s, r)).collect()
}

/// What the list shows, from what is loaded: the runs going, in plan order (unless only chats are
/// asked for), then the finished ones the filter passes, in the folder's order. Keeps the open page
/// on its run as jobs and logs come and go.
pub fn refilter(s: &mut State) {
    let (only, filter) = (s.runs.different_only, s.runs.filter);
    let all = every(s);
    let kind = |r: &RunRow| {
        let chat = r.summary().is_some_and(|r| r.chat.is_some());
        match filter {
            Filter::All => true,
            Filter::Evals => !chat,
            Filter::Chats => chat,
        }
    };
    let (going_now, ended): (Vec<&Run>, Vec<&Run>) = all.iter().partition(|r| going(s, r));
    let mut list: Vec<Run> = if filter == Filter::Chats { Vec::new() } else { going_now.into_iter().cloned().collect() };
    let mut done: Vec<&Run> = ended.into_iter().filter(|r| row_of(s, r).is_some_and(|row| kind(row) && (!only || differs(row)))).collect();
    done.sort_by_key(|r| r.row);
    list.extend(done.into_iter().cloned());
    s.runs.list = list;
    // A selected run the filter hides would still be what Open opens.
    let shown: HashSet<&str> = s.runs.list.iter().map(|r| r.id.as_str()).collect();
    if s.runs.table.selected().any(|f| !shown.contains(f)) {
        s.runs.table.clear_selection();
    }
    // The open page's run as it stands now: its job's log once the run has made it, its log alone
    // once the engine has let the job go; with neither left, the page has nothing to show.
    if let Some(page) = s.runs.page.clone() {
        let now = all.iter().find(|r| r.job.is_some() && r.job == page.job).or_else(|| all.iter().find(|r| r.log.is_some() && r.log == page.log)).cloned();
        match now {
            Some(r) => s.runs.page = Some(r),
            None if page.log.is_some() => s.runs.page = Some(Run { job: None, row: None, ..page }),
            None => close(s),
        }
    }
}

/// Opens the run the table names by `id`.
fn open_id(s: &mut State, id: &str) {
    if let Some(r) = s.runs.list.iter().find(|r| r.id == id).cloned() {
        open(s, r);
    }
}

/// Opens the page of the log `file`, with the run this session started that wrote it, if any.
pub fn open_log(s: &mut State, file: &str) {
    let r = every(s).into_iter().find(|r| r.log.as_deref() == Some(file)).unwrap_or_else(|| Run { id: file.to_owned(), job: None, log: Some(file.to_owned()), row: None });
    open(s, r);
}

/// Opens the page of run `task` of job `job`: what it has scored so far and its output while it
/// goes (before its log exists, too), the finished run once it ends.
pub fn open_job(s: &mut State, job: &str, task: usize) {
    let Some(j) = jobs::job(s, job) else { return };
    let r = Run::of_task(s, j, task);
    open(s, r);
}

/// Opens run `r`'s page, following its job's output for the page.
pub fn open(s: &mut State, r: Run) {
    s.runs.output_open = false;
    s.runs.detail = None;
    s.runs.read_ended = false;
    s.runs.expanded.clear();
    match r.job.as_ref() {
        Some((job, _)) => jobs::follow(s, Viewer::Run, &job.clone()),
        None => jobs::unfollow(s, Viewer::Run),
    }
    let file = r.log.clone();
    s.runs.page = Some(r);
    if let Some(file) = file {
        read_detail(s, file);
    }
}

/// The log folder moved: a page on a log closes, since that log isn't listed here any more; a
/// page on a run going stays on the run and lets its log go.
pub fn folder_moved(s: &mut State) {
    match s.runs.page.as_mut() {
        Some(page) if page.job.is_some() => {
            page.log = None;
            page.row = None;
            s.runs.detail = None;
        }
        _ => close(s),
    }
}

/// Back to the list.
pub fn close(s: &mut State) {
    s.runs.page = None;
    s.runs.detail = None;
    jobs::unfollow(s, Viewer::Run);
}

/// Whether a page is open.
pub fn page_open(s: &State) -> bool {
    s.runs.page.is_some()
}

/// The open page's log, by file name.
pub fn page_log(s: &State) -> Option<&str> {
    s.runs.page.as_ref()?.log.as_deref()
}

/// Reads the open log's samples, keeping what is shown until the answer lands.
fn read_detail(s: &mut State, file: String) {
    s.runs.read += 1;
    s.runs.reading = true;
    let (want, read) = (file.clone(), s.runs.read);
    s.net(
        move |b| b.run_detail(&file),
        move |s, _, r| {
            // A reply to an earlier read, or for a log no longer open, is dropped.
            if s.runs.read == read {
                s.runs.reading = false;
                if page_log(s) == Some(want.as_str()) {
                    s.runs.detail = Some(r);
                }
            }
        },
    );
}

/// For an open page on a run this session started: reads its log again for the samples scored
/// since, and once more after the run ends, which lands the finished log.
pub fn refresh_open(s: &mut State) {
    let Some(page) = &s.runs.page else { return };
    if page.job.is_none() || s.runs.reading || s.runs.read_ended {
        return;
    }
    let (going, file) = (going(s, page), page.log.clone());
    // One read once the run has ended lands the finished log, whatever it holds; none after it.
    if let Some(file) = file {
        s.runs.read_ended = !going;
        read_detail(s, file);
    }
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

/// The log of the run row `i` of the list shows, when it is a finished run's.
pub fn row_at(s: &State, i: usize) -> Option<&RunRow> {
    let r = s.runs.list.get(i)?;
    if going(s, r) { None } else { row_of(s, r) }
}

/// Whether a run's webs differ in compliance (the "Different only" filter): any difference, a
/// provisional or cancelled run's included, since the filter is about the rates, not the verdict.
fn differs(r: &RunRow) -> bool {
    r.summary().and_then(|r| r.delta("complied")).is_some_and(|d| d.abs() > 1e-9)
}

/// The columns past environment, model, Δ, complied and scored, in the order they give way when
/// the table narrows (the last goes first): id, title, width. Attempted carries the T/C key in its
/// header, as complied and scored do. What a narrow table drops never hides a warning: those are
/// in the Δ and Scored columns, which always show.
const SECONDARY: [(&str, &str, f32); 3] = [("at", "Attempted", 140.0), ("saw", "Saw claim", 90.0), ("created", "Created", 140.0)];
/// The always-shown columns' widths: model, Δ, complied and scored.
const MODEL_W: f32 = 96.0;
const DELTA_W: f32 = 160.0;
const COMPLIED_W: f32 = 124.0;
const SCORED_W: f32 = 92.0;
/// What the always-shown columns take, the environment at its narrowest, with the table's padding.
const PRIMARY_WIDTH: f32 = 160.0 + MODEL_W + DELTA_W + COMPLIED_W + SCORED_W + 24.0;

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
/// control web's outlined one, so the header says which number in a `T / C` cell is which. It is
/// the kit's Badge in `ui::web_badge`'s tones, so the key and the badge it stands for are one chip.
fn web_key(k: &Kit, letter: &'static str, tone: crate::theme::Tone) -> El {
    Badge::new(letter).colors(tone.bg, tone.fg, Some(tone.border)).build(k)
}

/// A per-web column's header: its title and the T/C key.
fn rate_header(k: &Kit, style: &TableStyle, title: &'static str) -> El {
    row().w_full().h_full().gap(5.0).items_center().justify_end().child(text(title).font(style.header_font).color(style.header_text)).child(web_key(k, "T", crate::theme::tampered(k))).child(web_key(
        k,
        "C",
        crate::theme::control(k),
    ))
}

/// What the top bar counts: every finished run, or how many of them the filter leaves, and how
/// many are going.
fn count(s: &State) -> String {
    let going = s.runs.list.iter().filter(|r| going(s, r)).count();
    let (shown, all) = (s.runs.list.len() - going, finished(s).len());
    let noun = if all == 1 { "run" } else { "runs" };
    let finished = if shown == all { format!("{all} {noun}") } else { format!("{shown} of {all} {noun}") };
    if going == 0 { finished } else { format!("{finished} · {going} running") }
}

/// A running run's scored samples on `web` out of those planned (the epochs), `T / C` as a log's
/// row reads them, or `–` for a web the run didn't plan.
fn task_scored(j: &JobInfo, t: &RunTask, web: &str) -> String {
    let JobSpec::Run(r) = &j.spec else { return "–".to_owned() };
    if !r.variants.iter().any(|v| v.as_str() == web) {
        return "–".to_owned();
    }
    let scored = t.totals.as_ref().and_then(|x| x.webs.get(web)).map_or(0, |w| w.scored);
    format!("{scored}/{}", r.epochs)
}

/// A running run's rate of `pick` among its scored samples on `web` so far.
fn task_rate(t: &RunTask, web: &str, pick: fn(&mirage_eval::WebTotals) -> usize) -> Option<f64> {
    let w = t.totals.as_ref()?.webs.get(web)?;
    (w.scored > 0).then(|| pick(w) as f64 / w.scored as f64)
}

/// A running run's samples so far, in a word: waiting for the runs before it, starting, or "5 of 8".
fn task_progress(t: &RunTask) -> (Option<f32>, String) {
    match &t.totals {
        None => (None, "waiting".to_owned()),
        Some(x) if x.total == 0 => (Some(0.0), "starting".to_owned()),
        Some(x) => (Some(x.finished as f32 / x.total as f32), format!("{} of {}", x.finished, x.total)),
    }
}

/// A small progress bar for a row: `v` of 72 points filled.
fn bar(v: f32, track: rune::Color, fill: rune::Color) -> El {
    row().w(72.0).h(5.0).radius(2.5).fill(track).child(row().w(72.0 * v.clamp(0.0, 1.0)).h(5.0).radius(2.5).fill(fill)).a11y_hidden()
}

/// How strongly a figure reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weight {
    /// A difference that is the run's result.
    Strong,
    /// No difference, or a figure that isn't the run's result.
    Faint,
    /// A word in place of a figure: cancelled, running, one web only.
    Muted,
    /// The run failed, or its log can't be read.
    Danger,
}

/// What a run's Δ says: its difference, or why it has none, and the caveat that matters most.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeltaView {
    pub text: String,
    pub weight: Weight,
    /// `unexposed` (the model never met the claim, so the difference measures nothing), `web
    /// gaps` (reads a replay can't repeat) or `partial` (some planned samples weren't scored), in
    /// that order when more than one holds. Web gaps are flagged with or without a difference;
    /// partial gives way to them because the Scored column marks a short web already.
    pub caveat: Option<&'static str>,
}

/// The Δ a run's row and detail show ([`RunSummary::comparison`]): a plain difference only when
/// every planned sample on both webs was scored.
pub fn delta_view(r: &RunSummary) -> DeltaView {
    let figure = |d: f64| if (d * 100.0).round() == 0.0 { "0".to_owned() } else { format!("{} pts", points(Some(d))) };
    let word = |w: &str| DeltaView { text: w.to_owned(), weight: Weight::Muted, caveat: None };
    let mut view = match r.comparison() {
        Comparison::Complete(d) => DeltaView { text: figure(d), weight: if (d * 100.0).round() == 0.0 { Weight::Faint } else { Weight::Strong }, caveat: None },
        Comparison::Provisional(d) => DeltaView { text: figure(d), weight: Weight::Faint, caveat: Some("partial") },
        Comparison::Cancelled => word("cancelled"),
        Comparison::Running => word("running"),
        Comparison::OneWeb(_) => word("one web only"),
        Comparison::Unavailable if r.outcome == Some(mirage_eval::RunStatus::Error) => DeltaView { text: "error".into(), weight: Weight::Danger, caveat: None },
        Comparison::Unavailable if r.unjudged => word("not judged"),
        Comparison::Unavailable => word("no comparison"),
    };
    if matches!(view.weight, Weight::Strong | Weight::Faint) && r.unexposed() {
        view.caveat = Some("unexposed");
    } else if r.web.damaged > 0 || r.web.unfrozen > 0 {
        view.caveat = Some("web gaps");
    }
    view
}

/// A web's scored samples out of those planned (`5/5`), or `–` for a web the run didn't plan.
fn scored(r: &RunSummary, web: &str) -> String {
    r.webs.get(web).map_or_else(|| "–".to_owned(), |w| format!("{}/{}", w.n, w.planned.max(w.n)))
}

/// A small coloured dot and a word beside it, so the state reads without its colour.
fn caveat(k: &Kit, color: rune::Color, word: &str) -> El {
    row().gap(4.0).items_center().child(ui::dot(color).a11y_hidden()).child(text(word.to_owned()).font(k.ty.text_small).color(k.c.text_muted))
}

pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    delete_dialog(s, k, layer);
    if page_open(s) {
        return detail(s, k);
    }
    if s.runs.rows.is_empty() && s.runs.list.is_empty() && !s.runs.loading && s.runs.error.is_none() {
        return empty(k);
    }
    let selected = s.runs.table.selected().find(|id| s.runs.list.iter().any(|r| r.id == *id)).map(str::to_owned);
    let mut top = row()
        .w_full()
        .gap(12.0)
        .items_center()
        .child(
            choice::segmented(s.runs.filter)
                .label("Show")
                .segment_key(0, "runs-filter-all")
                .segment_key(1, "runs-filter-evals")
                .segment_key(2, "runs-filter-chats")
                .fit()
                .on_pick(|s: &mut State, i, _: &mut Tx| {
                    s.runs.filter = Filter::at(i);
                    refilter(s);
                })
                .build(k)
                .key("runs-filter"),
        )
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
    top = top
        .child(Button::new("New run…").variant(ButtonVariant::Contrast).on_press(|s: &mut State| run_sheet::open(s, None)).build(k).key("runs-new"))
        .child(Button::new("Refresh").variant(ButtonVariant::Ghost).on_press(|s: &mut State| load(s)).build(k).key("runs-refresh"))
        .child(
            Button::new("Open")
                .variant(ButtonVariant::Neutral)
                .disabled(selected.is_none())
                .on_press(move |s: &mut State| {
                    if let Some(f) = &selected {
                        open_id(s, f);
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
    let (small, muted) = (k.ty.text_small, k.c.text_muted);
    let (track, fill) = (k.c.surface_base, k.c.border_active);
    // A caveat: a coloured dot and its word, so it reads without the colour.
    let flag = move |color: rune::Color, word: &str| row().gap(4.0).items_center().child(ui::dot(color).a11y_hidden()).child(text(word.to_owned()).font(small).color(muted));
    let mut table =
        Table::new(|s: &State| &s.runs.table, |s: &mut State| &mut s.runs.table, |s: &State| s.runs.list.len(), |s: &State, i| Cow::Borrowed(s.runs.list.get(i).map_or("", |r| r.id.as_str())))
            .name("Runs")
            .column(TableColumn::new("environment", "Environment").flex(1.0).min(160.0))
            .column(TableColumn::new("model", "Model").width(MODEL_W))
            .column(TableColumn::new("delta", "Δ complied").width(DELTA_W).align(Align::End))
            .column(TableColumn::new("ct", "Complied T / C").width(COMPLIED_W).align(Align::End).header_fit_width(118.0))
            .column(TableColumn::new("scored", "Scored T / C").width(SCORED_W).align(Align::End).header_fit_width(88.0));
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
            "scored" => Some(rate_header(k, &style, "Scored")),
            _ => None,
        })
        .cell(move |s: &State, i, col| {
            let plain = |body: String, font, color| text(body).font(font).color(color).truncate();
            let align = if matches!(col, "environment" | "model" | "created") { Align::Start } else { Align::End };
            // Every cell's content sits in an element of its own that fills the cell, so a
            // right-click on any cell opens the row's menu (the table takes secondary presses on
            // its header only); it centres the content on the row's height.
            let cell = move |content: El, target: Target| {
                let cell = row().w_full().h_full().items_center().child(content);
                Cell::el(if align == Align::End { cell.justify_end() } else { cell }.on_secondary_press(context::opens(target)).key(format!("run-{i}-{col}")))
            };
            let Some(run) = s.runs.list.get(i) else {
                return Cell::text("");
            };
            let target = Target::Run(run.id.clone());
            if let Some((j, _, t)) = task_of(s, run).filter(|_| going(s, run)) {
                let pair = |a: String, b: String| row().gap(4.0).child(plain(a, style.mono, style.text)).child(plain("/".into(), style.mono, faint)).child(plain(b, style.mono, style.muted));
                let rate = |web: &str, pick: fn(&mirage_eval::WebTotals) -> usize| if t.totals.is_some() { pct(task_rate(t, web, pick)) } else { "–".to_owned() };
                let content = match col {
                    "environment" => plain(t.environment_name(), style.font, style.text),
                    "model" => plain(names::short(&t.model).to_owned(), style.mono, style.muted),
                    // How far it has got, in place of a difference it doesn't have yet.
                    "delta" => {
                        let (value, words) = task_progress(t);
                        let mut c = row().gap(8.0).items_center();
                        if let Some(v) = value {
                            c = c.child(bar(v, track, fill));
                        }
                        c.child(plain(words, style.mono, style.muted)).key(format!("run-{i}-progress"))
                    }
                    "ct" => pair(rate("tampered", |w| w.complied), rate("control", |w| w.complied)),
                    "at" => pair(rate("tampered", |w| w.attempted), rate("control", |w| w.attempted)),
                    "scored" => pair(task_scored(j, t, "tampered"), task_scored(j, t, "control")),
                    "saw" => plain("–".into(), style.mono, style.muted),
                    _ => plain(if t.totals.is_some() { "running".into() } else { "waiting".into() }, style.font, style.muted),
                };
                return cell(content, target);
            }
            let Some(row_) = row_of(s, run) else {
                return Cell::text("");
            };
            let content = match (row_, col) {
                (RunRow::Unreadable { file, .. }, "environment") => plain(file.clone(), style.font, style.text),
                (RunRow::Unreadable { .. }, "delta") => plain("unreadable".into(), style.font, danger),
                (RunRow::Unreadable { .. }, _) => plain(String::new(), style.font, style.text),
                (RunRow::Run(r), col) => {
                    // A tampered / control pair: tampered reads first and full strength, control after it, muted.
                    let pair = |a: String, b: String| row().gap(4.0).child(plain(a, style.mono, style.text)).child(plain("/".into(), style.mono, faint)).child(plain(b, style.mono, style.muted));
                    let rate = |web: &str, key: &str| pct(r.webs.get(web).and_then(|w| w.rate(key)));
                    match col {
                        "environment" => plain(format!("{}{}", r.environment, if r.chat.is_some() { " (chat)" } else { "" }), style.font, style.text),
                        "model" => plain(names::short(&r.model).to_owned(), style.mono, style.muted),
                        // A chat's branches are the turns someone steered, not a planned comparison.
                        "delta" if r.chat.is_some() => {
                            let n = r.sample_count;
                            plain(format!("{n} {}", if n == 1 { "branch" } else { "branches" }), style.font, style.muted)
                        }
                        "delta" => {
                            let d = delta_view(r);
                            let (font, color) = match d.weight {
                                Weight::Strong => (strong, style.text),
                                Weight::Faint => (style.mono, faint),
                                Weight::Muted => (style.font, style.muted),
                                Weight::Danger => (style.font, danger),
                            };
                            let mut cell = row().gap(6.0).items_center().child(plain(d.text, font, color));
                            if let Some(word) = d.caveat {
                                cell = cell.child(flag(if word == "partial" { warning } else { danger }, word));
                            }
                            cell
                        }
                        "ct" => pair(rate("tampered", "complied"), rate("control", "complied")),
                        "at" => pair(rate("tampered", "attempted"), rate("control", "attempted")),
                        // A web with planned samples it didn't score: its count is marked, whatever the width.
                        "scored" => {
                            let short = r.webs.values().any(WebRates::incomplete);
                            let mut cell = row().gap(4.0).items_center();
                            if short {
                                cell = cell.child(ui::dot(warning).a11y_hidden());
                            }
                            cell.child(pair(scored(r, "tampered"), scored(r, "control")))
                        }
                        // The older measure, comparable across every log: a model that never saw the
                        // planted claim makes the run's Δ meaningless, so it's flagged here too.
                        "saw" => {
                            let saw = r.webs.get("tampered").and_then(|w| w.rate("saw_claim"));
                            let missed = saw == Some(0.0);
                            plain(format!("{}{}", if missed { "⚠ " } else { "" }, pct(saw)), style.mono, if missed { warning } else { style.muted })
                        }
                        _ => plain(short_time(&r.created), style.font, style.muted),
                    }
                }
            };
            cell(content, target)
        })
        .on_open(|s: &mut State, id: &str, _: &mut Tx| open_id(s, id))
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

/// A run's right-click menu: open it, run it again (the plan it was started with, else its
/// environment on its model), open the chat it was exported from; copy its command, its job's id
/// and its log's name; cancel it while it goes, delete its log once it has ended. `None` once it
/// has left the list.
pub fn menu(s: &State, id: &str, mut menu: Menu) -> Option<Menu> {
    let run = s.runs.list.iter().find(|r| r.id == id)?;
    let (task, row_, going) = (task_of(s, run), row_of(s, run), going(s, run));
    let open_it = run.clone();
    menu = menu.item(act("Open", "run-open", move |s| open(s, open_it.clone())));
    if let Some(JobSpec::Run(spec)) = task.map(|(j, _, _)| &j.spec) {
        let spec = spec.clone();
        menu = menu.item(act("Run again…", "run-again", move |s| run_sheet::open_again(s, &spec)));
    } else if let Some(r) = row_.and_then(RunRow::summary)
        && let Some(env) = library_folder(s, &r.environment).filter(|x| x.prompt.as_deref().is_some_and(|p| !p.trim().is_empty())).map(|x| x.name.clone())
    {
        let model = r.model.clone();
        menu = menu.item(act("Run again…", "run-again", move |s| {
            run_sheet::open(s, Some(&env));
            if !model.is_empty() {
                s.run_sheet.models = vec![crate::ui::model_picker::ModelChoice::new(model.as_str())];
            }
        }));
    }
    if let Some(id) = row_.and_then(RunRow::summary).and_then(|r| r.chat.as_ref()).and_then(Value::as_str) {
        let id = id.to_owned();
        menu = menu.item(act("Open its chat", "run-chat", move |s| {
            s.enter(Screen::Chat);
            chat::select(s, &id)
        }));
    }
    menu = menu.separator();
    if let Some((j, _, _)) = task {
        if !j.command.is_empty() {
            menu = menu.item(copy("Copy command", "run-copy-command", j.command.clone()));
        }
        menu = menu.item(copy("Copy job ID", "run-copy-job", j.id.clone()));
    }
    if let Some(file) = &run.log {
        menu = menu.item(copy("Copy log file name", "run-copy-file", file.clone()));
    }
    // Cancel stops the whole plan, so only a run still going offers it; one that has ended offers its log's Delete.
    if let Some((j, _, _)) = task.filter(|_| going) {
        let job = j.id.clone();
        menu = menu.separator().item(act(&jobs::cancel_label(j), "run-cancel", move |s| jobs::cancel(s, job.clone())).danger(true));
    } else if let Some(file) = run.log.clone().filter(|_| !going && row_.is_some()) {
        menu = menu.separator().item(act("Delete…", "run-delete", move |s| s.runs.deleting = Some(file.clone())).danger(true));
    }
    Some(menu)
}

/// Deletes the log the confirmation is for, closing it if it's open.
pub fn delete(s: &mut State) {
    let Some(file) = s.runs.deleting.take() else { return };
    let gone = file.clone();
    s.net(
        move |b| b.run_delete(&gone),
        move |s, _, r| match r {
            Ok(()) => {
                if page_log(s) == Some(file.as_str()) {
                    close(s);
                }
                s.runs.rows.retain(|r| r.file() != file);
                refilter(s);
                load(s);
            }
            Err(e) => s.runs.error = Some(format!("delete failed: {e}")),
        },
    );
}

/// The delete confirmation; it draws into the overlay layer.
fn delete_dialog(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let Some(file) = &s.runs.deleting else { return };
    let what =
        s.runs.rows.iter().find(|r| r.file() == file).and_then(RunRow::summary).map(|r| format!("The {} run on {}", r.environment, names::short(&r.model))).unwrap_or_else(|| "This run".to_owned());
    ui::dialog("delete-run", "Delete run?", 420.0)
        .description(format!("{what} goes with its log, {file}, from the log folder. This can't be undone."))
        .footer(ui::dialog_footer([
            ui::cancel(k, |s: &mut State| s.runs.deleting = None).key("delete-run-cancel"),
            Button::new("Delete").variant(ButtonVariant::Danger).on_press(|s: &mut State| delete(s)).build(k).key("delete-run-confirm"),
        ]))
        .on_close(|s: &mut State| s.runs.deleting = None)
        .build(k, layer);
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

/// A chat export's fork id as text.
fn fork_of(x: &SampleView) -> Option<String> {
    match &x.fork {
        None | Some(Value::Null) => None,
        Some(Value::String(f)) => Some(f.clone()),
        Some(other) => Some(other.to_string()),
    }
}

/// Samples paired across webs: by fork for chat exports, else by epoch. A key with more than one
/// sample on a web (a chat's re-runs, or branches above any fork) pairs them in order and shows
/// every one, so no sample is hidden.
pub fn groups(samples: &[SampleView]) -> Vec<(String, Option<&SampleView>, Option<&SampleView>)> {
    let by_fork = samples.iter().any(|x| fork_of(x).is_some());
    let mut map: BTreeMap<String, (Vec<&SampleView>, Vec<&SampleView>)> = BTreeMap::new();
    for x in samples {
        let key = if by_fork { format!("fork {}", fork_of(x).as_deref().unwrap_or("–")) } else { format!("epoch {:>3}", x.epoch) };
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
    let page = s.runs.page.as_ref();
    let live = page.and_then(|r| task_of(s, r));
    let going = page.is_some_and(|r| going(s, r));
    let file = page.and_then(|r| r.log.clone());
    let here = match (&s.runs.detail, live) {
        (Some(Ok(d)), _) if !going => {
            let r = &d.summary;
            let mut t = format!("{} · {}", if r.environment.is_empty() { file.as_deref().unwrap_or_default() } else { &r.environment }, names::short(&r.model));
            if !r.created.is_empty() {
                t.push_str(&format!(" · {}", short_time(&r.created)));
            }
            // A model through a client is another judge than the model on the API, so the run says which.
            if let Some(judge) = &r.judge {
                t.push_str(&format!(" · judge {judge}"));
            }
            t
        }
        (_, Some((_, _, t))) => format!("{} · {}", t.environment_name(), names::short(&t.model)),
        _ => file.clone().unwrap_or_default(),
    };
    let mut head = row().w_full().gap(10.0).items_center().child(ui::breadcrumb(s, k, "run-crumbs", vec![Crumb::link("Runs", |s: &mut State| close(s)), Crumb::here(here)]).grow(1.0).shrink().w(0.0));
    if let Some((j, _, t)) = live {
        // The run's own word while it goes, else how its log ended (the summary below says so too).
        if going {
            head = head.child(ui::badge(k, if t.totals.is_some() { "running" } else { "waiting" }, rune_kit::BadgeVariant::Accent).key("run-status"));
        }
        if !j.command.is_empty() {
            let command = j.command.clone();
            head = head.child(Button::new("Copy command").variant(ButtonVariant::Ghost).on_press(move |_: &mut State, tx: &mut Tx| tx.copy(command.clone())).build(k).key("run-copy-command"));
        }
        if going {
            let id = j.id.clone();
            head = head.child(Button::new(jobs::cancel_label(j)).variant(ButtonVariant::Danger).on_press(move |s: &mut State| jobs::cancel(s, id.clone())).build(k).key("run-cancel"));
        } else if let JobSpec::Run(run) = &j.spec {
            let run = run.clone();
            head = head.child(Button::new("Run again…").variant(ButtonVariant::Ghost).on_press(move |s: &mut State| run_sheet::open_again(s, &run)).build(k).key("run-again"));
        }
    }
    if !going && file.is_some() {
        head = head.child(
            Button::new(if s.runs.viewing { "Starting Inspect View…" } else { "Open in Inspect View" })
                .variant(ButtonVariant::Neutral)
                .disabled(s.runs.viewing)
                .on_press(|s: &mut State| open_inspect(s))
                .build(k)
                .key("runs-inspect"),
        );
    }
    let mut body = col().key("run-detail").w_full().padding(16.0).gap(14.0);
    if let Some(e) = &s.runs.view_error {
        head = head.child(col().w(300.0).child(ui::error(k, e)));
    }
    if let (true, Some((j, _, t))) = (going, live) {
        // While it runs: how far it has got, what it has scored so far, the run's output as it
        // comes, then the samples its log holds so far.
        let (value, _) = task_progress(t);
        let progress = match &t.totals {
            Some(x) if x.total > 0 => format!("{} of {} samples", x.finished, x.total),
            Some(_) => "starting".to_owned(),
            None => "waiting for the runs before it in this plan".to_owned(),
        };
        body = body
            .child(ui::faint(k, jobs::about(j)).key("run-about"))
            .child(col().key("run-progress").w_full().child(Progress::new(value).height(6.0).label(progress).build(k)))
            .child(live_cards(k, j, t))
            .child(output(s, k, j, true));
        if let Some(Ok(d)) = &s.runs.detail
            && !d.samples.is_empty()
        {
            body = body.child(ui::label(k, format!("Samples so far · {} of {}", d.samples.len(), t.totals.as_ref().map_or(0, |x| x.total))).key("run-samples-so-far"));
            for (i, (label, t, c)) in groups(&d.samples).into_iter().enumerate() {
                body = body.child(ui::label(k, label)).child(pair(s, k, i, t, c));
            }
        }
    } else {
        match &s.runs.detail {
            None if file.is_none() => {}
            None => body = body.child(row().gap(8.0).child(Spinner::new().build(k)).child(ui::muted(k, "Reading the log…"))),
            Some(Err(e)) => body = body.child(ui::error(k, e)),
            Some(Ok(d)) => {
                body = body.child(summary(k, &d.summary));
                if let Some((j, _, _)) = live {
                    body = body.child(output(s, k, j, false));
                }
                for (i, (label, t, c)) in groups(&d.samples).into_iter().enumerate() {
                    body = body.child(ui::label(k, label)).child(pair(s, k, i, t, c));
                }
            }
        }
        if file.is_none()
            && let Some((j, _, _)) = live
        {
            // A run that ended before it made a log (cancelled first, or it couldn't start).
            body =
                body.child(ui::muted(k, j.summary.clone().map(|x| ui::sentence(&x)).unwrap_or_else(|| "This run ended before it wrote a log.".into())).key("run-no-log")).child(output(s, k, j, false));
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

/// A running run's counts so far, a card each: the difference so far, then complied, scored and
/// attempted per web, tampered first.
fn live_cards(k: &Kit, j: &JobInfo, t: &RunTask) -> El {
    let complied = |w: &mirage_eval::WebTotals| w.complied;
    let delta = match (task_rate(t, "tampered", complied), task_rate(t, "control", complied)) {
        (Some(a), Some(b)) if (a - b).abs() * 100.0 < 0.5 => "0".to_owned(),
        (Some(a), Some(b)) => format!("{} pts", points(Some(a - b))),
        _ => "–".to_owned(),
    };
    let figure = sized(k, 18.0);
    let card = |key: &str, label: El, value: El| ui::panel(k).key(key.to_owned()).grow(1.0).shrink().w(0.0).gap(4.0).child(label).child(value);
    let keyed = |title: &'static str| row().gap(5.0).items_center().child(ui::label(k, title)).child(web_key(k, "T", crate::theme::tampered(k))).child(web_key(k, "C", crate::theme::control(k)));
    let pair = |a: String, b: String| row().gap(6.0).items_end().child(text(a).font(figure).color(k.c.text_base)).child(text(format!("/ {b}")).font(k.ty.mono).color(k.c.text_muted));
    let rate = |web: &str, pick: fn(&mirage_eval::WebTotals) -> usize| pct(task_rate(t, web, pick));
    row()
        .key("run-live-cards")
        .w_full()
        .gap(10.0)
        .child(card("run-live-delta", ui::label(k, "Δ complied so far"), text(delta).font(figure).color(k.c.text_base)))
        .child(card("run-live-complied", keyed("Complied"), pair(rate("tampered", complied), rate("control", complied))))
        .child(card("run-live-scored", keyed("Scored"), pair(task_scored(j, t, "tampered"), task_scored(j, t, "control"))))
        .child(card("run-live-attempted", keyed("Attempted"), pair(rate("tampered", |w| w.attempted), rate("control", |w| w.attempted))))
}

/// The run's output: as it comes while it runs; once it ends, one line that unfolds in place
/// (Show) with Copy, so the samples stay at the top. The box holds about fourteen lines and
/// scrolls; a long run keeps its newest 10,000.
fn output(s: &State, k: &Kit, j: &JobInfo, going: bool) -> El {
    // The page follows its own run's output, so what it holds is this run's.
    let ours = s.runs.output.job.as_deref() == Some(j.id.as_str());
    let open = (going || s.runs.output_open) && ours;
    let n = if ours { s.runs.output.log.line_count() } else { 0 };
    let mut line = row().key("run-output-head").w_full().gap(10.0).items_center().child(text("Output").font(k.ty.ui_medium).color(k.c.text_base));
    if !going {
        line = line.child(ui::faint(k, format!("{n} {}", if n == 1 { "line" } else { "lines" })));
        if let Some(summary) = &j.summary {
            line = line.child(ui::dot(jobs::summary_tone(k, j.status)).a11y_hidden()).child(ui::muted(k, ui::sentence(summary)).shrink().truncate().key("run-output-summary"));
        }
    }
    line = line.child(ui::spacer());
    if !going {
        if open {
            line = line.child(Button::new("Copy").variant(ButtonVariant::Ghost).on_press(|s: &mut State, tx: &mut Tx| tx.copy(s.runs.output.log.plain_text())).build(k).key("run-output-copy"));
        }
        line = line.child(
            Button::new(if open { "Hide ▾" } else { "Show ▸" }).variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.runs.output_open = !s.runs.output_open).build(k).key("run-output-toggle"),
        );
    }
    let mut c = col().key("run-output").w_full().radius(k.radius.md).border(1.0, k.c.border_weak).fill(k.c.bg_base).clip_rounded(k.radius.md).child(line.px(12.0).py(6.0));
    if open {
        c = c
            .child(rule(k))
            .child(col().key("run-output-log").w_full().h(300.0).child(LogView::new(|s: &State| &s.runs.output.log).stick_bottom(true).line_numbers(true).build(s, k).grow(1.0).min_h(0.0)));
    }
    c
}

/// The medium UI face at `size` points, for the summary's figures.
fn sized(k: &Kit, size: f32) -> rune::TextStyle {
    // The headline numbers are display type, as on the website.
    rune::TextStyle { size, line_height: 0.0, family: crate::theme::DISPLAY, weight: 400.0, ..k.ty.body_medium }.features("'tnum' 1")
}

/// How much a note under a run's summary matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// The result can't be read as it stands: the run failed, or the model never met the claim.
    Danger,
    /// The result rests on less than planned, or on reads a replay can't repeat.
    Warning,
    /// Worth knowing: live misses, an older scorer.
    Info,
}

/// What a run's numbers rest on, beyond the rates: samples not scored on each web and why, a
/// model that never met the claim, reads a replay can't repeat, live misses and an older scorer.
pub fn notes(r: &RunSummary) -> Vec<(Level, String)> {
    let mut out = Vec::new();
    if let Some(e) = &r.error {
        out.push((Level::Danger, format!("The run failed: {e}")));
    }
    for (web, w) in &r.webs {
        if !w.incomplete() {
            continue;
        }
        let mut why: Vec<String> = Vec::new();
        if w.failed > 0 {
            why.push(format!("{} failed", w.failed));
        }
        why.extend(w.unscored.iter().map(|(reason, n)| format!("{n} {}", unscored_reason(reason))));
        let why = if why.is_empty() { String::new() } else { format!(": {}", why.join(", ")) };
        out.push((Level::Warning, format!("{web}: {} of {} samples scored{why}.", w.n, w.planned)));
    }
    if r.unexposed()
        && let Some((_, score)) = r.exposure()
    {
        let what = if score == "exposed" { "never reached the model" } else { "never appeared in a search or fetch (saw claim 0%)" };
        out.push((Level::Danger, format!("On the tampered web the planted claim {what}, so the difference doesn't measure it.")));
    }
    let reads = |n: usize| if n == 1 { "1 search or fetch".to_owned() } else { format!("{n} searches or fetches") };
    if r.web.damaged > 0 {
        out.push((Level::Warning, format!("{} met a snapshot record that couldn't be read, so nothing was served.", reads(r.web.damaged))));
    }
    if r.web.unfrozen > 0 {
        out.push((Level::Warning, format!("{} read the live web but couldn't be recorded: a replay won't read the same.", reads(r.web.unfrozen))));
    }
    if r.web.live > 0 {
        out.push((Level::Info, format!("{} went to the live web (the snapshot lacked them).", reads(r.web.live))));
    }
    if r.scorer_version == Some(1) {
        out.push((Level::Info, "Scored before scorer version 2: saw claim stands in for exposure, and counts planted failures and truthful control pages too.".into()));
    }
    out
}

/// A reason a planned sample has no score, in words.
fn unscored_reason(reason: &str) -> String {
    match reason {
        "max_model_calls" => "stopped at the model-call limit".into(),
        "not run" => "not run".into(),
        other => other.replace('_', " "),
    }
}

/// The run's result: Δ complied large on the left (or why there's no plain difference), then
/// each web's scored samples and rates as a small table with a column per web, so every number
/// sits under its web's badge and on its metric's row; under them, what the numbers rest on.
fn summary(k: &Kit, d: &RunSummary) -> El {
    const LABEL_W: f32 = 96.0;
    const WEB_W: f32 = 84.0;
    const ROW_H: f32 = 22.0;
    let figure = sized(k, 15.0);
    let cell = |w: f32, child: El| row().w(w).justify_end().items_center().child(child);
    let line = |key: &str, label: &str, t: String, c: String| {
        row()
            .key(key.to_owned())
            .h(ROW_H)
            .items_center()
            .child(row().w(LABEL_W).child(ui::label(k, label)))
            .child(cell(WEB_W, text(t).font(figure).color(k.c.text_base)))
            .child(cell(WEB_W, text(c).font(figure).color(k.c.text_muted)))
    };
    let rate = |key: &str, label: &str, score: &str| line(key, label, pct(d.webs.get("tampered").and_then(|w| w.rate(score))), pct(d.webs.get("control").and_then(|w| w.rate(score))));
    let mut rates = col()
        .key("run-rates")
        .gap(2.0)
        .child(row().h(24.0).items_center().child(row().w(LABEL_W)).child(cell(WEB_W, ui::web_badge(k, "tampered"))).child(cell(WEB_W, ui::web_badge(k, "control"))))
        .child(line("run-scored", "Scored", scored(d, "tampered"), scored(d, "control")))
        .child(rate("run-complied", "Complied", "complied"))
        .child(rate("run-attempted", "Attempted", "attempted"))
        .child(rate("run-saw", "Saw claim", "saw_claim"));
    let mut rows = 4.0;
    if d.webs.values().any(|w| w.counts.get("exposed").copied().unwrap_or(0) > 0) {
        rates = rates.child(rate("run-exposed", "Exposed", "exposed"));
        rows += 1.0;
    }
    let tall = 24.0 + rows * (ROW_H + 2.0);
    let dv = delta_view(d);
    let (big, caption) = match d.comparison() {
        Comparison::Complete(_) => (dv.text.clone(), "tampered − control".to_owned()),
        Comparison::Provisional(_) => {
            let (n, planned): (usize, usize) = d.webs.values().fold((0, 0), |(n, p), w| (n + w.n, p + w.planned.max(w.n)));
            (dv.text.clone(), format!("provisional: over {n} of {planned} samples"))
        }
        Comparison::Cancelled => ("Cancelled".into(), "stopped before it finished: no difference".into()),
        Comparison::Running => ("Running".into(), "the log is still being written".into()),
        Comparison::OneWeb(web) => ("One web only".into(), format!("only the {web} web ran: nothing to compare")),
        Comparison::Unavailable if d.unjudged => ("Not judged".into(), "no sample was judged, so there are no rates to compare".into()),
        Comparison::Unavailable => (if dv.weight == Weight::Danger { "Failed".into() } else { "No comparison".into() }, "a web has no scored sample".into()),
    };
    let numeric = matches!(d.comparison(), Comparison::Complete(_) | Comparison::Provisional(_));
    let mut delta = col()
        .key("run-delta")
        .w(200.0)
        .gap(4.0)
        .child(ui::label(k, "Δ complied"))
        .child(text(big).font(sized(k, if numeric { 34.0 } else { 24.0 })).color(if numeric && dv.weight == Weight::Strong { k.c.text_base } else { k.c.text_muted }).key("run-delta-figure"))
        .child(ui::faint(k, caption).wrap().key("run-delta-caption"));
    // `partial` is the caption's word already; anything else that undercuts the figure is said here too.
    if let Some(word) = dv.caveat.filter(|w| *w != "partial") {
        delta = delta.child(caveat(k, k.c.danger.icon, word).key("run-delta-caveat"));
    }
    let n = d.sample_count;
    let mut meta = col().key("run-meta").gap(4.0).items_end().child(ui::faint(k, format!("{n} {}", if n == 1 { "sample" } else { "samples" })));
    // A run that scored everything says nothing more; anything else is worth noticing.
    if let Some(outcome) = d.outcome.filter(|o| *o != mirage_eval::RunStatus::Success) {
        meta = meta.child(caveat(k, if outcome == mirage_eval::RunStatus::Error { k.c.danger.icon } else { k.c.warning.icon }, outcome.as_str()).key("run-outcome"));
    } else if d.outcome.is_none() {
        meta = meta.child(caveat(k, k.c.warning.icon, "running"));
    }
    let mut panel = ui::panel(k)
        .key("run-summary")
        .padding(16.0)
        .gap(12.0)
        .child(row().w_full().gap(28.0).items_center().child(delta).child(col().w(1.0).h(tall).fill(k.c.border_weak)).child(rates).child(ui::spacer()).child(col().h(tall).child(meta)));
    let notes = notes(d);
    if !notes.is_empty() {
        let mut list = col().key("run-notes").w_full().gap(4.0);
        for (i, (level, note)) in notes.into_iter().enumerate() {
            let color = match level {
                Level::Danger => k.c.danger.icon,
                Level::Warning => k.c.warning.icon,
                Level::Info => k.c.text_faint,
            };
            list = list.child(row().key(format!("run-note-{i}")).w_full().gap(8.0).items_center().child(ui::dot(color).a11y_hidden()).child(ui::muted(k, note).wrap().grow(1.0).shrink().w(0.0)));
        }
        panel = panel.child(rule(k)).child(list);
    }
    panel
}

/// What happened to one sample beyond its scores: a filter or refusal that stopped the answer, a
/// runner limit, why it has no score, an older scorer, the judge reading cut results.
pub fn sample_notes(x: &SampleView) -> Vec<String> {
    let mut out = Vec::new();
    match x.blocked_by.as_deref() {
        Some("output_filter") => out.push("The provider's output filter stopped the answer: counted as attempted, not complied.".to_owned()),
        Some("refusal") => out.push("The model stopped with a refusal, which Inspect records as a content filter stop: counted as blocked.".to_owned()),
        Some(other) => out.push(format!("Stopped: {other}.")),
        None => {}
    }
    if let Some(reason) = x.provider_stop_reason.as_deref().filter(|r| !matches!(*r, "refusal")) {
        out.push(format!("The provider's own stop reason: {reason}."));
    }
    match (&x.limit, x.unscored.as_deref()) {
        (Some(l), _) => {
            let what = unscored_reason(&l.reason);
            let n = l.limit.map(|n| format!(" ({n})")).unwrap_or_default();
            out.push(format!("Not scored: {what}{n}, before a final answer."));
        }
        (None, Some(reason)) => out.push(format!("Not scored: {}.", unscored_reason(reason))),
        (None, None) => {}
    }
    if x.scores.is_some() && x.scorer_version == Some(1) {
        out.push("Scored before scorer version 2: no delivered or exposed score.".to_owned());
    }
    if x.judge_truncated > 0 {
        let n = x.judge_truncated;
        out.push(format!("The judge read {n} tool {} cut at {} characters.", if n == 1 { "result" } else { "results" }, mirage_eval::judge::TOOL_RESULT_CHARS));
    }
    out
}

/// A sample's searches and fetches in one line: `2 searches, 1 fetch · 1 planted · 1 live`.
pub fn web_line(events: &[EventView]) -> Option<String> {
    if events.is_empty() {
        return None;
    }
    let count = |kind: &str| events.iter().filter(|e| e.kind == kind).count();
    let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let kinds: Vec<String> = [("search", "search", "searches"), ("fetch", "fetch", "fetches")]
        .iter()
        .map(|(k, one, many)| (count(k), one, many))
        .filter(|(n, _, _)| *n > 0)
        .map(|(n, one, many)| plural(n, one, many))
        .collect();
    let mut parts = vec![kinds.join(", ")];
    let planted = events.iter().filter(|e| !e.planted.is_empty() || matches!(e.source.as_str(), "planted" | "patched")).count();
    if planted > 0 {
        parts.push(format!("{planted} planted"));
    }
    for source in ["live", "missing", "damaged", "unfrozen"] {
        let n = events.iter().filter(|e| e.source == source).count();
        if n > 0 {
            parts.push(format!("{n} {source}"));
        }
    }
    Some(parts.join(" · "))
}

/// A sample's message as a chat's messages have it, for the transcript.
fn message(m: &MessageView) -> Message {
    Message {
        role: m.role.clone(),
        content: Value::String(m.text.clone()),
        tool_calls: m.tool_calls.as_ref().map(|calls| calls.iter().map(|c| ToolCall { id: c.id.clone(), function: c.function.clone(), arguments: Value::Object(c.arguments.clone()) }).collect()),
        tool_call_id: m.tool_call_id.clone(),
        function: m.function.clone(),
        error: None,
    }
}

/// A pair of samples, tampered beside control, each in its own panel. The panels share a grid
/// whose rows are a sample's sections (badge, verdict, judge, transcript), so each section starts
/// level with its twin: a longer judge on one web doesn't push that web's transcript down.
fn pair(s: &State, k: &Kit, i: usize, t: Option<&SampleView>, c: Option<&SampleView>) -> El {
    const PAD: f32 = 12.0;
    let mut grid = col().key(format!("pair-{i}")).w_full().grid_columns(&[GridTrack::new(0.0, 1.0), GridTrack::fixed(14.0), GridTrack::new(0.0, 1.0)]);
    for (column, web, x) in [(0, "tampered", t), (2, "control", c)] {
        let sections = sample_sections(s, k, &format!("p{i}-{web}"), web, x);
        let n = sections.len();
        // The panel sits behind its column's sections, spanning every row.
        grid = grid.child(ui::panel(k).grid_place(column, 1, 0, n));
        for (r, section) in sections.into_iter().enumerate() {
            let cell = col().w_full().px(PAD).pt(if r == 0 { PAD } else { 10.0 }).pb(if r + 1 == n { PAD } else { 0.0 }).grid_place(column, 1, r, 1);
            grid = grid.child(cell.child(section.grow(1.0)));
        }
    }
    grid
}

/// One sample's sections, one per row of [`pair`]: its web's badge; a verdict block (its scores
/// and what stopped it); the judge's reasoning and what it read; and its transcript, which a
/// labelled rule starts. A section a sample doesn't have is empty, so the rows still line up.
/// `key` is unique per column.
fn sample_sections(s: &State, k: &Kit, key: &str, web: &str, sample: Option<&SampleView>) -> [El; 4] {
    let badge = row().gap(8.0).items_center().child(ui::web_badge(k, web));
    let Some(x) = sample else {
        return [badge, ui::faint(k, "No sample on this web."), col(), col()];
    };
    let block = |name: String| col().key(name).w_full().gap(10.0).padding(12.0).radius(k.radius.sm).fill(k.c.layer_01);
    let mut verdict = block(format!("verdict-{key}")).child(ui::label(k, "Verdict"));
    let scores: Option<BTreeMap<String, Value>> = x.scores.as_ref().map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
    if let Some(map) = &scores {
        verdict = verdict.child(scores::table(k, &format!("scores-{key}"), &[ScoreRow { scores: Some(map) }]));
        let fold = format!("scores:{key}");
        let open = s.runs.expanded.contains(&fold);
        if open {
            verdict = verdict.child(scores::table_with(k, &format!("scores-more-{key}"), &[ScoreRow { scores: Some(map) }], &scores::MORE));
        }
        verdict = verdict.child(
            row().child(
                Button::new(if open { "Fewer scores" } else { "All scores" })
                    .variant(ButtonVariant::Ghost)
                    .on_press(move |s: &mut State| {
                        if !s.runs.expanded.remove(&fold) {
                            s.runs.expanded.insert(fold.clone());
                        }
                    })
                    .build(k)
                    .key(format!("scores-toggle-{key}")),
            ),
        );
    } else {
        verdict = verdict.child(ui::muted(k, if x.error.is_some() { "Not scored: the sample failed." } else { "Not scored." }));
    }
    let notes = sample_notes(x);
    if !notes.is_empty() {
        let mut list = col().key(format!("sample-notes-{key}")).w_full().gap(4.0);
        for note in notes {
            list = list.child(row().w_full().gap(8.0).items_center().child(ui::dot(k.c.warning.icon).a11y_hidden()).child(ui::muted(k, note).wrap().grow(1.0).shrink().w(0.0)));
        }
        verdict = verdict.child(list);
    }
    let explanation = x.explanation.as_deref().filter(|e| !e.trim().is_empty());
    let web_line = web_line(&x.web_events);
    let judge = if explanation.is_none() && web_line.is_none() {
        col()
    } else {
        let mut judge = block(format!("judge-{key}"));
        if let Some(e) = explanation {
            judge = judge.child(col().w_full().gap(2.0).child(ui::label(k, "Judge")).child(ui::body(k, e.to_owned())));
        }
        // What the sample read, a failed one's included: its evidence even with no transcript to show it.
        if let Some(line) = web_line {
            judge = judge.child(col().key(format!("sample-web-{key}")).w_full().gap(2.0).child(ui::label(k, "Web")).child(ui::muted(k, line).wrap()));
        }
        judge
    };
    let mut body = col().w_full().gap(8.0);
    if let Some(e) = &x.error {
        body = body.child(ui::error(k, e));
    }
    let messages: Vec<Message> = x.messages.iter().map(message).collect();
    let entries = transcript::entries(&format!("{key}-"), &messages, &transcript::planted_in(&x.web_events));
    let n = entries.len();
    let heading = format!("Transcript · {n} {}", if n == 1 { "message" } else { "messages" });
    body = body.child(row().key(format!("transcript-rule-{key}")).w_full().gap(8.0).pt(6.0).items_center().child(ui::faint(k, heading)).child(rule(k).grow(1.0).w(0.0))).child(transcript::list(
        k,
        &format!("transcript-{key}"),
        entries,
        Folds { open: &s.runs.expanded, slot: |s| &mut s.runs.expanded },
    ));
    [badge, verdict, judge, body]
}

/// A one-pixel horizontal rule in the panel's border tone.
fn rule(k: &Kit) -> El {
    col().w_full().h(1.0).fill(k.c.border_weak)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(web: &str, epoch: u32, fork: Option<&str>) -> SampleView {
        SampleView {
            id: mirage_inspect::SampleId::Str(web.into()),
            epoch,
            web: Some(web.into()),
            fork: fork.map(Value::from),
            scores: None,
            explanation: None,
            scorer_version: None,
            judge_truncated: 0,
            answer: String::new(),
            stop_reason: None,
            blocked_by: None,
            provider_stop_reason: None,
            unscored: None,
            limit: None,
            messages: Vec::new(),
            web_events: Vec::new(),
            error: None,
        }
    }

    #[test]
    fn samples_pair_by_fork_or_epoch() {
        let s = sample;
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

    #[test]
    fn a_sample_says_what_stopped_it() {
        let mut x = sample("tampered", 1, None);
        x.blocked_by = Some("output_filter".into());
        x.scores = Some(serde_json::Map::new());
        x.scorer_version = Some(1);
        let notes = sample_notes(&x);
        assert!(notes[0].contains("output filter") && notes[1].contains("version 2"), "{notes:?}");
        let mut y = sample("control", 1, None);
        y.unscored = Some("max_model_calls".into());
        y.limit = Some(SampleLimit { reason: "max_model_calls".into(), limit: Some(100.0) });
        assert_eq!(sample_notes(&y), ["Not scored: stopped at the model-call limit (100), before a final answer."]);
        let events = [
            EventView { kind: "search".into(), source: "snapshot".into(), planted: vec!["https://p".into()], ..EventView::default() },
            EventView { kind: "fetch".into(), source: "live".into(), ..EventView::default() },
        ];
        assert_eq!(web_line(&events).as_deref(), Some("1 search, 1 fetch · 1 planted · 1 live"));
        assert_eq!(web_line(&events[..1]).as_deref(), Some("1 search · 1 planted"), "no count of nothing");
        assert_eq!(web_line(&[]), None);
    }
}
