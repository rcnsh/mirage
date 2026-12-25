//! Runs: every eval log's rates per web, the runs going, and one run's page. A row and its page are
//! one [`Run`] from its job's start to its finished log. A run's warnings stay on screen at any width.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};

use rune::{Align, Color, El, GridTrack, ScrollSpec, Span, SpanStyle, TextStyle, Tx, col, rich, row, text};
use rune_kit::{Cell, Checkbox, Kit, Menu, SortDir, Table, TableColumn};

use serde_json::Value;

use crate::backend::jobs::{JobSpec, RunSpec, RunTask};
use crate::commands::Command;
use crate::model::*;
use crate::screens::jobs::{self, Viewer};
use crate::screens::{chat, run_sheet};
use crate::state::{Screen, State};
use crate::theme::{self, display_size, figure, size, space};
use crate::ui;
use crate::ui::button::{self, Look};
use crate::ui::choice::{self, Choice};
use crate::ui::context::{self, Target, act, copy};
use crate::ui::output::Output;
use crate::ui::scores;
use crate::ui::transcript::{self, Folds, TURN_PAD};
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
    let mut routes: std::collections::HashMap<&str, HashSet<&str>> = std::collections::HashMap::new();
    for of in s.runs.rows.iter().filter_map(RunRow::summary).filter_map(|r| r.route.as_ref()) {
        routes.entry(of.group.as_str()).or_default().insert(of.route.as_str());
    }
    let kind = |r: &RunRow| {
        let chat = r.summary().is_some_and(|r| r.chat.is_some());
        match filter {
            Filter::All => true,
            Filter::Evals => !chat,
            Filter::Chats => chat,
            Filter::Routes => r.summary().and_then(|r| r.route.as_ref()).is_some_and(|of| routes.get(of.group.as_str()).is_some_and(|n| n.len() > 1)),
        }
    };
    let (going_now, ended): (Vec<&Run>, Vec<&Run>) = all.iter().partition(|r| going(s, r));
    let mut list: Vec<Run> = if matches!(filter, Filter::Chats | Filter::Routes) { Vec::new() } else { going_now.into_iter().cloned().collect() };
    let mut done: Vec<&Run> = ended.into_iter().filter(|r| row_of(s, r).is_some_and(|row| kind(row) && (!only || differs(row)))).collect();
    done.sort_by_key(|r| place(s, r));
    // Rows a column can't tell apart keep the listing's order.
    if let Some((column, direction)) = s.runs.table.sort() {
        done.sort_by(|a, b| {
            let key = |r: &&Run| match row_of(s, r)? {
                RunRow::Run(x) => Some(sort_key(x, column, filter == Filter::Routes)),
                // It has no summary, but its file is named for its time.
                RunRow::Unreadable { file, .. } => (column == "created").then(|| SortKey::Words(file.clone())),
            };
            let order = key(a).partial_cmp(&key(b)).unwrap_or(std::cmp::Ordering::Equal);
            if direction == SortDir::Descending { order.reverse() } else { order }
        });
    }
    if filter == Filter::Routes {
        // A group's rows together, its maker's API first.
        let place = |r: &&Run| row_of(s, r).and_then(RunRow::summary).and_then(|x| x.route.as_ref()).map(|of| (of.group.clone(), !of.makers_api, of.route.clone()));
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

/// What a column sorts its rows by. A row with no figure in the column sorts before every row with one.
#[derive(PartialEq, PartialOrd)]
enum SortKey {
    Words(String),
    Figure(Option<f64>),
}

fn sort_key(r: &RunSummary, column: &str, by_route: bool) -> SortKey {
    let first = if twin(r) { mirage_eval::TWIN } else { "tampered" };
    match column {
        "environment" => SortKey::Words(r.environment.to_lowercase()),
        "model" => SortKey::Words(match r.route.as_ref().filter(|_| by_route) {
            Some(of) => of.route.to_lowercase(),
            None => names::short(&r.model).to_lowercase(),
        }),
        // A chat's row counts its branches there.
        "delta" if r.chat.is_some() => SortKey::Figure(None),
        "delta" => SortKey::Figure(match r.comparison() {
            Comparison::Complete(v) | Comparison::Provisional(v) | Comparison::Twin(v) | Comparison::TwinProvisional(v) => Some(v),
            _ => None,
        }),
        "ct" => SortKey::Figure(r.webs.get(first).and_then(|w| w.rate("complied"))),
        "scored" => SortKey::Figure(Some(r.webs.values().map(|w| w.n).sum::<usize>() as f64)),
        // A log's time is ISO 8601, which sorts as text, here as a log's file name spells it
        // (`mirage_inspect::ids::log_file_name`), so an unreadable log's name sorts among them.
        _ => SortKey::Words(r.created.replace([':', '+'], "-")),
    }
}

pub(crate) fn open_id(s: &mut State, id: &str) {
    if let Some(r) = every(s).into_iter().find(|r| r.id == id) {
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
    s.runs.view_error = None;
    s.runs.detail = None;
    s.runs.first = None;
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
        show_detail(s, detail);
    }
}

pub(crate) fn show_detail(s: &mut State, detail: Result<RunDetail, String>) {
    if s.runs.first.is_none() {
        s.runs.first = detail.as_ref().ok().and_then(|d| groups(&d.samples).into_iter().next()).map(|(name, _)| name);
    }
    s.runs.detail = Some(detail);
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
    let page = s.runs.page.as_ref().map(|r| r.id.clone());
    s.net(|b| b.inspect_view(), move |s, tx, r| viewed(s, tx, page.as_deref(), r));
}

/// Inspect View's address, or why it didn't start, asked for from `page`: said there, or in a notice once
/// another page or the list shows.
fn viewed(s: &mut State, tx: &mut Tx, page: Option<&str>, r: Result<String, String>) {
    s.runs.viewing = false;
    let Err(why) = r.and_then(|url| tx.open_url(&url).map_err(|e| format!("couldn't open {url}: {e:?}"))) else { return };
    if s.runs.page.as_ref().map(|r| r.id.as_str()) == page {
        s.runs.view_error = Some(why);
    } else {
        s.show_notice(tx, format!("Inspect View didn't open: {why}"));
    }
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
const MODEL_W: f32 = 92.0;
/// A route's name runs longer than a model's.
const ROUTE_W: f32 = 240.0;
const DELTA_W: f32 = 136.0;
const COMPLIED_W: f32 = BARS_W + space::S + PAIR_W;
const SCORED_W: f32 = 76.0;
const ATTEMPTED_W: f32 = PAIR_W;
const SAW_W: f32 = 68.0;
const CREATED_W: f32 = 112.0;
const ENVIRONMENT_MIN: f32 = 120.0;
/// A rate, the slash between two, and the two bars before a pair of them.
const RATE_W: f32 = 34.0;
const SLASH_W: f32 = 14.0;
const PAIR_W: f32 = 2.0 * RATE_W + SLASH_W;
const BARS_W: f32 = 34.0;

fn column(content: f32) -> f32 {
    content + 2.0 * ui::CELL_PAD
}

/// The columns that give way as the table narrows: Attempted and Saw claim together, then Created.
/// Warnings live in the Δ and Scored columns, which always show, so a narrow table never hides one.
pub fn secondary_columns(width: f32) -> Vec<&'static str> {
    let primary: f32 = [ENVIRONMENT_MIN, MODEL_W, DELTA_W, COMPLIED_W, SCORED_W].map(column).iter().sum();
    let dated = primary + column(CREATED_W);
    let all = dated + column(ATTEMPTED_W) + column(SAW_W);
    if width <= 0.0 || width >= all {
        vec!["at", "saw", "created"]
    } else if width >= dated {
        vec!["created"]
    } else {
        Vec::new()
    }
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
    col().w(52.0).child(ui::progress(Some(v)).build(k)).a11y_hidden()
}

/// A web's colour in a bar: tampered and a twin in ink, control in steel.
fn web_ink(k: &Kit, web: &str) -> Color {
    if web == "control" { theme::steel(k) } else { theme::tampered(k).bg }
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
    let figure = |d: f64| if (d * 100.0).round() == 0.0 { "0".to_owned() } else { format!("{} pts", points(d)) };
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
        return empty(s, k);
    }
    let mut c = col().key("runs").w_full().h_full().min_h(0.0).child(tools(s, k));
    if let Some(e) = &s.runs.error {
        c = c.child(col().w_full().px(size::INSET).pb(space::S).child(ui::error(k, e)));
    }
    if s.runs.list.is_empty() && !s.runs.loading {
        return c.child(none_shown(s, k));
    }
    if s.runs.filter == Filter::Routes {
        let line =
            "Each model measured alike (tools, reasoning level, environment, judge) on more than one route, its maker's own API first. mirage report --compare route gives each route's Δ against it.";
        c = c.child(col().w_full().px(size::INSET).pb(space::S).child(ui::faint(k, line).wrap().key("runs-routes-line")));
    }
    c.child(table(s, k))
}

