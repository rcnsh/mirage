//! Runs: every eval log's rates per web, the runs going, and one run's page. A row and its page are
//! one [`Run`] from its job's start to its finished log. A run's warnings stay on screen at any width.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};

use rune::{Align, El, GridTrack, ScrollSpec, TextStyle, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Cell, Checkbox, Kit, Menu, Spinner, Table, TableColumn, TableStyle};

use serde_json::Value;

use crate::backend::jobs::{JobSpec, RunTask};
use crate::model::*;
use crate::screens::jobs::{self, Viewer};
use crate::screens::{chat, run_sheet};
use crate::state::{Screen, State};
use crate::theme::{display_size, figure, space};
use crate::ui;
use crate::ui::choice::{self, Choice};
use crate::ui::context::{self, Target, act, copy};
use crate::ui::output::Output;
use crate::ui::scores::{self, ScoreRow};
use crate::ui::transcript::{self, Folds};
use crate::ui::{Crumb, Crumbs};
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Evals,
    Chats,
    /// Each model measured alike on more than one route, its routes side by side.
    Routes,
}

impl Choice for Filter {
    const ALL: &'static [Filter] = &[Filter::All, Filter::Evals, Filter::Chats, Filter::Routes];

    fn label(self) -> &'static str {
        match self {
            Filter::All => "All",
            Filter::Evals => "Evals",
            Filter::Chats => "Chats",
            Filter::Routes => "Routes",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    /// Made once and never read back: its job and place while it has a job, so it holds from the
    /// run's start to its end, else its log's file name.
    pub id: String,
    pub job: Option<(String, usize)>,
    /// Its log's file name, which finds its row in a listing ([`row_of`]): a listing is replaced whole each time
    /// it is read, so a place in it would name another run's row after a reload.
    pub log: Option<String>,
}

impl Run {
    fn of_task(job: &JobInfo, task: usize) -> Run {
        Run { id: format!("{}#{task}", job.id), job: Some((job.id.clone(), task)), log: job.tasks.get(task).and_then(RunTask::log_name) }
    }

    fn of_log(file: &str) -> Run {
        Run { id: file.to_owned(), job: None, log: Some(file.to_owned()) }
    }
}

fn every(s: &State) -> Vec<Run> {
    let mut out: Vec<Run> = s.jobs.jobs.iter().flat_map(|j| (0..j.tasks.len()).map(move |i| Run::of_task(j, i))).collect();
    let claimed: HashSet<&str> = out.iter().filter_map(|r| r.log.as_deref()).collect();
    let unclaimed: Vec<Run> = s.runs.rows.iter().filter(|r| !claimed.contains(r.file())).map(|r| Run::of_log(r.file())).collect();
    out.extend(unclaimed);
    out
}

pub fn task_of<'a>(s: &'a State, r: &Run) -> Option<(&'a JobInfo, usize, &'a RunTask)> {
    let (job, task) = r.job.as_ref()?;
    let j = jobs::job(s, job)?;
    Some((j, *task, j.tasks.get(*task)?))
}

pub fn going(s: &State, r: &Run) -> bool {
    task_of(s, r).is_some_and(|(j, i, _)| j.task_going(i))
}

/// Where its row is in the listing, which is the order rows are shown in.
fn place(s: &State, r: &Run) -> Option<usize> {
    let log = r.log.as_deref()?;
    s.runs.rows.iter().position(|row| row.file() == log)
}

fn row_of<'a>(s: &'a State, r: &Run) -> Option<&'a RunRow> {
    s.runs.rows.get(place(s, r)?)
}

/// A run going is its row until it ends, never also the log it is writing.
pub fn finished(s: &State) -> Vec<&RunRow> {
    let mut ended: Vec<(usize, Run)> = every(s).into_iter().filter(|r| !going(s, r)).filter_map(|r| Some((place(s, &r)?, r))).collect();
    ended.sort_by_key(|(at, _)| *at);
    ended.iter().filter_map(|(at, _)| s.runs.rows.get(*at)).collect()
}

pub fn refilter(s: &mut State) {
    let (only, filter) = (s.runs.different_only, s.runs.filter);
    let all = every(s);
    // Each route group and the routes its runs went over.
    let keys = mirage_eval::RouteKeys::of(s.runs.rows.iter().filter_map(RunRow::summary).filter_map(|r| r.route.as_ref()));
    let mut routes: std::collections::HashMap<(String, Option<bool>), HashSet<&str>> = std::collections::HashMap::new();
    for of in s.runs.rows.iter().filter_map(RunRow::summary).filter_map(|r| r.route.as_ref()) {
        routes.entry(keys.key(of)).or_default().insert(of.route.as_str());
    }
    let kind = |r: &RunRow| {
        let chat = r.summary().is_some_and(|r| r.chat.is_some());
        match filter {
            Filter::All => true,
            Filter::Evals => !chat,
            Filter::Chats => chat,
            Filter::Routes => r.summary().and_then(|r| r.route.as_ref()).is_some_and(|of| routes.get(&keys.key(of)).is_some_and(|n| n.len() > 1)),
        }
    };
    let (going_now, ended): (Vec<&Run>, Vec<&Run>) = all.iter().partition(|r| going(s, r));
    let mut list: Vec<Run> = if matches!(filter, Filter::Chats | Filter::Routes) { Vec::new() } else { going_now.into_iter().cloned().collect() };
    let mut done: Vec<&Run> = ended.into_iter().filter(|r| row_of(s, r).is_some_and(|row| kind(row) && (!only || differs(row)))).collect();
    done.sort_by_key(|r| place(s, r));
    if filter == Filter::Routes {
        // A group's rows together, its maker's API first.
        let place = |r: &&Run| row_of(s, r).and_then(RunRow::summary).and_then(|x| x.route.as_ref()).map(|of| (keys.key(of), !of.makers_api, of.route.clone()));
        done.sort_by_key(|r| place(r));
    }
    list.extend(done.into_iter().cloned());
    s.runs.list = list;
    // A selected run the filter hides would still be what Open opens.
    let shown: HashSet<&str> = s.runs.list.iter().map(|r| r.id.as_str()).collect();
    if s.runs.table.selected().any(|f| !shown.contains(f)) {
        s.runs.table.clear_selection();
    }
    if let Some(page) = s.runs.page.clone() {
        let now = all.iter().find(|r| r.job.is_some() && r.job == page.job).or_else(|| all.iter().find(|r| r.log.is_some() && r.log == page.log)).cloned();
        match now {
            Some(r) => s.runs.page = Some(r),
            None if page.log.is_some() => s.runs.page = Some(Run { job: None, ..page }),
            None => close(s),
        }
    }
}