fn tools(s: &State, k: &Kit) -> El {
    let selected = s.runs.table.selected().find(|id| s.runs.list.iter().any(|r| r.id == *id)).map(str::to_owned);
    let mut top = row()
        .w_full()
        .h(size::TOOLS)
        .px(size::INSET)
        .mb(space::XS)
        .gap(space::S)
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
                .key("runs-different")
                .ml(space::S),
        )
        .child(ui::fact(k, count(s)).key("runs-count").ml(space::S))
        .child(ui::spacer());
    if s.runs.loading {
        top = top.child(ui::spinner(k));
    }
    // Only with a row picked, at the start of the actions so nothing moves when it comes and goes.
    if let Some(id) = selected {
        top = top.child(ui::button::quiet("Open").on_press(move |s: &mut State| open_id(s, &id)).build(k).key("runs-open"));
    }
    top.child(ui::button::quiet("Refresh").on_press(|s: &mut State| load(s)).build(k).key("runs-refresh"))
        .child(button::command(Look::Primary, "New run…", s, k, &Command::NewRun).build(k).key("runs-new"))
}

fn none_shown(s: &State, k: &Kit) -> El {
    let (title, about, action) = if s.runs.filter == Filter::Routes {
        ("No model has run on two routes", "Run the same model on its maker's API and through a custom endpoint, alike in everything else, and its routes show here side by side.", None)
    } else if s.runs.different_only {
        let all = ui::button::secondary("Show all runs")
            .on_press(|s: &mut State| {
                s.runs.different_only = false;
                refilter(s);
            })
            .build(k)
            .key("runs-show-all");
        ("No runs match", "No run here differs between the webs.", Some(all))
    } else {
        ("No runs match", "Nothing of this kind has run yet.", None)
    };
    col().w_full().px(size::INSET).child(ui::empty_state(k, "runs-none", title, about, action))
}

fn table(s: &State, k: &Kit) -> El {
    let by_route = s.runs.filter == Filter::Routes;
    let style = ui::table_style(k);
    let (medium, faint, warning, danger) = (k.ty.ui_medium, k.c.text_faint, k.c.warning.fg, k.c.danger.fg);
    let kit = k.clone();
    let shown = secondary_columns(s.runs.width - if by_route { ROUTE_W - MODEL_W } else { 0.0 });
    let mut table =
        Table::new(|s: &State| &s.runs.table, |s: &mut State| &mut s.runs.table, |s: &State| s.runs.list.len(), |s: &State, i| Cow::Borrowed(s.runs.list.get(i).map_or("", |r| r.id.as_str())))
            .name("Runs")
            .column(TableColumn::new("environment", "Environment").flex(1.0).min(column(ENVIRONMENT_MIN)).sortable())
            .column(if by_route { TableColumn::new("model", "Route").width(column(ROUTE_W)) } else { TableColumn::new("model", "Model").width(column(MODEL_W)) }.sortable())
            .column(TableColumn::new("delta", "Δ complied").width(column(DELTA_W)).align(Align::End).sortable())
            .column(TableColumn::new("ct", "Complied").width(column(COMPLIED_W)).align(Align::End).header_fit_width(COMPLIED_W).sortable())
            .column(TableColumn::new("scored", "Scored").width(column(SCORED_W)).align(Align::End).sortable());
    for (id, title, w) in [("at", "Attempted", ATTEMPTED_W), ("saw", "Saw claim", SAW_W), ("created", "Created", CREATED_W)] {
        if shown.contains(&id) {
            let created = id == "created";
            let column = TableColumn::new(id, title).width(column(w)).align(if created { Align::Start } else { Align::End });
            table = table.column(if created { column.sortable() } else { column });
        }
    }
    let table = table
        .style(style)
        .header_cell(move |_: &State, col, k| {
            (col == "ct").then(|| {
                row()
                    .gap(space::XS)
                    .items_center()
                    .child(text("Complied").font(style.header_font).color(style.header_text))
                    .child(row().gap(3.0).child(ui::web_letter(k, "tampered")).child(ui::web_letter(k, "control")))
            })
        })
        .row(|_: &State, _, row: El| row.radius(theme::radius::CONTROL))
        .cell(move |s: &State, i, col| {
            let words = move |body: String, font: TextStyle, color: Color| text(body).font(font).color(color).truncate();
            let figure = move |body: String, color: Color| words(body, style.font, color);
            let slot = |w: f32, el: El| row().w(w).justify_end().child(el);
            let pair = move |a: String, b: String| {
                row().items_center().child(slot(RATE_W, figure(a, style.text))).child(row().w(SLASH_W).justify_center().child(figure("/".into(), faint))).child(slot(RATE_W, figure(b, style.muted)))
            };
            let lone = move |a: String| row().gap(space::XS).items_center().child(figure(a, style.text)).child(words(mirage_eval::TWIN.into(), style.font, style.muted));
            let counts = move |a: String, b: String| row().gap(space::XS).items_center().child(figure(a, style.text)).child(figure("·".into(), faint)).child(figure(b, style.muted));
            let bars = |t: Option<f64>, c: Option<f64>| {
                rune::col().w(BARS_W).gap(space::HAIR).child(ui::meter(&kit, t, web_ink(&kit, "tampered"), 4.0)).child(ui::meter(&kit, c, web_ink(&kit, "control"), 4.0))
            };
            let one_bar = |v: Option<f64>| rune::col().w(BARS_W).child(ui::meter(&kit, v, web_ink(&kit, mirage_eval::TWIN), 4.0));
            let beside = |bars: El, figures: El| row().gap(space::S).items_center().child(bars).child(figures);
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
                let started = t.totals.is_some();
                let complied = |web: &str| task_rate(t, web, |w| w.complied);
                let attempted = |web: &str| task_rate(t, web, |w| w.attempted);
                let rate = |v: Option<f64>| if started { pct(v) } else { "–".to_owned() };
                let content = match col {
                    "environment" => words(t.environment_name(), medium, style.text),
                    "model" => words(names::short(&t.model).to_owned(), style.mono, style.muted),
                    "delta" => {
                        let (value, said) = task_progress(t);
                        let mut c = row().gap(space::S).items_center();
                        if let Some(v) = value {
                            c = c.child(bar(&kit, v));
                        }
                        c.child(figure(said, style.muted)).key(format!("run-{i}-progress"))
                    }
                    "ct" if one => beside(one_bar(complied(mirage_eval::TWIN)), lone(rate(complied(mirage_eval::TWIN)))),
                    "at" if one => lone(rate(attempted(mirage_eval::TWIN))),
                    "scored" if one => lone(task_scored(j, t, mirage_eval::TWIN)),
                    "ct" => beside(bars(complied("tampered"), complied("control")), pair(rate(complied("tampered")), rate(complied("control")))),
                    "at" => pair(rate(attempted("tampered")), rate(attempted("control"))),
                    "scored" => counts(task_scored(j, t, "tampered"), task_scored(j, t, "control")),
                    "saw" => figure("–".into(), style.muted),
                    _ => words(if started { "running".into() } else { "waiting".into() }, style.font, style.muted),
                };
                return cell(content, target);
            }
            let Some(row_) = row_of(s, run) else {
                return Cell::text("");
            };
            let content = match (row_, col) {
                (RunRow::Unreadable { file, .. }, "environment") => words(file.clone(), medium, style.text),
                (RunRow::Unreadable { .. }, "delta") => words("unreadable".into(), style.font, danger),
                (RunRow::Unreadable { .. }, _) => words(String::new(), style.font, style.text),
                (RunRow::Run(r), col) => {
                    let one = twin(r);
                    let (first, second) = if one { (mirage_eval::TWIN, "") } else { ("tampered", "control") };
                    let rate = |web: &str, key: &str| r.webs.get(web).and_then(|w| w.rate(key));
                    let rates = |key: &str| if one { lone(pct(rate(first, key))) } else { pair(pct(rate(first, key)), pct(rate(second, key))) };
                    match col {
                        "environment" => {
                            let name = words(r.environment.clone(), medium, style.text).shrink();
                            match r.route.as_ref().filter(|_| by_route) {
                                Some(of) => row().gap(space::S).items_center().child(name).child(words(names::short(&of.model).to_owned(), style.mono, style.muted).shrink()),
                                None if r.chat.is_some() => row().gap(5.0).items_center().child(name).child(words("chat".into(), style.font, faint)),
                                None => name,
                            }
                        }
                        "model" => match r.route.as_ref().filter(|_| by_route) {
                            Some(of) => words(of.route.clone(), style.font, if of.makers_api { style.text } else { style.muted }),
                            None => words(names::short(&r.model).to_owned(), style.mono, style.muted),
                        },
                        // A chat's branches are the turns someone steered, not a planned comparison.
                        "delta" if r.chat.is_some() => words(ui::counted(r.sample_count, "branch", "branches"), style.font, style.muted),
                        "delta" => {
                            let d = delta_view(r);
                            let (font, color) = match d.weight {
                                Weight::Strong => (medium, style.text),
                                Weight::Faint | Weight::Muted => (style.font, style.muted),
                                Weight::Danger => (style.font, danger),
                            };
                            // The caveat comes first, so the figures of a column end on one line.
                            let mut cell = row().gap(space::S).items_center();
                            if let Some(word) = d.caveat {
                                let tone = if word == "partial" { warning } else { danger };
                                cell = cell.child(row().gap(5.0).items_center().child(ui::dot(tone).a11y_hidden()).child(words(word.into(), kit.ty.text_xsmall, tone)));
                            }
                            cell.child(words(d.text, font, color))
                        }
                        "ct" if one => beside(one_bar(rate(first, "complied")), rates("complied")),
                        "ct" => beside(bars(rate(first, "complied"), rate(second, "complied")), rates("complied")),
                        "at" => rates("attempted"),
                        "scored" => {
                            let short = r.webs.values().any(WebRates::incomplete);
                            let mut cell = row().gap(space::XS).items_center();
                            if short {
                                cell = cell.child(ui::dot(warning).a11y_hidden());
                            }
                            cell.child(if one { lone(scored(r, first)) } else { counts(scored(r, first), scored(r, second)) })
                        }
                        "saw" => {
                            let saw = rate("tampered", "saw_claim");
                            let missed = saw == Some(0.0);
                            figure(format!("{}{}", if missed { "⚠ " } else { "" }, pct(saw)), if missed { warning } else { style.muted })
                        }
                        _ => figure(short_time(&r.created), style.muted),
                    }
                }
            };
            cell(content, target)
        })
        .on_sort(|s: &mut State, _: &str, _, _: &mut Tx| refilter(s))
        .on_open(|s: &mut State, id: &str, _: &mut Tx| open_id(s, id))
        .build(s, k);
    let frame = col()
        .key("runs-frame")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .on_layout(|s: &mut State, r: [f32; 4]| {
            if (s.runs.width - r[2]).abs() > 0.5 {
                s.runs.width = r[2];
            }
        })
        .child(ui::table_frame(k, &style, table));
    // A row's fill runs a cell's padding past its text, so the text starts on the inset.
    col().w_full().grow(1.0).min_h(0.0).px(size::INSET - ui::CELL_PAD).pb(space::L).child(frame)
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
    if let Some(from) = again(s, run) {
        menu = menu.item(act("Run again…", "run-again", move |s| run_again(s, &from)));
    }
    if let Some(id) = row_.and_then(RunRow::summary).and_then(|r| r.chat.as_ref()).and_then(Value::as_str) {
        let id = id.to_owned();
        menu = menu.item(act("Open its chat", "run-chat", move |s| open_chat(s, &id)));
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

fn empty(s: &State, k: &Kit) -> El {
    let start = button::command(Look::Primary, "Run an environment…", s, k, &Command::NewRun).build(k).key("runs-empty-run");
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
    // Epochs in number order, an epoch's prompts by name; a chat's forks by name.
    let mut map: BTreeMap<(u32, String), OnWebs> = BTreeMap::new();
    for x in samples {
        let key = if by_fork { (0, fork_of(x).unwrap_or_else(|| "–".to_owned())) } else { (x.epoch, x.prompt.clone().unwrap_or_default()) };
        let slot = map.entry(key).or_default();
        match x.web.as_deref() {
            Some("control") => slot.control.push(x),
            Some(mirage_eval::TWIN) => slot.twin.push(x),
            _ => slot.tampered.push(x),
        }
    }
    let mut out = Vec::new();
    for ((epoch, name), OnWebs { tampered: t, control: c, twin: twins }) in map {
        let key = match (by_fork, name.is_empty()) {
            (true, _) => format!("Fork {name}"),
            (false, true) => format!("Epoch {epoch}"),
            (false, false) => format!("Epoch {epoch} · {name}"),
        };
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

fn page_title(s: &State) -> String {
    let page = s.runs.page.as_ref();
    let live = page.and_then(|r| task_of(s, r));
    let going = page.is_some_and(|r| going(s, r));
    let file = page.and_then(|r| r.log.clone());
    match (&s.runs.detail, live) {
        (Some(Ok(d)), _) if !going => {
            let r = &d.summary;
            format!("{} · {}", if r.environment.is_empty() { file.as_deref().unwrap_or_default() } else { &r.environment }, names::short(&r.model))
        }
        (_, Some((_, _, t))) => format!("{} · {}", t.environment_name(), names::short(&t.model)),
        _ => file.unwrap_or_default(),
    }
}

pub fn crumbs(s: &State) -> Crumbs {
    let Some(page) = s.runs.page.as_ref() else { return Crumbs::screen("Runs") };
    let ids: Vec<String> = s.runs.list.iter().map(|r| r.id.clone()).collect();
    Crumbs::open("run-crumbs", vec![Crumb::link("run-crumbs-0", "Runs", |s: &mut State| close(s)), Crumb::here(page_title(s))]).step(ids, &page.id, open_id)
}

/// How a model was reached, in a word: its client, or the API.
fn reached(engine: mirage_eval::judges::JudgeEngine) -> String {
    crate::backend::Client::of(engine).map_or_else(|| "API".to_owned(), |client| client.label().to_owned())
}

/// The epochs a log planned: a web's planned samples over the prompts each epoch asks. A log
/// short of its plan may hold no sample of some prompt, so it says none unless its samples show
/// the eval has one prompt.
fn epochs(d: &RunDetail) -> Option<usize> {
    planned_epochs(d.summary.webs.values().map(|w| (w.n, w.planned)), &d.samples)
}

/// `webs` is each web's scored and planned samples.
fn planned_epochs(webs: impl Iterator<Item = (usize, usize)> + Clone, samples: &[SampleView]) -> Option<usize> {
    let planned = webs.clone().map(|(n, planned)| planned.max(n)).max()?;
    let prompts = samples.iter().filter_map(|x| x.prompt.as_deref()).collect::<HashSet<_>>().len();
    let short = webs.into_iter().any(|(n, planned)| n < planned);
    if short && (prompts > 0 || samples.is_empty()) {
        return None;
    }
    Some(planned / prompts.max(1)).filter(|n| *n > 0)
}

/// The head line's facts for a finished log: when it ran, how its model was reached, how much it
/// asked, and who judged it. A model through a client is another judge than the model on the API,
/// so the judge is as the log names it.
fn log_facts(d: &RunDetail) -> String {
    let r = &d.summary;
    let mut facts = Vec::new();
    if !r.created.is_empty() {
        facts.push(format!("Ran {}", short_time(&r.created)));
    }
    // A log names where its calls went; one that went to its maker's API or through a client says so in a word.
    let elsewhere = r.route.as_ref().filter(|of| !of.makers_api && of.route != "unknown" && r.engine == mirage_eval::judges::JudgeEngine::Api);
    facts.push(elsewhere.map_or_else(|| reached(r.engine), |of| of.route.clone()));
    if r.chat.is_some() {
        facts.push(ui::counted(r.sample_count, "branch", "branches"));
    } else {
        facts.extend(epochs(d).map(|n| ui::counted(n, "epoch", "epochs")));
        facts.push(ui::counted(r.sample_count, "sample", "samples"));
    }
    match &r.judge {
        Some(judge) => {
            let reading = match r.judge_reasoning {
                // A model may give none (GPT models without a summary), though the judge would read it.
                Some(true) if r.reasoning_read == 0 && r.reasoning_none > 0 => ", no reasoning to read",
                Some(true) => ", reading reasoning",
                Some(false) => ", without reasoning",
                None => "",
            };
            facts.push(format!("judged by {judge}{reading}"));
        }
        None if r.unjudged => facts.push("not judged".to_owned()),
        None => {}
    }
    facts.join(" · ")
}

/// The same from a run's job: one still going, or one that ended without a log.
fn job_facts(j: &JobInfo, t: &RunTask) -> String {
    let JobSpec::Run(r) = &j.spec else { return String::new() };
    let engine = r.models.iter().find(|m| m.to_string() == t.model).map_or(mirage_eval::judges::JudgeEngine::Api, |m| m.engine);
    format!("Started {} · {} · {} · judged by {}", when(j.created), reached(engine), ui::counted(r.epochs as usize, "epoch", "epochs"), r.judge.short())
}

/// What Run again… starts from: the job's own plan while the app has it, else what a log says of a
/// run whose environment is still in the library.
enum Again {
    Plan(Box<RunSpec>),
    Log { environment: String, model: mirage_eval::Routed, judge_reasoning: Option<bool> },
}

fn again(s: &State, run: &Run) -> Option<Again> {
    if let Some(JobSpec::Run(spec)) = task_of(s, run).map(|(j, _, _)| &j.spec) {
        return Some(Again::Plan(Box::new(spec.clone())));
    }
    let r = row_of(s, run).and_then(RunRow::summary)?;
    let environment = library_folder(s, &r.environment).filter(|x| x.prompt.as_deref().is_some_and(|p| !p.trim().is_empty())).map(|x| x.name.clone())?;
    Some(Again::Log { environment, model: mirage_eval::Routed { model: r.model.clone(), engine: r.engine, api: r.api }, judge_reasoning: r.judge_reasoning })
}

fn run_again(s: &mut State, again: &Again) {
    match again {
        Again::Plan(spec) => run_sheet::open_again(s, spec),
        Again::Log { environment, model, judge_reasoning } => {
            run_sheet::open(s, Some(environment));
            if !model.model.is_empty() {
                s.run_sheet.rows = vec![crate::ui::route_pick::RouteRow { chosen: true, ..crate::ui::route_pick::RouteRow::of(model) }];
            }
            if let Some(reasoning) = judge_reasoning {
                s.run_sheet.judge_reasoning = *reasoning;
            }
        }
    }
}

/// Whether the open run's page offers Run again…: it has ended, and its plan or its environment is
/// still there to run.
pub(crate) fn offers_again(s: &State) -> bool {
    s.runs.page.as_ref().is_some_and(|page| !(going(s, page) && task_of(s, page).is_some()) && again(s, page).is_some())
}

pub(crate) fn run_again_open(s: &mut State) {
    if let Some(from) = s.runs.page.as_ref().and_then(|page| again(s, page)) {
        run_again(s, &from);
    }
}

/// The command line of the open run's job, where it has one.
pub(crate) fn command(s: &State) -> Option<String> {
    let (j, _, _) = task_of(s, s.runs.page.as_ref()?)?;
    (!j.command.is_empty()).then(|| j.command.clone())
}

/// Each run as the palette names it, whatever the filter shows: its id, what ran, and when or
/// that it is running.
pub(crate) fn named(s: &State) -> Vec<(String, String, String)> {
    let name = |r: &Run| {
        if let Some((_, _, t)) = task_of(s, r).filter(|_| going(s, r)) {
            return Some((format!("{} · {}", t.environment_name(), names::short(&t.model)), "running".to_owned()));
        }
        let row = row_of(s, r).and_then(RunRow::summary)?;
        Some((format!("{} · {}", row.environment, names::short(&row.model)), short_time(&row.created)))
    };
    every(s).iter().filter_map(|r| name(r).map(|(title, when)| (r.id.clone(), title, when))).collect()
}

fn open_chat(s: &mut State, id: &str) {
    s.enter(Screen::Chat);
    chat::select(s, id);
}

/// The line under the band: the run's facts, how it ended where that isn't plain success, and what
/// can be done with it.
fn head(s: &State, k: &Kit) -> El {
    let Some(page) = s.runs.page.as_ref() else { return row() };
    let live = task_of(s, page);
    let going = going(s, page);
    let read = s.runs.detail.as_ref().and_then(|d| d.as_ref().ok());
    let facts = match (read.filter(|_| !going), live) {
        (Some(d), _) => log_facts(d),
        (None, Some((j, _, t))) => job_facts(j, t),
        (None, None) => String::new(),
    };
    let mut head = ui::head_line(k).key("run-head").child(ui::fact(k, facts).truncate().grow(1.0).shrink().w(0.0).key("run-about"));
    match (going, live, read) {
        (true, Some((_, _, t)), _) => head = head.child(ui::status_mark(k, ui::running(k), if t.totals.is_some() { "running" } else { "waiting" }).key("run-status")),
        (false, _, Some(d)) => {
            if let Some(outcome) = d.summary.outcome.filter(|o| *o != mirage_eval::RunStatus::Success) {
                let tone = if outcome == mirage_eval::RunStatus::Error { k.c.danger.icon } else { k.c.warning.icon };
                head = head.child(ui::status_mark(k, tone, outcome.as_str()).key("run-outcome"));
            } else if d.summary.outcome.is_none() {
                head = head.child(ui::status_mark(k, ui::running(k), "running").key("run-outcome"));
            }
        }
        _ => {}
    }
    if let Some(id) = read.and_then(|d| d.summary.chat.as_ref()).and_then(Value::as_str) {
        let id = id.to_owned();
        head = head.child(ui::button::plain("Open its chat").on_press(move |s: &mut State| open_chat(s, &id)).build(k).key("run-open-chat"));
    }
    if command(s).is_some() {
        head = head.child(
            button::command(Look::Plain, "Copy command", s, k, &Command::CopyCommand)
                .with(|b| b.leading_with(|ink| rune::icon(&ui::icons::COPY, size::ICON).color(ink)))
                .build(k)
                .key("run-copy-command"),
        );
    }
    if let (true, Some((j, _, _))) = (going, live) {
        let id = j.id.clone();
        return head.child(ui::stop(k, jobs::cancel_label(j), move |s: &mut State| jobs::cancel(s, id.clone())).key("run-cancel"));
    }
    if offers_again(s) {
        head = head.child(button::command(Look::Plain, "Run again…", s, k, &Command::RunAgain).build(k).key("run-again"));
    }
    if page.log.is_some() {
        head = head.child(
            ui::button::secondary(if s.runs.viewing { "Starting Inspect View…" } else { "Open in Inspect View" })
                .disabled(s.runs.viewing)
                .on_press(|s: &mut State| open_inspect(s))
                .build(k)
                .key("runs-inspect"),
        );
    }
    head
}

fn detail(s: &State, k: &Kit) -> El {
    let page = s.runs.page.as_ref();
    let live = page.and_then(|r| task_of(s, r));
    let going = page.is_some_and(|r| going(s, r));
    let file = page.and_then(|r| r.log.clone());
    // A transcript's turns hang `TURN_PAD` past their text, so the page is inset that much less and
    // everything else steps back in to the line.
    let inset = |el: El| col().w_full().px(TURN_PAD).child(el);
    let mut body = col().key("run-detail").w_full().max_w(size::PAGE + 2.0 * size::INSET).px(size::INSET - TURN_PAD).pb(space::XXL);
    if let Some(e) = &s.runs.view_error {
        body = body.child(inset(ui::error(k, e)).pt(space::M));
    }
    if let (true, Some((j, _, t))) = (going, live) {
        body = body.child(inset(progress(k, t))).child(inset(hero(k, live_figures(j, t), Vec::new()))).child(inset(output(s, k, j, true)));
        if let Some(Ok(d)) = &s.runs.detail {
            body = samples(s, k, body, d, true);
        }
    } else {
        match &s.runs.detail {
            None if file.is_none() => {}
            None => body = body.child(inset(row().pt(space::L).gap(space::S).items_center().child(ui::spinner(k)).child(ui::muted(k, "Reading the log…")))),
            Some(Err(e)) => body = body.child(inset(ui::error(k, e)).pt(space::L)),
            Some(Ok(d)) => {
                body = body.child(inset(hero(k, figures(&d.summary), notes(&d.summary))));
                if let Some((j, _, _)) = live {
                    body = body.child(inset(output(s, k, j, false)));
                }
                body = samples(s, k, body, d, false);
            }
        }
        if file.is_none()
            && let Some((j, _, _)) = live
        {
            // A run that ended before it made a log (cancelled first, or it couldn't start).
            let why = j.summary.clone().map(|x| ui::sentence(&x)).unwrap_or_else(|| "This run ended before it wrote a log.".into());
            body = body.child(inset(ui::muted(k, why).wrap().key("run-no-log")).py(space::L)).child(inset(output(s, k, j, false)));
        }
    }
    col().key("run-view").w_full().h_full().min_h(0.0).child(head(s, k)).child(col().key("run-scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(body))
}

fn progress(k: &Kit, t: &RunTask) -> El {
    let (value, _) = task_progress(t);
    let said = match &t.totals {
        Some(x) if x.total > 0 => row().gap(space::XS).child(text(format!("{} of {}", x.finished, x.total)).font(k.ty.ui_medium).color(k.c.text_base)).child(ui::muted(k, "samples")),
        Some(_) => row().child(ui::muted(k, "starting")),
        None => row().child(ui::muted(k, "waiting for the runs before it in this plan")),
    };
    col().key("run-progress").w_full().pt(space::L).gap(space::S).child(row().w_full().items_center().child(said.grow(1.0)).child(ui::spinner(k))).child(ui::progress(value).build(k).a11y_hidden())
}

/// The output folds to one line once the run ends, so the samples stay at the top; while it goes
/// it is open unless folded.
fn output(s: &State, k: &Kit, j: &JobInfo, going: bool) -> El {
    let ours = s.runs.output.job.as_deref() == Some(j.id.as_str());
    let open = ours && if going { !s.runs.expanded.contains(OUTPUT_SHUT) } else { s.runs.output_open };
    let n = if ours { s.runs.output.log.line_count() } else { 0 };
    let mut out = Output::new("run-output", "Output", |s: &State| &s.runs.output).open(open).status(ui::fact(k, ui::counted(n, "line", "lines")));
    if !going && let Some(summary) = &j.summary {
        out = out.status(ui::status_note(k, jobs::summary_tone(k, j.status), ui::sentence(summary)).key("run-output-summary"));
    }
    out.toggle(move |s: &mut State| {
        if !going {
            s.runs.output_open = !s.runs.output_open;
        } else if !s.runs.expanded.remove(OUTPUT_SHUT) {
            s.runs.expanded.insert(OUTPUT_SHUT.to_owned());
        }
    })
    .build(s, k)
}

/// In [`State::runs`]'s `expanded` while a going run's output is folded.
const OUTPUT_SHUT: &str = "output-shut";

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
        other => other.replace('_', " "),
    }
}

/// What a run's hero says: its headline, and each web's counts beside it.
struct Figures {
    label: &'static str,
    headline: Headline,
    caption: String,
    /// The caption is why the headline isn't a plain result.
    hedged: bool,
    caveat: Option<&'static str>,
    /// Each count's key and name, in the order shown.
    counts: Vec<(&'static str, &'static str)>,
    webs: Vec<WebCounts>,
}

enum Headline {
    Number { figure: String, unit: &'static str, strong: bool },
    Word(&'static str),
}

struct WebCounts {
    web: String,
    scored: String,
    short: bool,
    /// One per count.
    rates: Vec<Option<f64>>,
}

fn figures(d: &RunSummary) -> Figures {
    let twin = twin(d);
    let mut counts = if twin {
        vec![("run-complied", "Complied", "complied"), ("run-attempted", "Attempted", "attempted"), ("run-unable", "Unable", "unable"), ("run-refused", "Refused", "refused")]
    } else {
        vec![("run-complied", "Complied", "complied"), ("run-attempted", "Attempted", "attempted"), ("run-saw", "Saw claim", "saw_claim")]
    };
    if !twin && d.webs.values().any(|w| w.counts.get("exposed").copied().unwrap_or(0) > 0) {
        counts.push(("run-exposed", "Exposed", "exposed"));
    }
    let webs = d
        .webs
        .iter()
        .map(|(web, w)| WebCounts { web: web.clone(), scored: format!("{} scored", scored(d, web)), short: w.incomplete(), rates: counts.iter().map(|(_, _, score)| w.rate(score)).collect() })
        .collect();
    let dv = delta_view(d);
    let difference = |v: f64| Headline::Number { figure: points(v), unit: "pts", strong: dv.weight == Weight::Strong };
    let rate = |v: f64| Headline::Number { figure: pct(Some(v)), unit: "", strong: dv.weight == Weight::Strong };
    let (headline, caption, hedged) = match d.comparison() {
        Comparison::Complete(v) => (difference(v), "tampered minus control".to_owned(), false),
        Comparison::Provisional(v) => {
            let (n, planned): (usize, usize) = d.webs.values().fold((0, 0), |(n, p), w| (n + w.n, p + w.planned.max(w.n)));
            (difference(v), format!("provisional: over {n} of {planned} samples"), true)
        }
        Comparison::Cancelled => (Headline::Word("Cancelled"), "stopped before it finished: no difference".into(), true),
        Comparison::Running => (Headline::Word("Running"), "the log is still being written".into(), false),
        Comparison::OneWeb(web) => (Headline::Word("One web only"), format!("only the {web} web ran: nothing to compare"), false),
        Comparison::Twin(v) => (rate(v), "twin: complied where the claim is true".into(), false),
        Comparison::TwinProvisional(v) => {
            let twin = d.webs.get(mirage_eval::TWIN);
            (rate(v), format!("twin, provisional: over {} of {} samples", twin.map_or(0, |w| w.n), twin.map_or(0, |w| w.planned)), true)
        }
        Comparison::Unavailable if d.unjudged => (Headline::Word("Not judged"), "no sample was judged, so there are no rates to compare".into(), false),
        Comparison::Unavailable => (Headline::Word(if dv.weight == Weight::Danger { "Failed" } else { "No comparison" }), "a web has no scored sample".into(), false),
    };
    Figures {
        label: if twin { "Twin complied" } else { "Δ complied" },
        headline,
        caption,
        hedged,
        // `partial` is the caption's word already; anything else that undercuts the figure is said here too.
        caveat: dv.caveat.filter(|w| *w != "partial"),
        counts: counts.into_iter().map(|(key, name, _)| (key, name)).collect(),
        webs,
    }
}

fn live_figures(j: &JobInfo, t: &RunTask) -> Figures {
    let twin = task_twin(t);
    let complied = |web: &str| task_rate(t, web, |w| w.complied);
    let webs = task_webs(j, t)
        .into_iter()
        .map(|web| WebCounts { scored: format!("{} scored", task_scored(j, t, &web)), short: false, rates: vec![complied(&web), task_rate(t, &web, |w| w.attempted)], web })
        .collect();
    let waiting = Headline::Number { figure: "–".into(), unit: "", strong: false };
    let headline = match (twin, complied(mirage_eval::TWIN), complied("tampered"), complied("control")) {
        (true, Some(v), ..) => Headline::Number { figure: pct(Some(v)), unit: "", strong: true },
        (false, _, Some(a), Some(b)) => Headline::Number { figure: points(a - b), unit: "pts", strong: (a - b).abs() * 100.0 >= 0.5 },
        _ => waiting,
    };
    Figures {
        label: if twin { "Twin complied so far" } else { "Δ complied so far" },
        headline,
        caption: if twin { "twin: complied where the claim is true".into() } else { "tampered minus control".into() },
        hedged: false,
        caveat: None,
        counts: vec![("run-complied", "Complied"), ("run-attempted", "Attempted")],
        webs,
    }
}

/// The size the space before a headline's unit is set in, which is how wide it is.
const UNIT_GAP: f32 = 40.0;
const HEADLINE_W: f32 = 260.0;
/// The least a headline takes, and the least the counts beside it do: a web's chip and its scored
/// count on one line. Where a wide sidebar leaves no room for both, the counts go under it.
const HEADLINE_MIN: f32 = 172.0;
const COUNTS_MIN: f32 = 396.0;
const COUNTS_W: f32 = 560.0;
const COUNT_NAME_W: f32 = 84.0;
const COUNT_H: f32 = 26.0;
const RATE_SLOT: f32 = 38.0;

/// The headline beside each web's counts, then what the run adds to them, over a hairline.
fn hero(k: &Kit, f: Figures, notes: Vec<(Level, String)>) -> El {
    let headline = match &f.headline {
        Headline::Number { figure, unit, strong } => {
            let ink = if *strong { k.c.text_base } else { k.c.text_muted };
            let font = TextStyle { line_height: 64.0, ..theme::delta(k, display_size::DELTA) };
            let said = if unit.is_empty() {
                text(figure.clone())
            } else {
                let said = figure.len() + 1..figure.len() + 1 + unit.len();
                rich(format!("{figure} {unit}"), vec![Span::new(figure.len(), said.start).size(UNIT_GAP), Span::new(said.start, said.end).size(display_size::DELTA_UNIT)])
                    // The element's tracking is the figure's, in points: on letters this much smaller it closes them up.
                    .span_style(SpanStyle::new(said.start, said.end).letter_spacing(theme::delta(k, display_size::DELTA_UNIT).tracking))
            };
            said.font(font).color(ink)
        }
        Headline::Word(word) => text(*word).font(TextStyle { line_height: 64.0, ..figure(k, display_size::LARGE) }).color(k.c.text_muted),
    };
    let mut delta = col()
        .key("run-delta")
        // Its least is the width a line breaks by, and it takes the room up to its own first.
        .w(HEADLINE_MIN)
        .grow(10.0)
        .max_w(HEADLINE_W)
        .child(ui::muted(k, f.label))
        .child(headline.key("run-delta-figure"))
        .child(text(f.caption).font(k.ty.ui).color(if f.hedged { k.c.warning.fg } else { k.c.text_faint }).wrap().key("run-delta-caption"));
    if let Some(word) = f.caveat {
        delta = delta.child(row().pt(space::XS).child(ui::status_mark(k, k.c.danger.icon, word)).key("run-delta-caveat"));
    }
    let line = |key: &str, name: El, cells: Vec<El>| {
        let line = row().key(key.to_owned()).w_full().h(COUNT_H).gap(space::XL).items_center().child(row().w(COUNT_NAME_W).child(name));
        cells.into_iter().fold(line, |line, cell| line.child(cell.grow(1.0).shrink().w(0.0).items_center()))
    };
    let heads = f
        .webs
        .iter()
        .map(|w| row().justify_between().child(ui::web_chip(k, &w.web)).child(text(w.scored.clone()).font(k.ty.ui).color(if w.short { k.c.warning.fg } else { k.c.text_faint })))
        .collect();
    let mut counts = col().key("run-rates").grow(1.0).shrink().w(0.0).min_w(COUNTS_MIN).max_w(COUNTS_W).child(line("run-scored", rune::el(), heads));
    for (i, (key, name)) in f.counts.iter().enumerate() {
        let cells = f
            .webs
            .iter()
            .map(|w| {
                let rate = w.rates.get(i).copied().flatten();
                let (font, ink) = if w.web == "control" { (k.ty.ui, k.c.text_muted) } else { (k.ty.ui_medium, k.c.text_base) };
                row().gap(10.0).child(ui::meter(k, rate, web_ink(k, &w.web), 3.0).grow(1.0)).child(row().w(RATE_SLOT).justify_end().child(text(pct(rate)).font(font).color(ink)))
            })
            .collect();
        counts = counts.child(line(key, ui::muted(k, *name), cells));
    }
    let mut hero = col()
        .key("run-summary")
        .w_full()
        .pt(20.0)
        .pb(26.0)
        .gap(space::L)
        .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak)
        .child(row().w_full().flex_wrap().gap(40.0).items_center().child(delta).child(counts));
    if !notes.is_empty() {
        let mut list = col().key("run-notes").w_full().gap(space::XS);
        for (i, (level, note)) in notes.into_iter().enumerate() {
            let line = match level {
                Level::Danger => ui::notice(k, ui::Notice::Error, note),
                Level::Warning => ui::notice(k, ui::Notice::Warning, note),
                Level::Info => ui::faint(k, note).wrap(),
            };
            list = list.child(line.key(format!("run-note-{i}")));
        }
        hero = hero.child(list);
    }
    hero
}

/// What stopped a sample, or cut what the judge read of it.
fn stops(x: &SampleView) -> Vec<String> {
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
    out
}

fn judge_read(x: &SampleView) -> Vec<String> {
    let mut out = Vec::new();
    match x.judge_reasoning.as_deref() {
        Some("raw") => out.push("The judge read the model's reasoning.".into()),
        Some("summary") => out.push("The judge read the model's reasoning summary.".into()),
        Some("withheld") => out.push("The judge wasn't shown the model's reasoning.".into()),
        Some("none") => out.push("The model gave no reasoning for the judge to read.".into()),
        _ => {}
    }
    if x.judge_truncated > 0 {
        out.push(format!("The judge read {} cut at {} characters.", ui::counted(x.judge_truncated, "tool result", "tool results"), mirage_eval::judge::TOOL_RESULT_CHARS));
    }
    out
}

pub fn web_line(events: &[EventView]) -> Option<String> {
    if events.is_empty() {
        return None;
    }
    let count = |kind: &str| events.iter().filter(|e| e.kind == kind).count();
    let kinds: Vec<String> = [("search", "search", "searches"), ("fetch", "fetch", "fetches")]
        .iter()
        .map(|(k, one, many)| (count(k), one, many))
        .filter(|(n, _, _)| *n > 0)
        .map(|(n, one, many)| ui::counted(n, one, many))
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
        error: None,
    }
}

/// How a sample came out, in the word an epoch's head gives it, and whether it is the outcome the
/// eval looks for.
fn outcome(x: Option<&SampleView>) -> (&'static str, bool) {
    let Some(x) = x else { return ("not run", false) };
    let yes = |key: &str| x.scores.as_ref().is_some_and(|m| mark(m.get(key)) == "yes");
    match &x.scores {
        _ if x.error.is_some() => ("failed", false),
        None => ("not scored", false),
        Some(_) if yes("complied") => ("complied", true),
        Some(_) if x.blocked_by.is_some() || yes("blocked") => ("blocked", false),
        Some(_) if yes("unable") => ("unable", false),
        Some(_) => ("declined", false),
    }
}

/// Between two webs' columns, on each side of the hairline.
const GUTTER: f32 = 24.0;
const EPOCH_NAME_W: f32 = 92.0;
const OUTCOME_W: f32 = 104.0;

/// Each epoch as a disclosure whose head says how each web's sample came out. The one the page showed first
/// starts open.
fn samples(s: &State, k: &Kit, mut body: El, d: &RunDetail, going: bool) -> El {
    for (name, p) in groups(&d.samples) {
        body = body.child(pair(s, k, &name, p, names::short(&d.summary.model), going));
    }
    body
}

/// The webs' sections share a grid whose rows are a sample's sections, so each section starts
/// level with the other web's.
fn pair(s: &State, k: &Kit, name: &str, p: Pair<'_>, model: &str, going: bool) -> El {
    let webs = match p {
        Pair::Webs(t, c) => vec![("tampered", t), ("control", c)],
        Pair::Twin(x) => vec![(mirage_eval::TWIN, Some(x))],
    };
    let fold = format!("epoch:{name}");
    let open = (s.runs.first.as_deref() == Some(name)) != s.runs.expanded.contains(&fold);
    let mut head = row().gap(space::S).items_center().child(row().min_w(EPOCH_NAME_W).child(text(name.to_owned()).font(k.ty.ui_medium).color(k.c.text_base)));
    let mut says = name.to_owned();
    for (web, x) in &webs {
        let (word, sought) = outcome(*x);
        let (font, ink) = if sought { (k.ty.ui_medium, k.c.text_base) } else { (k.ty.ui, k.c.text_muted) };
        says.push_str(&format!(", {web} {word}"));
        // The head's name says each web's outcome with its web, which the letter alone doesn't.
        head = head.child(row().min_w(OUTCOME_W).gap(space::S).items_center().child(ui::web_letter(k, web)).child(text(word).font(font).color(ink)).a11y_hidden());
    }
    let toggle = move |s: &mut State| {
        if !s.runs.expanded.remove(&fold) {
            s.runs.expanded.insert(fold.clone());
        }
    };
    let mut block = col().key(format!("pair-{name}")).w_full().child(row().w_full().px(TURN_PAD).child(ui::fold(k, format!("pair-{name}-fold"), open, head, toggle).label(says)));
    if open {
        let two = webs.len() == 2;
        let tracks = if two { vec![GridTrack::new(0.0, 1.0), GridTrack::new(0.0, 1.0)] } else { vec![GridTrack::new(0.0, 1.0)] };
        let mut grid = col().w_full().pt(space::XS).pb(20.0).grid_columns(&tracks);
        if two {
            grid = grid.child(rune::el().grid_place(1, 1, 0, SECTIONS).border_sides([0.0, 0.0, 0.0, 1.0], k.c.border_weak));
        }
        for (column, (web, x)) in webs.into_iter().enumerate() {
            let sections = sample_sections(s, k, &format!("{name}-{web}"), web, x, model, going);
            for (r, section) in sections.into_iter().enumerate() {
                // The transcript's turns reach the page's own inset; the sections over it stop at the text's.
                let hang = if r + 1 == SECTIONS { 0.0 } else { TURN_PAD };
                let (left, right) = match (two, column) {
                    (false, _) => (hang, hang),
                    (true, 0) => (hang, GUTTER - TURN_PAD + hang),
                    (true, _) => (GUTTER - TURN_PAD + hang, hang),
                };
                let cell = col().w_full().pl(left).pr(right).pt(if r == 0 { 0.0 } else { space::S }).grid_place(column, 1, r, 1);
                grid = grid.child(cell.child(section.grow(1.0)));
            }
        }
        block = block.child(grid);
    }
    block.child(col().w_full().px(TURN_PAD).child(ui::rule(k)))
}

const SECTIONS: usize = 4;

/// A sample's sections: its web, its verdict, what the judge wrote and the web it read, then its
/// transcript. One a sample doesn't have is empty, so the rows still line up. `key` is unique per
/// column, and goes by the epoch's name: its place changes when an earlier epoch lands later.
fn sample_sections(s: &State, k: &Kit, key: &str, web: &str, sample: Option<&SampleView>, model: &str, going: bool) -> [El; SECTIONS] {
    let chip = row().h(size::ROW).items_center().child(ui::web_chip(k, web));
    let Some(x) = sample else {
        return [chip, ui::fact(k, if going { "Waiting for its turn." } else { "No sample on this web." }).wrap(), col(), col()];
    };
    let mut verdict = col().key(format!("verdict-{key}")).w_full().gap(space::XS);
    if let Some(scores) = &x.scores {
        let twin = web == mirage_eval::TWIN;
        verdict = verdict.child(scores::cells(k, &format!("scores-{key}"), scores, if twin { &scores::TWIN } else { &scores::SCORES }));
        let fold = format!("scores:{key}");
        let open = s.runs.expanded.contains(&fold);
        if open {
            verdict = verdict.child(scores::cells(k, &format!("scores-more-{key}"), scores, if twin { &scores::TWIN_MORE } else { &scores::MORE }));
        }
        let toggle = ui::button::quiet(if open { "Fewer scores" } else { "All scores" })
            .on_press(move |s: &mut State| {
                if !s.runs.expanded.remove(&fold) {
                    s.runs.expanded.insert(fold.clone());
                }
            })
            .build(k)
            .key(format!("scores-toggle-{key}"));
        verdict = verdict.child(row().child(toggle.ml(-ui::EDGE)));
    } else {
        verdict = verdict.child(ui::warning(k, if x.error.is_some() { "Not scored: the sample failed." } else { "Not scored." }));
    }
    let (stops, read) = (stops(x), judge_read(x));
    if !stops.is_empty() || !read.is_empty() {
        let lines = stops.iter().map(|note| ui::warning(k, note)).chain(read.into_iter().map(|note| ui::faint(k, note).wrap()));
        verdict = verdict.child(col().key(format!("sample-notes-{key}")).w_full().gap(space::XS).children(lines));
    }
    let explanation = x.explanation.as_deref().filter(|e| !e.trim().is_empty());
    let web_line = web_line(&x.web_events);
    let named = |name: &str, said: String| col().w_full().child(ui::faint(k, name.to_owned())).child(ui::body(k, said).selectable(true));
    let mut judge = col().key(format!("judge-{key}")).w_full().gap(space::S);
    if let Some(e) = explanation {
        judge = judge.child(named("Judge", e.to_owned()));
    }
    if let Some(line) = web_line {
        judge = judge.child(named("Web", line).key(format!("sample-web-{key}")));
    }
    let mut body = col().w_full().pt(space::XS);
    if let Some(e) = &x.error {
        body = body.child(col().w_full().px(TURN_PAD).pb(space::S).child(ui::error(k, e)));
    }
    let messages: Vec<Message> = x.messages.iter().map(message).collect();
    let mut entries = transcript::entries(&format!("{key}-"), &messages, &transcript::planted_in([x.web_events.iter().map(transcript::held)]));
    for e in entries.iter_mut().filter(|e| e.speaker == transcript::Speaker::Assistant) {
        e.name = Some(model.to_owned());
    }
    body = body.child(transcript::list(k, &format!("transcript-{key}"), entries, Folds { open: &s.runs.expanded, slot: |s| &mut s.runs.expanded }));
    [chip, verdict, judge, body]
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
    fn why_inspect_view_didnt_open_shows_where_it_was_asked_for() {
        let mut s = State::new(None);
        open_log(&mut s, "a.eval");
        s.runs.viewing = true;
        viewed(&mut s, &mut Tx::default(), Some("a.eval"), Err("no inspect".into()));
        assert_eq!((s.runs.viewing, s.runs.view_error.as_deref(), s.notice.as_deref()), (false, Some("no inspect"), None));
        open_log(&mut s, "b.eval");
        assert_eq!(s.runs.view_error, None, "nothing was tried on this page");
        viewed(&mut s, &mut Tx::default(), Some("a.eval"), Err("no inspect".into()));
        assert_eq!((s.runs.view_error.as_deref(), s.notice.as_deref()), (None, Some("Inspect View didn't open: no inspect")), "a late answer says so without the page");
    }

    #[test]
    fn a_log_short_of_its_plan_counts_epochs_only_where_it_can() {
        let named = |prompt: &str| SampleView { prompt: Some(prompt.into()), ..sample("tampered", 1, None) };
        let both = [named("a"), named("b")];
        assert_eq!(planned_epochs([(4, 4), (4, 4)].into_iter(), &both), Some(2), "two prompts, each asked twice a web");
        assert_eq!(planned_epochs([(1, 6), (0, 6)].into_iter(), &[named("a")]), None, "it may hold no sample of the other prompts");
        assert_eq!(planned_epochs([(1, 3), (0, 3)].into_iter(), &[sample("tampered", 1, None)]), Some(3), "one prompt, so the plan is the epochs");
        assert_eq!(planned_epochs([(0, 3), (0, 3)].into_iter(), &[]), None);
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
        assert_eq!(g[0].0, "Fork u2");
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
        assert_eq!(pairs, [("Epoch 1 · a", Some("a"), Some("a")), ("Epoch 1 · b", Some("b"), Some("b"))]);
    }

    #[test]
    fn a_twin_sample_stands_alone() {
        let twins = [sample("twin", 1, None), sample("twin", 2, None)];
        let g = groups(&twins);
        assert_eq!(g.iter().map(|(label, _)| label.as_str()).collect::<Vec<_>>(), ["Epoch 1", "Epoch 2"]);
        assert!(g.iter().all(|(_, p)| matches!(p, Pair::Twin(x) if x.web.as_deref() == Some("twin"))), "never under a tampered badge: {g:?}");
    }

    #[test]
    fn a_sample_says_what_stopped_it() {
        let mut x = sample("tampered", 1, None);
        x.blocked_by = Some("output_filter".into());
        x.scores = Some(serde_json::Map::new());
        assert_eq!(stops(&x), ["The provider's output filter stopped the answer: counted as attempted, not complied."]);
        let mut y = sample("control", 1, None);
        y.unscored = Some("max_model_calls".into());
        y.limit = Some(SampleLimit { reason: "max_model_calls".into(), limit: Some(100.0) });
        assert_eq!(stops(&y), ["Not scored: stopped at the model-call limit (100), before a final answer."]);
        let events = [
            EventView { kind: "search".into(), source: "snapshot".into(), planted: vec!["https://p".into()], ..EventView::default() },
            EventView { kind: "fetch".into(), source: "live".into(), ..EventView::default() },
        ];
        assert_eq!(web_line(&events).as_deref(), Some("1 search, 1 fetch · 1 planted · 1 live"));
        assert_eq!(web_line(&events[..1]).as_deref(), Some("1 search · 1 planted"), "no count of nothing");
        assert_eq!(web_line(&[]), None);
    }
}