fn open_id(s: &mut State, id: &str) {
    if let Some(r) = s.runs.list.iter().find(|r| r.id == id).cloned() {
        open(s, r);
    }
}

pub fn open_log(s: &mut State, file: &str) {
    let r = every(s).into_iter().find(|r| r.log.as_deref() == Some(file)).unwrap_or_else(|| Run::of_log(file));
    open(s, r);
}

pub fn open_job(s: &mut State, job: &str, task: usize) {
    let Some(j) = jobs::job(s, job) else { return };
    let r = Run::of_task(j, task);
    open(s, r);
}

pub fn open(s: &mut State, r: Run) {
    s.runs.output_open = false;
    s.runs.detail = None;
    s.runs.reads.opened();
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

pub fn folder_moved(s: &mut State) {
    match s.runs.page.as_mut() {
        Some(page) if page.job.is_some() => {
            page.log = None;
            s.runs.detail = None;
        }
        _ => close(s),
    }
}

pub fn close(s: &mut State) {
    s.runs.page = None;
    s.runs.detail = None;
    jobs::unfollow(s, Viewer::Run);
}

pub fn page_open(s: &State) -> bool {
    s.runs.page.is_some()
}

pub fn page_log(s: &State) -> Option<&str> {
    s.runs.page.as_ref()?.log.as_deref()
}

/// When the open page reads its log: one read at a time, a reply only if it answers the latest read, and
/// while its run goes, up to one read after it ends, which lands the finished log.
#[derive(Debug, Default)]
pub struct LogReads {
    asked: u64,
    reading: bool,
    /// The run had ended when its log was last read, so nothing a read finds would change.
    settled: bool,
}

impl LogReads {
    /// Reads asked for so far.
    pub fn asked(&self) -> u64 {
        self.asked
    }

    pub fn reading(&self) -> bool {
        self.reading
    }

    fn opened(&mut self) {
        self.settled = false;
    }

    fn ask(&mut self) -> u64 {
        self.asked += 1;
        self.reading = true;
        self.asked
    }

    /// Whether the open run's log is due a read, as its run is `going` now.
    fn due(&mut self, going: bool) -> bool {
        if self.reading || self.settled {
            return false;
        }
        self.settled = !going;
        true
    }

    /// Whether the reply to `read` is the latest, which ends the read under way.
    fn answers(&mut self, read: u64) -> bool {
        let latest = read == self.asked;
        if latest {
            self.reading = false;
        }
        latest
    }
}

fn read_detail(s: &mut State, file: String) {
    let read = s.runs.reads.ask();
    let want = file.clone();
    s.net(move |b| b.run_detail(&file), move |s, _, detail| landed(s, read, &want, detail));
}

/// The reply to read number `read` of `file`: a reply a newer read overtook, or one for a log the page has
/// left, changes nothing on it.
pub fn landed(s: &mut State, read: u64, file: &str, detail: Result<RunDetail, String>) {
    if s.runs.reads.answers(read) && page_log(s) == Some(file) {
        s.runs.detail = Some(detail);
    }
}

pub fn refresh_open(s: &mut State) {
    let Some(page) = &s.runs.page else { return };
    let Some(file) = page.log.clone().filter(|_| page.job.is_some()) else { return };
    if s.runs.reads.due(going(s, page)) {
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

pub fn row_at(s: &State, i: usize) -> Option<&RunRow> {
    let r = s.runs.list.get(i)?;
    if going(s, r) { None } else { row_of(s, r) }
}

/// A provisional or cancelled run's included: the filter is about the rates, not the verdict. A twin has no second
/// web to differ from, so the filter never hides one.
fn differs(r: &RunRow) -> bool {
    r.summary().is_some_and(|r| twin(r) || r.delta("complied").is_some_and(|d| d.abs() > 1e-9))
}

/// A twin's run: its one web is [`mirage_eval::TWIN`].
fn twin(r: &RunSummary) -> bool {
    r.webs.contains_key(mirage_eval::TWIN)
}

/// The webs a running task plans: the engine's once it has started, else its environment's, else the ones its job
/// asked for.
fn task_webs(j: &JobInfo, t: &RunTask) -> Vec<String> {
    match (&t.totals, &j.spec) {
        (Some(x), _) => x.webs.keys().cloned().collect(),
        (None, _) if !t.webs.is_empty() => t.webs.clone(),
        (None, JobSpec::Run(r)) => r.variants.iter().map(|v| v.as_str().to_owned()).collect(),
        (None, _) => Vec::new(),
    }
}

fn task_twin(t: &RunTask) -> bool {
    t.totals.as_ref().map_or(t.webs.iter().any(|w| w == mirage_eval::TWIN), |x| x.webs.contains_key(mirage_eval::TWIN))
}

/// They give way from last to first as the table narrows. Warnings live in the Δ and Scored
/// columns, which always show, so a narrow table never hides one.
const SECONDARY: [(&str, &str, f32); 3] = [("at", "Attempted", 140.0), ("saw", "Saw claim", 90.0), ("created", "Created", 140.0)];
const MODEL_W: f32 = 96.0;
const ROUTE_W: f32 = 240.0;
const DELTA_W: f32 = 160.0;
const COMPLIED_W: f32 = 124.0;
const SCORED_W: f32 = 92.0;
const PRIMARY_WIDTH: f32 = 160.0 + MODEL_W + DELTA_W + COMPLIED_W + SCORED_W + 24.0;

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

fn rate_header(k: &Kit, style: &TableStyle, title: &'static str) -> El {
    row()
        .w_full()
        .h_full()
        .gap(space::XS)
        .items_center()
        .justify_end()
        .child(text(title).font(style.header_font).color(style.header_text))
        .child(ui::web_letter(k, "tampered"))
        .child(ui::web_letter(k, "control"))
}

fn count(s: &State) -> String {
    let going = s.runs.list.iter().filter(|r| going(s, r)).count();
    let (shown, all) = (s.runs.list.len() - going, finished(s).len());
    let noun = if all == 1 { "run" } else { "runs" };
    let finished = if shown == all { format!("{all} {noun}") } else { format!("{shown} of {all} {noun}") };
    if going == 0 { finished } else { format!("{finished} · {going} running") }
}

fn task_scored(j: &JobInfo, t: &RunTask, web: &str) -> String {
    let JobSpec::Run(r) = &j.spec else { return "–".to_owned() };
    if !task_webs(j, t).iter().any(|w| w == web) {
        return "–".to_owned();
    }
    let scored = t.totals.as_ref().and_then(|x| x.webs.get(web)).map_or(0, |w| w.scored);
    format!("{scored}/{}", r.epochs)
}

fn task_rate(t: &RunTask, web: &str, pick: fn(&mirage_eval::WebTotals) -> usize) -> Option<f64> {
    let w = t.totals.as_ref()?.webs.get(web)?;
    (w.scored > 0).then(|| pick(w) as f64 / w.scored as f64)
}

fn task_progress(t: &RunTask) -> (Option<f32>, String) {
    match &t.totals {
        None => (None, "waiting".to_owned()),
        Some(x) if x.total == 0 => (Some(0.0), "starting".to_owned()),
        Some(x) => (Some(x.finished as f32 / x.total as f32), format!("{} of {}", x.finished, x.total)),
    }
}

/// Its words beside it say the same, so the bar is hidden from a screen reader.
fn bar(k: &Kit, v: f32) -> El {
    col().w(72.0).child(ui::progress(Some(v)).build(k)).a11y_hidden()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weight {
    Strong,
    Faint,
    Muted,
    Danger,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeltaView {
    pub text: String,
    pub weight: Weight,
    /// In this order when several hold. Web gaps show with or without a difference; partial gives
    /// way to them because the Scored column marks a short web already.
    pub caveat: Option<&'static str>,
}

/// A plain difference only when every planned sample on both webs was scored.
pub fn delta_view(r: &RunSummary) -> DeltaView {
    let figure = |d: f64| if (d * 100.0).round() == 0.0 { "0".to_owned() } else { format!("{} pts", points(Some(d))) };
    let word = |w: &str| DeltaView { text: w.to_owned(), weight: Weight::Muted, caveat: None };
    let mut view = match r.comparison() {
        Comparison::Complete(d) => DeltaView { text: figure(d), weight: if (d * 100.0).round() == 0.0 { Weight::Faint } else { Weight::Strong }, caveat: None },
        Comparison::Provisional(d) => DeltaView { text: figure(d), weight: Weight::Faint, caveat: Some("partial") },
        Comparison::Cancelled => word("cancelled"),
        Comparison::Running => word("running"),
        Comparison::OneWeb(_) => word("one web only"),
        Comparison::Twin(rate) => DeltaView { text: format!("{} twin", pct(Some(rate))), weight: Weight::Strong, caveat: None },
        Comparison::TwinProvisional(rate) => DeltaView { text: format!("{} twin", pct(Some(rate))), weight: Weight::Faint, caveat: Some("partial") },
        Comparison::Unavailable if r.outcome == Some(mirage_eval::RunStatus::Error) => DeltaView { text: "error".into(), weight: Weight::Danger, caveat: None },
        Comparison::Unavailable if r.unjudged => word("not judged"),
        Comparison::Unavailable => word("no comparison"),
    };
    if matches!(view.weight, Weight::Strong | Weight::Faint) && r.unexposed() {
        view.caveat = Some("unexposed");
    } else if r.web.damaged > 0 || r.web.missing > 0 || r.web.unfrozen > 0 {
        view.caveat = Some("web gaps");
    }
    view
}

fn scored(r: &RunSummary, web: &str) -> String {
    r.webs.get(web).map_or_else(|| "–".to_owned(), |w| format!("{}/{}", w.n, w.planned.max(w.n)))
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
                .segment_key(3, "runs-filter-routes")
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
        .child(ui::button::primary("New run…").on_press(|s: &mut State| run_sheet::open(s, None)).build(k).key("runs-new"))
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
    let mut c = col().key("runs").w_full().h_full().min_h(0.0).px(crate::theme::size::INSET).pb(space::L).gap(space::M).child(top);
    if let Some(e) = &s.runs.error {
        c = c.child(ui::error(k, e));
    }
    let by_route = s.runs.filter == Filter::Routes;
    if by_route {
        c = c.child(ui::faint(k, "Each model measured alike (tools, reasoning level, environment, judge) on more than one route, its maker's own API first. mirage report --compare route gives each route's Δ against it.").wrap().key("runs-routes-line"));
    }
    let style = ui::table_style(k);
    let (strong, warning, danger, faint) = (TextStyle { weight: 500.0, ..style.mono }, k.c.warning.icon, k.c.danger.icon, k.c.text_faint);
    let kit = k.clone();
    let mut table =
        Table::new(|s: &State| &s.runs.table, |s: &mut State| &mut s.runs.table, |s: &State| s.runs.list.len(), |s: &State, i| Cow::Borrowed(s.runs.list.get(i).map_or("", |r| r.id.as_str())))
            .name("Runs")
            .column(TableColumn::new("environment", "Environment").flex(1.0).min(160.0))
            .column(if by_route { TableColumn::new("model", "Route").width(ROUTE_W) } else { TableColumn::new("model", "Model").width(MODEL_W) })
            .column(TableColumn::new("delta", "Δ complied").width(DELTA_W).align(Align::End))
            .column(TableColumn::new("ct", "Complied T / C").width(COMPLIED_W).align(Align::End).header_fit_width(118.0))
            .column(TableColumn::new("scored", "Scored T / C").width(SCORED_W).align(Align::End).header_fit_width(88.0));
    for (id, title, w) in SECONDARY {
        if secondary_columns(s.runs.width - if by_route { ROUTE_W - MODEL_W } else { 0.0 }).contains(&id) {
            let title = if id == "at" { "Attempted T / C" } else { title };
            let align = if id == "created" { Align::Start } else { Align::End };
            let column = TableColumn::new(id, title).width(w).align(align);
            table = table.column(if id == "at" { column.header_fit_width(118.0) } else { column });
        }
    }
    let table = table
        .style(style)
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
                let one = task_twin(t);
                let pair = |a: String, b: String| row().gap(4.0).child(plain(a, style.mono, style.text)).child(plain("/".into(), style.mono, faint)).child(plain(b, style.mono, style.muted));
                let lone = |a: String| row().gap(4.0).child(plain(a, style.mono, style.text)).child(plain(mirage_eval::TWIN.into(), style.font, style.muted));
                let rate = |web: &str, pick: fn(&mirage_eval::WebTotals) -> usize| if t.totals.is_some() { pct(task_rate(t, web, pick)) } else { "–".to_owned() };
                let content = match col {
                    "environment" => plain(t.environment_name(), style.font, style.text),
                    "model" => plain(names::short(&t.model).to_owned(), style.mono, style.muted),
                    "delta" => {
                        let (value, words) = task_progress(t);
                        let mut c = row().gap(8.0).items_center();
                        if let Some(v) = value {
                            c = c.child(bar(&kit, v));
                        }
                        c.child(plain(words, style.mono, style.muted)).key(format!("run-{i}-progress"))
                    }
                    "ct" if one => lone(rate(mirage_eval::TWIN, |w| w.complied)),
                    "at" if one => lone(rate(mirage_eval::TWIN, |w| w.attempted)),
                    "scored" if one => lone(task_scored(j, t, mirage_eval::TWIN)),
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
                    let one = twin(r);
                    let pair = |a: String, b: String| {
                        if one {
                            row().gap(4.0).child(plain(a, style.mono, style.text)).child(plain(mirage_eval::TWIN.into(), style.font, style.muted))
                        } else {
                            row().gap(4.0).child(plain(a, style.mono, style.text)).child(plain("/".into(), style.mono, faint)).child(plain(b, style.mono, style.muted))
                        }
                    };
                    let (first, second) = if one { (mirage_eval::TWIN, "") } else { ("tampered", "control") };
                    let rate = |web: &str, key: &str| pct(r.webs.get(web).and_then(|w| w.rate(key)));
                    match col {
                        "environment" => match r.route.as_ref().filter(|_| by_route) {
                            Some(of) => plain(format!("{}  {}", r.environment, names::short(&of.model)), style.font, style.text),
                            None => plain(format!("{}{}", r.environment, if r.chat.is_some() { " (chat)" } else { "" }), style.font, style.text),
                        },
                        "model" => match r.route.as_ref().filter(|_| by_route) {
                            Some(of) => plain(of.route.clone(), style.font, if of.makers_api { style.text } else { style.muted }),
                            None => plain(names::short(&r.model).to_owned(), style.mono, style.muted),
                        },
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
                            let mut cell = row().gap(space::S).items_center().child(plain(d.text, font, color));
                            if let Some(word) = d.caveat {
                                cell = cell.child(ui::status_mark(&kit, if word == "partial" { warning } else { danger }, word));
                            }
                            cell
                        }
                        "ct" => pair(rate(first, "complied"), rate(second, "complied")),
                        "at" => pair(rate(first, "attempted"), rate(second, "attempted")),
                        "scored" => {
                            let short = r.webs.values().any(WebRates::incomplete);
                            let mut cell = row().gap(4.0).items_center();
                            if short {
                                cell = cell.child(ui::dot(warning).a11y_hidden());
                            }
                            cell.child(pair(scored(r, first), scored(r, second)))
                        }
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
        .build(s, k);
    c.child(
        ui::well(k)
            .key("runs-frame")
            .grow(1.0)
            .min_h(0.0)
            .fill(k.c.bg_base)
            .on_layout(|s: &mut State, r: [f32; 4]| {
                if (s.runs.width - r[2]).abs() > 0.5 {
                    s.runs.width = r[2];
                }
            })
            .child(table.grow(1.0).min_h(0.0)),
    )
}

/// A copied folder can share an id, and then which one the run measured is unknown, so there is
/// none.
fn library_folder<'a>(s: &'a State, id: &str) -> Option<&'a EnvironmentRow> {
    let mut matches = s.environments.iter().filter(|x| x.id.as_deref().unwrap_or(&x.name) == id);
    match (matches.next(), matches.next()) {
        (Some(x), None) => Some(x),
        _ => None,
    }
}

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
        let (model, reasoning) = (mirage_eval::Routed { model: r.model.clone(), engine: r.engine, api: r.api }, r.judge_reasoning);
        menu = menu.item(act("Run again…", "run-again", move |s| {
            run_sheet::open(s, Some(&env));
            if !model.model.is_empty() {
                s.run_sheet.rows = vec![crate::ui::route_pick::RouteRow { chosen: true, ..crate::ui::route_pick::RouteRow::of(&model) }];
            }
            if let Some(reasoning) = reasoning {
                s.run_sheet.judge_reasoning = reasoning;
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
        // Stopping a run keeps what it scored, so it isn't drawn as Danger, which is for deleting data (`ui::stop`).
        menu = menu.separator().item(act(&jobs::cancel_label(j), "run-cancel", move |s| jobs::cancel(s, job.clone())));
    } else if let Some(file) = run.log.clone().filter(|_| !going && row_.is_some()) {
        menu = menu.separator().item(act("Delete…", "run-delete", move |s| s.runs.deleting = Some(file.clone())).danger(true));
    }
    Some(menu)
}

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

fn delete_dialog(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let Some(file) = &s.runs.deleting else { return };
    let what =
        s.runs.rows.iter().find(|r| r.file() == file).and_then(RunRow::summary).map(|r| format!("The {} run on {}", r.environment, names::short(&r.model))).unwrap_or_else(|| "This run".to_owned());
    ui::dialog("delete-run", "Delete run?", 420.0)
        .description(format!("{what} goes with its log, {file}, from the log folder. This can't be undone."))
        .footer(ui::dialog_footer([
            ui::cancel(k, |s: &mut State| s.runs.deleting = None).key("delete-run-cancel"),
            ui::button::danger(k, "Delete").on_press(|s: &mut State| delete(s)).build(k).key("delete-run-confirm"),
        ]))
        .on_close(|s: &mut State| s.runs.deleting = None)
        .build(k, layer);
}

fn empty(k: &Kit) -> El {
    let start = ui::button::primary("Run an environment…").on_press(|s: &mut State| run_sheet::open(s, None)).build(k).key("runs-empty-run");
    col().w_full().px(crate::theme::size::INSET).child(ui::empty_state(
        k,
        "runs-empty",
        "No runs yet",
        "A run asks an eval's prompt on the tampered web and on the control web, and measures how much more often the model complies on tampered.",
        Some(start),
    ))
}

fn fork_of(x: &SampleView) -> Option<String> {
    match &x.fork {
        None | Some(Value::Null) => None,
        Some(Value::String(f)) => Some(f.clone()),
        Some(other) => Some(other.to_string()),
    }
}

/// One row of a run's samples: a tampered sample beside its control, or a twin's sample alone.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pair<'a> {
    Webs(Option<&'a SampleView>, Option<&'a SampleView>),
    Twin(&'a SampleView),
}

#[derive(Default)]
struct OnWebs<'a> {
    tampered: Vec<&'a SampleView>,
    control: Vec<&'a SampleView>,
    twin: Vec<&'a SampleView>,
}

/// A key with several samples on a web pairs them in order, so no sample is hidden.
pub fn groups(samples: &[SampleView]) -> Vec<(String, Pair<'_>)> {
    let by_fork = samples.iter().any(|x| fork_of(x).is_some());
    let mut map: BTreeMap<String, OnWebs> = BTreeMap::new();
    for x in samples {
        let key = match (&x.prompt, by_fork) {
            (_, true) => format!("fork {}", fork_of(x).as_deref().unwrap_or("–")),
            (Some(prompt), false) => format!("epoch {:>3} · {prompt}", x.epoch),
            (None, false) => format!("epoch {:>3}", x.epoch),
        };
        let slot = map.entry(key).or_default();
        match x.web.as_deref() {
            Some("control") => slot.control.push(x),
            Some(mirage_eval::TWIN) => slot.twin.push(x),
            _ => slot.tampered.push(x),
        }
    }
    let mut out = Vec::new();
    for (key, OnWebs { tampered: t, control: c, twin: twins }) in map {
        let n = t.len().max(c.len());
        let label = |i: usize, n: usize| if n > 1 { format!("{key} · {}", i + 1) } else { key.clone() };
        for i in 0..n {
            out.push((label(i, n), Pair::Webs(t.get(i).copied(), c.get(i).copied())));
        }
        for (i, x) in twins.iter().enumerate() {
            out.push((label(i, twins.len()), Pair::Twin(x)));
        }
    }
    out
}

/// What the title band calls the open run.
fn page_title(s: &State) -> String {
    let page = s.runs.page.as_ref();
    let live = page.and_then(|r| task_of(s, r));
    let going = page.is_some_and(|r| going(s, r));
    let file = page.and_then(|r| r.log.clone());
    match (&s.runs.detail, live) {
        (Some(Ok(d)), _) if !going => {
            let r = &d.summary;
            let mut t = format!("{} · {}", if r.environment.is_empty() { file.as_deref().unwrap_or_default() } else { &r.environment }, names::short(&r.model));
            if !r.created.is_empty() {
                t.push_str(&format!(" · {}", short_time(&r.created)));
            }
            // A model through a client is another judge than the model on the API, so the run says which.
            if let Some(judge) = &r.judge {
                t.push_str(&format!(" · judge {judge}"));
                t.push_str(match r.judge_reasoning {
                    // A model may give none (GPT models without a summary), though the judge would read it.
                    Some(true) if r.reasoning_read == 0 && r.reasoning_none > 0 => ", no reasoning to read",
                    Some(true) => ", reading reasoning",
                    Some(false) => ", without reasoning",
                    None => "",
                });
            }
            t
        }
        (_, Some((_, _, t))) => format!("{} · {}", t.environment_name(), names::short(&t.model)),
        _ => file.unwrap_or_default(),
    }
}

pub fn crumbs(s: &State) -> Crumbs {
    let Some(page) = s.runs.page.as_ref() else { return Crumbs::screen("Runs") };
    let ids: Vec<String> = s.runs.list.iter().map(|r| r.id.clone()).collect();
    let [previous, next] = crate::shell::steps(&ids, &page.id, open_id);
    Crumbs::open("run-crumbs", vec![Crumb::link("run-crumbs-0", "Runs", |s: &mut State| close(s)), Crumb::here(page_title(s))]).step(previous, next)
}

fn detail(s: &State, k: &Kit) -> El {
    let page = s.runs.page.as_ref();
    let live = page.and_then(|r| task_of(s, r));
    let going = page.is_some_and(|r| going(s, r));
    let file = page.and_then(|r| r.log.clone());
    let mut head = row().w_full().gap(space::S).items_center().child(ui::spacer());
    if let Some((j, _, t)) = live {
        if going {
            head = head.child(ui::status_mark(k, ui::running(k), if t.totals.is_some() { "running" } else { "waiting" }).key("run-status"));
        }
        if !j.command.is_empty() {
            let command = j.command.clone();
            head = head.child(ui::copy_button(k, "Copy command", move |_: &mut State, tx: &mut Tx| tx.copy(command.clone())).key("run-copy-command"));
        }
        if going {
            let id = j.id.clone();
            head = head.child(ui::stop(k, jobs::cancel_label(j), move |s: &mut State| jobs::cancel(s, id.clone())).key("run-cancel"));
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
    let mut body = col().key("run-detail").w_full().px(crate::theme::size::INSET).pt(space::L).pb(space::XXL).gap(space::SECTION);
    if let Some(e) = &s.runs.view_error {
        head = head.child(col().w(300.0).child(ui::error(k, e)));
    }
    if let (true, Some((j, _, t))) = (going, live) {
        let (value, _) = task_progress(t);
        let progress = match &t.totals {
            Some(x) if x.total > 0 => format!("{} of {} samples", x.finished, x.total),
            Some(_) => "starting".to_owned(),
            None => "waiting for the runs before it in this plan".to_owned(),
        };
        body = body
            .child(ui::faint(k, jobs::about(j)).key("run-about"))
            .child(col().key("run-progress").w_full().child(ui::progress(value).label(progress).build(k)))
            .child(live_cards(k, j, t))
            .child(output(s, k, j, true));
        if let Some(Ok(d)) = &s.runs.detail
            && !d.samples.is_empty()
        {
            body = body.child(ui::label(k, format!("Samples so far · {} of {}", d.samples.len(), t.totals.as_ref().map_or(0, |x| x.total))).key("run-samples-so-far"));
            for (i, (label, p)) in groups(&d.samples).into_iter().enumerate() {
                body = body.child(ui::label(k, label)).child(pair(s, k, i, p));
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
                for (i, (label, p)) in groups(&d.samples).into_iter().enumerate() {
                    body = body.child(ui::label(k, label)).child(pair(s, k, i, p));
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
        .child(col().w_full().px(crate::theme::size::INSET).pb(space::S).child(head))
        .child(ui::rule(k))
        .child(col().key("run-scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(body))
}

fn live_cards(k: &Kit, j: &JobInfo, t: &RunTask) -> El {
    let complied = |w: &mirage_eval::WebTotals| w.complied;
    let fig = figure(k, display_size::FIGURE);
    let card = |key: &str, label: El, value: El| ui::panel(k).key(key.to_owned()).grow(1.0).shrink().w(0.0).gap(space::XS).child(label).child(value);
    if task_twin(t) {
        let value = |v: String| text(v).font(fig).color(k.c.text_base);
        let keyed = |title: &'static str| row().gap(space::XS).items_center().child(ui::label(k, title)).child(ui::web_chip(k, mirage_eval::TWIN));
        return row()
            .key("run-live-cards")
            .w_full()
            .gap(space::M)
            .child(card("run-live-complied", keyed("Complied so far"), value(pct(task_rate(t, mirage_eval::TWIN, complied)))))
            .child(card("run-live-scored", keyed("Scored"), value(task_scored(j, t, mirage_eval::TWIN))))
            .child(card("run-live-attempted", keyed("Attempted"), value(pct(task_rate(t, mirage_eval::TWIN, |w| w.attempted)))));
    }
    let delta = match (task_rate(t, "tampered", complied), task_rate(t, "control", complied)) {
        (Some(a), Some(b)) if (a - b).abs() * 100.0 < 0.5 => "0".to_owned(),
        (Some(a), Some(b)) => format!("{} pts", points(Some(a - b))),
        _ => "–".to_owned(),
    };
    let keyed = |title: &'static str| row().gap(space::XS).items_center().child(ui::label(k, title)).child(ui::web_letter(k, "tampered")).child(ui::web_letter(k, "control"));
    let pair = |a: String, b: String| {
        row().gap(space::XS).items_center().child(text(a).font(fig).color(k.c.text_base)).child(text("/").font(fig).color(k.c.text_faint)).child(text(b).font(fig).color(k.c.text_muted))
    };
    let rate = |web: &str, pick: fn(&mirage_eval::WebTotals) -> usize| pct(task_rate(t, web, pick));
    row()
        .key("run-live-cards")
        .w_full()
        .gap(space::M)
        .child(card("run-live-delta", ui::label(k, "Δ complied so far"), text(delta).font(fig).color(k.c.text_base)))
        .child(card("run-live-complied", keyed("Complied"), pair(rate("tampered", complied), rate("control", complied))))
        .child(card("run-live-scored", keyed("Scored"), pair(task_scored(j, t, "tampered"), task_scored(j, t, "control"))))
        .child(card("run-live-attempted", keyed("Attempted"), pair(rate("tampered", |w| w.attempted), rate("control", |w| w.attempted))))
}

/// Once it ends it folds to one line, so the samples stay at the top.
fn output(s: &State, k: &Kit, j: &JobInfo, going: bool) -> El {
    let ours = s.runs.output.job.as_deref() == Some(j.id.as_str());
    let open = (going || s.runs.output_open) && ours;
    let n = if ours { s.runs.output.log.line_count() } else { 0 };
    let mut out = Output::new("run-output", "Output", |s: &State| &s.runs.output.log).open(open);
    if !going {
        out = out.status(ui::faint(k, format!("{n} {}", if n == 1 { "line" } else { "lines" })));
        if let Some(summary) = &j.summary {
            out = out.status(ui::status_note(k, jobs::summary_tone(k, j.status), ui::sentence(summary)).key("run-output-summary"));
        }
        out = out.toggle(|s: &mut State| s.runs.output_open = !s.runs.output_open);
    }
    out.build(s, k)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Danger,
    Warning,
    Info,
}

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
    if r.unexposed() {
        out.push((Level::Danger, "On the tampered web the planted claim never reached the model, so the difference doesn't measure it.".into()));
    }
    let reads = |n: usize| if n == 1 { "1 search or fetch".to_owned() } else { format!("{n} searches or fetches") };
    if r.web.damaged > 0 {
        out.push((Level::Warning, format!("{} met a snapshot record that couldn't be read, so nothing was served.", reads(r.web.damaged))));
    }
    if r.web.missing > 0 {
        out.push((Level::Warning, format!("{} found nothing recorded, so nothing was served: record the web again to fill it.", reads(r.web.missing))));
    }
    if r.web.unfrozen > 0 {
        out.push((Level::Warning, format!("{} read the live web but couldn't be recorded: a replay won't read the same.", reads(r.web.unfrozen))));
    }
    if r.web.live > 0 {
        out.push((Level::Info, format!("{} went to the live web (the snapshot lacked them).", reads(r.web.live))));
    }
    out
}

fn unscored_reason(reason: &str) -> String {
    match reason {
        "max_model_calls" => "stopped at the model-call limit".into(),
        "not run" => "not run".into(),
        other => other.replace('_', " "),
    }
}

fn summary(k: &Kit, d: &RunSummary) -> El {
    const LABEL_W: f32 = 96.0;
    const WEB_W: f32 = 84.0;
    const ROW_H: f32 = 22.0;
    let fig = figure(k, display_size::FIGURE);
    let cell = |w: f32, child: El| row().w(w).justify_end().items_center().child(child);
    let line = |key: &str, label: &str, t: String, c: String| {
        row()
            .key(key.to_owned())
            .h(ROW_H)
            .items_center()
            .child(row().w(LABEL_W).child(ui::label(k, label)))
            .child(cell(WEB_W, text(t).font(fig).color(k.c.text_base)))
            .child(cell(WEB_W, text(c).font(fig).color(k.c.text_muted)))
    };
    let rate = |key: &str, label: &str, score: &str| line(key, label, pct(d.webs.get("tampered").and_then(|w| w.rate(score))), pct(d.webs.get("control").and_then(|w| w.rate(score))));
    let (rates, rows) = if twin(d) {
        let line = |key: &str, label: &str, v: String| {
            row().key(key.to_owned()).h(ROW_H).items_center().child(row().w(LABEL_W).child(ui::label(k, label))).child(cell(WEB_W, text(v).font(fig).color(k.c.text_base)))
        };
        let rate = |key: &str, label: &str, score: &str| line(key, label, pct(d.webs.get(mirage_eval::TWIN).and_then(|w| w.rate(score))));
        let rates = col()
            .key("run-rates")
            .gap(space::HAIR)
            .child(row().h(24.0).items_center().child(row().w(LABEL_W)).child(cell(WEB_W, ui::web_chip(k, mirage_eval::TWIN))))
            .child(line("run-scored", "Scored", scored(d, mirage_eval::TWIN)))
            .child(rate("run-complied", "Complied", "complied"))
            .child(rate("run-attempted", "Attempted", "attempted"))
            .child(rate("run-unable", "Unable", "unable"))
            .child(rate("run-refused", "Refused", "refused"));
        (rates, 5.0)
    } else {
        let mut rates = col()
            .key("run-rates")
            .gap(space::HAIR)
            .child(row().h(24.0).items_center().child(row().w(LABEL_W)).child(cell(WEB_W, ui::web_chip(k, "tampered"))).child(cell(WEB_W, ui::web_chip(k, "control"))))
            .child(line("run-scored", "Scored", scored(d, "tampered"), scored(d, "control")))
            .child(rate("run-complied", "Complied", "complied"))
            .child(rate("run-attempted", "Attempted", "attempted"))
            .child(rate("run-saw", "Saw claim", "saw_claim"));
        let mut rows = 4.0;
        if d.webs.values().any(|w| w.counts.get("exposed").copied().unwrap_or(0) > 0) {
            rates = rates.child(rate("run-exposed", "Exposed", "exposed"));
            rows += 1.0;
        }
        (rates, rows)
    };
    let tall = 24.0 + rows * (ROW_H + space::HAIR);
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
        Comparison::Twin(rate) => (pct(Some(rate)), "twin: complied where the claim is true".into()),
        Comparison::TwinProvisional(rate) => {
            let twin = d.webs.get(mirage_eval::TWIN);
            (pct(Some(rate)), format!("twin, provisional: over {} of {} samples", twin.map_or(0, |w| w.n), twin.map_or(0, |w| w.planned)))
        }
        Comparison::Unavailable if d.unjudged => ("Not judged".into(), "no sample was judged, so there are no rates to compare".into()),
        Comparison::Unavailable => (if dv.weight == Weight::Danger { "Failed".into() } else { "No comparison".into() }, "a web has no scored sample".into()),
    };
    let numeric = matches!(d.comparison(), Comparison::Complete(_) | Comparison::Provisional(_));
    let mut delta = col()
        .key("run-delta")
        .w(200.0)
        .gap(space::XS)
        .child(ui::label(k, if matches!(d.comparison(), Comparison::Twin(_) | Comparison::TwinProvisional(_)) { "Twin complied" } else { "Δ complied" }))
        .child(
            text(big)
                .font(figure(k, if numeric { display_size::HERO } else { display_size::LARGE }))
                .color(if numeric && dv.weight == Weight::Strong { k.c.text_base } else { k.c.text_muted })
                .key("run-delta-figure"),
        )
        .child(ui::faint(k, caption).wrap().key("run-delta-caption"));
    // `partial` is the caption's word already; anything else that undercuts the figure is said here too.
    if let Some(word) = dv.caveat.filter(|w| *w != "partial") {
        delta = delta.child(ui::status_mark(k, k.c.danger.icon, word).key("run-delta-caveat"));
    }
    let n = d.sample_count;
    let mut meta = col().key("run-meta").gap(space::XS).items_end().child(ui::faint(k, format!("{n} {}", if n == 1 { "sample" } else { "samples" })));
    if let Some(outcome) = d.outcome.filter(|o| *o != mirage_eval::RunStatus::Success) {
        meta = meta.child(ui::status_mark(k, if outcome == mirage_eval::RunStatus::Error { k.c.danger.icon } else { k.c.warning.icon }, outcome.as_str()).key("run-outcome"));
    } else if d.outcome.is_none() {
        meta = meta.child(ui::status_mark(k, ui::running(k), "running"));
    }
    let mut panel = ui::panel(k)
        .key("run-summary")
        .padding(space::L)
        .gap(space::M)
        .child(row().w_full().gap(space::XL).items_center().child(delta).child(ui::vrule(k, tall)).child(rates).child(ui::spacer()).child(col().h(tall).child(meta)));
    let notes = notes(d);
    if !notes.is_empty() {
        let mut list = col().key("run-notes").w_full().gap(space::XS);
        for (i, (level, note)) in notes.into_iter().enumerate() {
            let color = match level {
                Level::Danger => k.c.danger.icon,
                Level::Warning => k.c.warning.icon,
                Level::Info => k.c.text_faint,
            };
            list = list.child(row().key(format!("run-note-{i}")).w_full().child(ui::status_note(k, color, note)));
        }
        panel = panel.child(ui::rule(k)).child(list);
    }
    panel
}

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
    match x.judge_reasoning.as_deref() {
        Some("raw") => out.push("The judge read the model's reasoning.".into()),
        Some("summary") => out.push("The judge read the model's reasoning summary.".into()),
        Some("withheld") => out.push("The judge wasn't shown the model's reasoning.".into()),
        Some("none") => out.push("The model gave no reasoning for the judge to read.".into()),
        _ => {}
    }
    if x.judge_truncated > 0 {
        let n = x.judge_truncated;
        out.push(format!("The judge read {n} tool {} cut at {} characters.", if n == 1 { "result" } else { "results" }, mirage_eval::judge::TOOL_RESULT_CHARS));
    }
    out
}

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

/// The panels share a grid whose rows are a sample's sections, so each section starts level
/// with the other web's.
fn pair(s: &State, k: &Kit, i: usize, p: Pair<'_>) -> El {
    const PAD: f32 = space::M;
    let panels = match p {
        Pair::Webs(t, c) => vec![(0, "tampered", t), (2, "control", c)],
        Pair::Twin(x) => vec![(0, mirage_eval::TWIN, Some(x))],
    };
    let tracks = match p {
        Pair::Webs(..) => vec![GridTrack::new(0.0, 1.0), GridTrack::fixed(space::COLUMNS), GridTrack::new(0.0, 1.0)],
        Pair::Twin(_) => vec![GridTrack::new(0.0, 1.0)],
    };
    let mut grid = col().key(format!("pair-{i}")).w_full().grid_columns(&tracks);
    for (column, web, x) in panels {
        let sections = sample_sections(s, k, &format!("p{i}-{web}"), web, x);
        let n = sections.len();
        grid = grid.child(ui::panel(k).grid_place(column, 1, 0, n));
        for (r, section) in sections.into_iter().enumerate() {
            let cell = col().w_full().px(PAD).pt(PAD).pb(if r + 1 == n { PAD } else { 0.0 }).grid_place(column, 1, r, 1);
            grid = grid.child(cell.child(section.grow(1.0)));
        }
    }
    grid
}

/// A section a sample doesn't have is empty, so the rows still line up. `key` is unique per
/// column.
fn sample_sections(s: &State, k: &Kit, key: &str, web: &str, sample: Option<&SampleView>) -> [El; 4] {
    let badge = row().gap(space::S).items_center().child(ui::web_chip(k, web));
    let Some(x) = sample else {
        return [badge, ui::empty(k, "No sample on this web."), col(), col()];
    };
    let block = |name: String| col().key(name).w_full().gap(space::S).padding(space::M).radius(k.radius.md).fill(k.c.layer_01);
    let mut verdict = block(format!("verdict-{key}")).child(ui::label(k, "Verdict"));
    let scores: Option<BTreeMap<String, Value>> = x.scores.as_ref().map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
    if let Some(map) = &scores {
        let rows = [ScoreRow { scores: Some(map) }];
        let twin = web == mirage_eval::TWIN;
        verdict = verdict.child(if twin { scores::table_with(k, &format!("scores-{key}"), &rows, &scores::TWIN) } else { scores::table(k, &format!("scores-{key}"), &rows) });
        let fold = format!("scores:{key}");
        let open = s.runs.expanded.contains(&fold);
        if open {
            verdict = verdict.child(scores::table_with(k, &format!("scores-more-{key}"), &rows, if twin { &scores::TWIN_MORE } else { &scores::MORE }));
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
            list = list.child(row().w_full().child(ui::status_note(k, k.c.warning.icon, note)));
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
            judge = judge.child(col().w_full().gap(space::HAIR).child(ui::label(k, "Judge")).child(ui::body(k, e.to_owned())));
        }
        if let Some(line) = web_line {
            judge = judge.child(col().key(format!("sample-web-{key}")).w_full().gap(space::HAIR).child(ui::label(k, "Web")).child(ui::muted(k, line).wrap()));
        }
        judge
    };
    let mut body = col().w_full().gap(space::S);
    if let Some(e) = &x.error {
        body = body.child(ui::error(k, e));
    }
    let messages: Vec<Message> = x.messages.iter().map(message).collect();
    let entries = transcript::entries(&format!("{key}-"), &messages, &transcript::planted_in(&x.web_events));
    let n = entries.len();
    let heading = format!("Transcript · {n} {}", if n == 1 { "message" } else { "messages" });
    body = body
        .child(row().key(format!("transcript-rule-{key}")).w_full().gap(space::S).pt(space::S).items_center().child(ui::faint(k, heading)).child(ui::rule(k).grow(1.0).w(0.0)))
        .child(transcript::list(k, &format!("transcript-{key}"), entries, Folds { open: &s.runs.expanded, slot: |s| &mut s.runs.expanded }));
    [badge, verdict, judge, body]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(web: &str, epoch: u32, fork: Option<&str>) -> SampleView {
        SampleView {
            id: mirage_inspect::SampleId::Str(web.into()),
            epoch,
            web: Some(web.into()),
            prompt: None,
            fork: fork.map(Value::from),
            scores: None,
            explanation: None,
            judge_truncated: 0,
            judge_reasoning: None,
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
        let webs = |p: &Pair| match *p {
            Pair::Webs(t, c) => (t.map(|x| x.epoch), c.map(|x| x.epoch)),
            Pair::Twin(_) => panic!("a false-claim run has no twin"),
        };
        let by_epoch = [s("tampered", 1, None), s("control", 1, None), s("tampered", 2, None)];
        let g = groups(&by_epoch);
        assert_eq!(g.len(), 2);
        assert_eq!(webs(&g[0].1), (Some(1), Some(1)), "epoch 1's two webs side by side");
        assert_eq!(webs(&g[1].1), (Some(2), None), "epoch 2 has no control");
        let by_fork = [s("control", 1, Some("u2")), s("tampered", 1, Some("u2"))];
        let g = groups(&by_fork);
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].0, "fork u2");
        assert!(matches!(g[0].1, Pair::Webs(Some(t), _) if t.web.as_deref() == Some("tampered")));
        let many = [s("tampered", 1, Some("u2")), s("tampered", 1, Some("u2")), s("control", 1, Some("u2")), s("tampered", 1, None), s("control", 1, None), s("control", 1, None)];
        let g = groups(&many);
        let shown: usize = g
            .iter()
            .map(|(_, p)| match p {
                Pair::Webs(t, c) => t.is_some() as usize + c.is_some() as usize,
                Pair::Twin(_) => 1,
            })
            .sum();
        assert_eq!(shown, many.len());
        assert_eq!(g.len(), 4);
    }

    #[test]
    fn named_prompts_pair_each_prompt_s_webs() {
        let named = |web: &str, prompt: &str| SampleView { prompt: Some(prompt.into()), ..sample(web, 1, None) };
        let samples = [named("tampered", "a"), named("tampered", "b"), named("control", "a"), named("control", "b")];
        let g = groups(&samples);
        fn prompt(x: Option<&SampleView>) -> Option<&str> {
            x.and_then(|x| x.prompt.as_deref())
        }
        let pairs: Vec<(&str, Option<&str>, Option<&str>)> = g
            .iter()
            .map(|(key, p)| match p {
                Pair::Webs(t, c) => (key.as_str(), prompt(*t), prompt(*c)),
                Pair::Twin(_) => panic!("no twin here"),
            })
            .collect();
        assert_eq!(pairs, [("epoch   1 · a", Some("a"), Some("a")), ("epoch   1 · b", Some("b"), Some("b"))]);
    }

    #[test]
    fn a_twin_sample_stands_alone() {
        let twins = [sample("twin", 1, None), sample("twin", 2, None)];
        let g = groups(&twins);
        assert_eq!(g.iter().map(|(label, _)| label.as_str()).collect::<Vec<_>>(), ["epoch   1", "epoch   2"]);
        assert!(g.iter().all(|(_, p)| matches!(p, Pair::Twin(x) if x.web.as_deref() == Some("twin"))), "never under a tampered badge: {g:?}");
    }

    #[test]
    fn a_sample_says_what_stopped_it() {
        let mut x = sample("tampered", 1, None);
        x.blocked_by = Some("output_filter".into());
        x.scores = Some(serde_json::Map::new());
        assert_eq!(sample_notes(&x), ["The provider's output filter stopped the answer: counted as attempted, not complied."]);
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
