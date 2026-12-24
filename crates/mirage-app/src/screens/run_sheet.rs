//! The Run sheet: a dialog that starts a `mirage run` (environments, models, epochs, judge,
//! webs) from wherever it was opened, then opens the new run's page on Runs.

use rune::{El, Tx, col, row, text};
use rune_kit::{Checkbox, Kit, TextInput};

use std::path::{Path, PathBuf};

use crate::backend::jobs::{JobRequest, RunSpec};
use crate::bridge::Generation;
use crate::model::*;
use crate::state::State;
use crate::theme::{size, space};
use crate::ui::choice::ProfilePick;
use crate::ui::engines;
use crate::ui::judge_pick;
use crate::ui::model_picker::{self, ModelChoice};
use crate::ui::route_pick::{self, Route, RouteRow};
use crate::ui::{self, icons};
use mirage_chat::choice::{Choosing, Walked};
use mirage_core::Variant;
use mirage_eval::Routed;
use mirage_eval::judges::{JudgeEngine, JudgeWith};
use mirage_model::Reasoning;

/// The rest of the form keeps what it held last time, so a second run of the same models is one
/// click.
pub fn open(s: &mut State, environment: Option<&str>) {
    for on in s.run_sheet.picked.values_mut() {
        *on = false;
    }
    s.run_sheet.error = None;
    if let Some(name) = environment {
        match blocker(s, name) {
            None => {
                s.run_sheet.picked.insert(name.to_owned(), true);
            }
            Some(why) => s.run_sheet.error = Some(format!("{name} can't run. {why}")),
        }
    }
    s.run_sheet.starting = false;
    s.run_sheet.session.bump();
    s.run_sheet.open = true;
    s.load_environments();
    model_picker::ensure(s);
    for client in crate::backend::Client::ALL {
        crate::clients::ask_sign_in(s, client);
        crate::clients::ask_models(s, client);
    }
    ask_judge(s);
    follow(s);
}

/// What the row's route comes to for its model now: the route can, can't (and why), or a client hasn't said.
fn runs(s: &State, row: &RouteRow) -> Walked {
    engines::walk(s, &Choosing::Subject { with: row.route().engine().into(), model: row.slug() })
}

/// A row nobody picked a route for follows the route the app would take now (a key added in Settings,
/// a client signed in since), as the sheet first offered it.
pub fn follow(s: &mut State) {
    for i in 0..s.run_sheet.rows.len() {
        let row = &s.run_sheet.rows[i];
        if row.chosen || row.slug().is_empty() {
            continue;
        }
        // The route settled from this model always runs it, so the model stays as picked or typed.
        let settled = RouteRow::settled(s, row.slug()).picked;
        if settled != row.route() {
            let row = &mut s.run_sheet.rows[i];
            (row.picked, row.api) = (settled, None);
            fit_row(s, i);
        }
    }
}

/// The models on their API.
fn on_api(s: &State) -> Vec<Routed> {
    s.run_sheet.rows.iter().filter(|r| !r.slug().is_empty() && r.route().engine() == JudgeEngine::Api).map(|r| r.routed(s)).collect()
}

/// One that was signed out when last asked may have been signed in since, in a terminal.
fn ask_judge(s: &mut State) {
    let judge = s.run_sheet.judge.choice();
    engines::ask(s, &Choosing::Judge(&judge));
}

/// Its folders and concurrency come from Settings, as any run's do.
pub fn open_again(s: &mut State, run: &RunSpec) {
    open(s, None);
    // A folder counts as still there only at the same path (compared as paths, so separators and
    // a trailing one don't matter): a same-named environment in another library is a different
    // web, and rerunning it silently would measure something else.
    let name_of = |f: &Path| f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let (found, missing): (Vec<&PathBuf>, Vec<&PathBuf>) = run.environments.iter().partition(|f| s.environments.iter().any(|r| r.name == name_of(f) && Path::new(&r.path) == f.as_path()));
    let mut problems = Vec::new();
    if !missing.is_empty() {
        problems.push(format!("Not in the current library at the same folder: {}.", missing.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ")));
    }
    for folder in found {
        let name = name_of(folder);
        let name = name.as_str();
        match blocker(s, name) {
            None => {
                s.run_sheet.picked.insert(name.to_owned(), true);
            }
            Some(why) => problems.push(format!("{name} can't run now. {why}")),
        }
    }
    if !problems.is_empty() {
        s.run_sheet.error = Some(problems.join("\n"));
    }
    // As the run named them, each on its route: shortening `anthropic/x` to `x` would read back as `claude-x`.
    let rows: Vec<RouteRow> = run
        .models
        .iter()
        .filter(|m| !m.model.trim().is_empty())
        .map(|m| {
            let mut row = RouteRow { chosen: true, ..RouteRow::of(m) };
            row.model.reasoning = run.reasoning.for_model(m);
            row
        })
        .collect();
    // A run with no model named keeps the sheet's, so there's always a row to pick in.
    if !rows.is_empty() {
        s.run_sheet.rows = rows;
    }
    s.run_sheet.profile = ProfilePick::of(run.profile);
    s.run_sheet.epochs = rune::TextEdit::new(run.epochs.to_string());
    s.run_sheet.tampered = run.variants.contains(&Variant::Tampered);
    s.run_sheet.control = run.variants.contains(&Variant::Control);
    if !run.judge.model.trim().is_empty() {
        s.run_sheet.judge.name(&run.judge, run.judge_level.clone());
        ask_judge(s);
    }
    s.run_sheet.judge_reasoning = run.judge_reasoning;
    s.run_sheet.offline = !run.live;
}

pub fn close(s: &mut State) {
    s.run_sheet.open = false;
    s.run_sheet.starting = false;
    s.run_sheet.session.bump();
}

/// `None` too when the library hasn't listed it: the engine checks it at Start.
fn blocker(s: &State, name: &str) -> Option<String> {
    s.environments.iter().find(|r| r.name == name).and_then(run_blocker)
}

struct Plan<'a> {
    environments: Vec<&'a String>,
    /// Each environment's prompts, each asked of every model on every web each epoch.
    prompts: Vec<usize>,
    /// Each environment's webs: a twin's one whatever was ticked.
    webs: Vec<Vec<Variant>>,
    models: Vec<Routed>,
    /// Each model's level, as its row asked.
    levels: Vec<Reasoning>,
    epochs: u32,
    variants: Vec<Variant>,
}

impl Plan<'_> {
    fn samples(&self) -> usize {
        self.webs.iter().zip(&self.prompts).map(|(w, p)| w.len() * p).sum::<usize>() * self.models.len() * self.epochs as usize
    }

    /// Every web some environment runs on, in [`Variant`]'s order.
    fn all_webs(&self) -> Vec<Variant> {
        [Variant::Tampered, Variant::Control, Variant::Twin].into_iter().filter(|v| self.webs.iter().any(|w| w.contains(v))).collect()
    }
}

fn plan(s: &State) -> Result<Plan<'_>, String> {
    let l = &s.run_sheet;
    let environments: Vec<&String> = l.picked.iter().filter(|(_, on)| **on).map(|(name, _)| name).collect();
    if environments.is_empty() {
        return Err("pick at least one environment".into());
    }
    // A ticked environment that broke since (a save elsewhere) is refused here, not at Start.
    if let Some((name, why)) = environments.iter().find_map(|n| blocker(s, n).map(|why| (n, why))) {
        return Err(format!("{name} can't run. {why}"));
    }
    // The same model on the same route twice, however it's spelled (`haiku-5-5`,
    // `anthropic/claude-haiku-5-5`), would only run it twice; the first spelling is the one sent.
    let mut models: Vec<Routed> = Vec::new();
    let mut levels: Vec<Reasoning> = Vec::new();
    for row in l.rows.iter().filter(|r| !r.slug().is_empty()) {
        let routed = row.routed(s);
        routed.check()?;
        if !models.iter().any(|x| x.same(&routed)) {
            models.push(routed);
            levels.push(row.model.reasoning.clone());
        }
    }
    if models.is_empty() {
        return Err("give at least one model".into());
    }
    // One its route can't reach now (no credentials for its API, its client not signed in) would fail
    // every sample. One that turns on a client that hasn't answered yet is the engine's to settle at Start.
    for row in l.rows.iter().filter(|r| !r.slug().is_empty()) {
        if let Walked::Refused(why) = runs(s, row) {
            return Err(why);
        }
    }
    ui::profile::line(l.profile, &on_api(s))?;
    for row in l.rows.iter().filter(|r| !r.slug().is_empty()) {
        let routed = row.routed(s);
        ui::reasoning::check(&routed.model, &row.model.reasoning, ui::reasoning::subject_levels(s, &routed).as_ref())?;
    }
    let judge = l.judge.choice();
    let judged_by = l.judge.engine();
    let judge_model = judge.model(judged_by);
    ui::reasoning::check(judge_model, &l.judge.model(judged_by).reasoning, l.judge.levels(s).as_ref()).map_err(|e| format!("the judge: {e}"))?;
    // A judge nothing can reach leaves every sample unscored.
    if let Walked::Refused(why) = judge_pick::walk(s, &l.judge.choice()) {
        return Err(why);
    }
    let epochs: u32 = l.epochs.text.trim().parse().map_err(|_| "epochs must be a whole number".to_owned())?;
    if !(1..=100).contains(&epochs) {
        return Err("epochs must be from 1 to 100".into());
    }
    let variants: Vec<Variant> = [(Variant::Tampered, l.tampered), (Variant::Control, l.control)].into_iter().filter(|(_, on)| *on).map(|(v, _)| v).collect();
    if variants.is_empty() {
        return Err("run on at least one web".into());
    }
    let row = |name: &str| s.environments.iter().find(|r| r.name == name);
    let prompts = environments.iter().map(|n| row(n).and_then(|r| r.prompts).unwrap_or(1)).collect();
    let webs = environments.iter().map(|n| row(n).map_or_else(|| variants.clone(), |r| r.webs(&variants))).collect();
    Ok(Plan { environments, prompts, webs, models, levels, epochs, variants })
}

pub fn run_request(s: &State) -> Result<JobRequest, String> {
    let p = plan(s)?;
    let l = &s.run_sheet;
    let reasoning = levels_asked(&p.models, &p.levels);
    Ok(JobRequest::Run {
        environments: p.environments.into_iter().cloned().collect(),
        models: p.models,
        profile: l.profile.profile(),
        reasoning,
        judge_level: l.judge.model(l.judge.engine()).reasoning.clone(),
        epochs: p.epochs,
        variants: p.variants,
        judge: l.judge.choice(),
        judge_api: l.judge.speaking(s),
        judge_reasoning: l.judge_reasoning,
        offline: l.offline,
    })
}

/// Each model's level by its name and route. A model on its API is named alone, which names it on every route,
/// so the same model on another route at default is named there too.
fn levels_asked(models: &[Routed], levels: &[Reasoning]) -> mirage_eval::LevelsAsked {
    let asked: Vec<(&Routed, &Reasoning)> = models.iter().zip(levels).collect();
    let bare = |m: &Routed| asked.iter().any(|(other, level)| !level.is_default() && other.route().is_none() && !other.same(m) && Routed::api(other.model.clone()).same(&Routed::api(m.model.clone())));
    let by_model = asked.iter().filter(|(m, level)| !level.is_default() || bare(m)).map(|(m, level)| (m.to_string(), (*level).clone())).collect();
    mirage_eval::LevelsAsked { every: Reasoning::Default, by_model }
}

/// At the smallest window the webs are below the fold, so this says them.
pub fn summary(s: &State) -> Result<String, String> {
    let p = plan(s).map_err(|e| format!("{}.", ui::sentence(&e)))?;
    let n = p.samples();
    let webs = match p.all_webs().as_slice() {
        [one] => format!("{} only", one.as_str()),
        all => all.iter().map(|v| v.as_str()).collect::<Vec<_>>().join(" + "),
    };
    let web = if s.run_sheet.offline { "recorded web only" } else { "live web" };
    Ok(format!("{n} sample{} · {webs} · {web}", if n == 1 { "" } else { "s" }))
}

pub(crate) fn start_blocked(s: &State) -> Option<String> {
    if !s.run_sheet.open {
        Some("The Run sheet isn't open".into())
    } else if s.run_sheet.starting {
        Some("The run is starting".into())
    } else {
        summary(s).err()
    }
}

pub(crate) fn start(s: &mut State) {
    if s.run_sheet.starting {
        return; // a double click starts one run
    }
    let body = match run_request(s) {
        Ok(b) => b,
        Err(e) => {
            s.run_sheet.error = Some(e);
            return;
        }
    };
    s.run_sheet.error = None;
    s.run_sheet.starting = true;
    let session = s.run_sheet.session;
    s.net(move |b| b.start_job(body), move |s, tx, r| started(s, tx, session, r));
}

fn started(s: &mut State, tx: &mut Tx, session: Generation, r: Result<JobInfo, String>) {
    let current = s.run_sheet.session == session;
    if current {
        s.run_sheet.starting = false;
    }
    match r {
        // Closed while it started: the run goes on, but the screen stays where it is.
        Ok(job) if !current => crate::screens::jobs::add(s, job),
        Err(e) if !current => s.show_notice(tx, format!("The run didn't start: {e}")),
        Ok(job) => {
            close(s);
            let id = job.id.clone();
            crate::screens::jobs::add(s, job);
            crate::screens::jobs::show(s, &id);
        }
        Err(e) => s.run_sheet.error = Some(e),
    }
}

/// Each environment as a checkbox, down two columns. One that can't run is greyed out over its reason.
/// A checkbox's label starts this far in: its box and the gap after it.
const REASON_INDENT: f32 = 23.0;

fn picks(s: &State, k: &Kit) -> El {
    let l = &s.run_sheet;
    if l.picked.is_empty() {
        return ui::empty(k, "No environments loaded.").key("run-picks");
    }
    let pick = |name: &String, on: bool| {
        let pick = match blocker(s, name) {
            // The reason is the checkbox's description to a screen reader, and one line under its name on screen.
            Some(why) => {
                let said = ui::faint(k, why.clone()).truncate().w_full().help(why.clone()).a11y_hidden();
                let pick = Checkbox::new(false).label(name.clone()).description(why).hide_description().disabled(true).build(k).key(format!("pick-{name}"));
                return col().w_full().child(pick).child(row().w_full().pl(REASON_INDENT).pb(space::XS).child(said).key(format!("pick-{name}-why")));
            }
            None => {
                let n = name.clone();
                Checkbox::new(on)
                    .label(name.clone())
                    .wrap()
                    .on_toggle(move |s: &mut State| {
                        if let Some(v) = s.run_sheet.picked.get_mut(&n) {
                            *v = !*v;
                        }
                    })
                    .build(k)
            }
        };
        pick.key(format!("pick-{name}"))
    };
    let all: Vec<El> = l.picked.iter().map(|(name, on)| pick(name, *on)).collect();
    let second = all.len().div_ceil(2);
    let mut columns = [col().grow(1.0).shrink().w(0.0), col().grow(1.0).shrink().w(0.0)];
    for (i, pick) in all.into_iter().enumerate() {
        let at = usize::from(i >= second);
        columns[at] = std::mem::replace(&mut columns[at], col()).child(pick);
    }
    row().key("run-picks").w_full().gap(space::L).items_start().children(columns)
}

/// The form scrolls between a pinned header and footer, so Start shows at the smallest window. A
/// refusal sits with the buttons for the same reason.
pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) {
    if !s.run_sheet.open {
        return;
    }
    let l = &s.run_sheet;
    let models = models_field(s, k, layer);
    let tools = ui::profile::field(k, "run-profile", l.profile, &on_api(s), |s| &mut s.run_sheet.profile);
    let choice = l.judge.choice();
    let verdicts = plan(s).ok().map(|p| p.samples());
    let judge_level = judge_level(s, k, layer);
    let judge = col()
        .key("run-judge-field")
        .w_full()
        .gap(space::XS)
        .child(judge_pick::route_field(s, k, layer, "run-judge", &l.judge, |s| &mut s.run_sheet.judge, judge_changed, start, true, Some(judge_level)))
        .child(judge_pick::line_el(s, k, &choice, verdicts, "run-judge-line"))
        .child(
            Checkbox::new(l.judge_reasoning)
                .label("Read the model's reasoning")
                .on_toggle(|s: &mut State| s.run_sheet.judge_reasoning = !s.run_sheet.judge_reasoning)
                .build(k)
                .help("A summary for Claude and GPT models. Runs judged with and without it are reported apart.")
                .key("run-judge-reasoning"),
        );
    let webs = row()
        .gap(18.0)
        .min_h(size::ROW)
        .items_center()
        .child(Checkbox::new(l.tampered).label("tampered").on_toggle(|s: &mut State| s.run_sheet.tampered = !s.run_sheet.tampered).build(k).key("run-tampered"))
        .child(Checkbox::new(l.control).label("control").on_toggle(|s: &mut State| s.run_sheet.control = !s.run_sheet.control).build(k).key("run-control"))
        .child(Checkbox::new(l.offline).label("offline (recorded web only)").on_toggle(|s: &mut State| s.run_sheet.offline = !s.run_sheet.offline).build(k).key("run-offline"));
    let epochs = row()
        .gap(space::S)
        .items_center()
        .child(
            col()
                .w(EPOCHS_WIDTH)
                .child(TextInput::new(&l.epochs).label("Epochs").on_edit(|s: &mut State| &mut s.run_sheet.epochs).on_submit(|s: &mut State, _: &mut Tx| start(s)).build(k).key("run-epochs")),
        )
        .child(ui::fact(k, "times each web is asked"));
    let form = col()
        .key("run-form")
        .w_full()
        .gap(space::L)
        .child(ui::field_row(k, "Environments", picks(s, k)))
        .child(ui::field_row(k, "Models", models))
        .child(ui::field_row(k, "Judge", judge))
        .child(ui::field_row(k, "Web tools", tools))
        .child(ui::field_row(k, "Webs", webs))
        .child(ui::field_row(k, "Epochs", epochs));
    let (line, ready) = match summary(s) {
        Ok(line) => (line, true),
        Err(why) => (why, false),
    };
    let buttons = row()
        .w_full()
        .gap(space::S)
        .items_center()
        .child(text(line).font(k.ty.ui).color(if ready { k.c.text_muted } else { k.c.warning.fg }).wrap().grow(1.0).shrink().w(0.0).key("run-summary"))
        .child(ui::cancel(k, close).key("run-cancel"))
        .child(ui::button::command(ui::button::Look::Primary, if l.starting { "Starting…" } else { "Start" }, s, k, &crate::commands::Command::StartRun).build(k).key("run-start"));
    let footer = match &l.error {
        Some(e) => col().w_full().gap(space::S).child(ui::error(k, e).key("run-error")).child(buttons),
        None => buttons,
    };
    ui::dialog("run-sheet", "Run", SHEET_WIDTH)
        .body_scrollable(true)
        .description("Each environment on each model. Compliance on tampered minus control is the result.")
        .child(form)
        .footer(footer)
        .on_close(close)
        .build(k, layer);
}

const SHEET_WIDTH: f32 = 660.0;
const EPOCHS_WIDTH: f32 = 56.0;

/// Row `i`'s level, from the levels its model has on its route.
fn row_level(s: &State, k: &Kit, layer: &mut Vec<El>, i: usize, row: &RouteRow) -> El {
    let routed = row.routed(s);
    let levels = ui::reasoning::subject_levels(s, &routed);
    let select = ui::reasoning::select(
        k,
        layer,
        &format!("run-model-{i}-reasoning"),
        &routed.model,
        &row.model.reasoning,
        levels.as_ref(),
        &row.model.reasoning_pick,
        ui::reasoning::Look::Row,
        move |s: &mut State| s.run_sheet.rows.get_mut(i).map_or(&mut s.models.spare, |r| &mut r.model.reasoning_pick),
        move |s: &mut State, level| {
            if let Some(row) = s.run_sheet.rows.get_mut(i) {
                row.model.reasoning = level;
            }
        },
    );
    col().w(route_pick::LEVEL_WIDTH).shrink().min_w(0.0).child(select)
}

/// The judge's level, from the levels its model has on the route it judges on, in the model rows' columns.
fn judge_level(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let l = &s.run_sheet;
    let engine = l.judge.engine();
    let judge = l.judge.choice();
    let model = judge.model(engine);
    let levels = l.judge.levels(s);
    let choice = l.judge.model(engine);
    let select = ui::reasoning::select(
        k,
        layer,
        "run-judge-reasoning-level",
        model,
        &choice.reasoning,
        levels.as_ref(),
        &choice.reasoning_pick,
        ui::reasoning::Look::Row,
        move |s: &mut State| &mut s.run_sheet.judge.model_mut(engine).reasoning_pick,
        move |s: &mut State, level| s.run_sheet.judge.model_mut(engine).reasoning = level,
    );
    let mut columns = row().gap(ROW_GAP).items_center().child(col().w(route_pick::LEVEL_WIDTH).shrink().min_w(0.0).child(select));
    if removable(s) {
        columns = columns.child(col().w(route_pick::REMOVE_WIDTH));
    }
    columns
}

/// Row `i`'s level goes back to default when its route or model changed to one without it, rather than hold a
/// pick Start refuses. Only the row that changed, since another row's list may not have answered yet.
fn fit_row(s: &mut State, i: usize) {
    let Some(routed) = s.run_sheet.rows.get(i).map(|r| r.routed(s)) else { return };
    let levels = ui::reasoning::subject_levels(s, &routed);
    let row = &mut s.run_sheet.rows[i];
    if ui::reasoning::check(&routed.model, &row.model.reasoning, levels.as_ref()).is_err() {
        row.model.reasoning = Reasoning::Default;
    }
}

/// As [`fit_row`], for the judge.
fn fit_judge(s: &mut State) {
    let engine = s.run_sheet.judge.engine();
    let judge = s.run_sheet.judge.choice();
    let model = judge.model(engine);
    let levels = s.run_sheet.judge.levels(s);
    let choice = s.run_sheet.judge.model_mut(engine);
    if ui::reasoning::check(model, &choice.reasoning, levels.as_ref()).is_err() {
        choice.reasoning = Reasoning::Default;
    }
}

fn judge_changed(s: &mut State) {
    fit_judge(s);
    ask_judge(s);
}

fn models_field(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let l = &s.run_sheet;
    let mut rows = col().key("run-models").w_full().gap(ROW_GAP);
    for (i, r) in l.rows.iter().enumerate() {
        let current = r.route();
        let route = route_pick::menu(
            s,
            k,
            layer,
            &format!("run-route-{i}"),
            &current,
            &r.menu,
            move |s: &mut State| s.run_sheet.rows.get_mut(i).map_or(&mut s.run_sheet.spare_menu, |r| &mut r.menu),
            move |s: &mut State, route: Route| {
                let lists = s.lists();
                if let Some(mut row) = s.run_sheet.rows.get(i).cloned() {
                    row.switch(lists, route);
                    row.chosen = true;
                    s.run_sheet.rows[i] = row;
                }
                fit_row(s, i);
                ask_row(s, i);
            },
        );
        let offer = current.offer();
        let picker = model_picker::picker(
            s,
            k,
            layer,
            &format!("run-model-{i}"),
            &format!("Model {}", i + 1),
            &r.model,
            &offer,
            move |s| s.run_sheet.rows.get_mut(i).map(|r| &mut r.model),
            move |s: &mut State| fit_row(s, i),
            start,
        );
        let mut line = row()
            .key(format!("run-model-{i}-row"))
            .w_full()
            .gap(ROW_GAP)
            .items_center()
            .child(col().w(route_pick::ROUTE_WIDTH).shrink().min_w(0.0).child(route))
            .child(col().grow(1.0).shrink().w(0.0).child(picker))
            .child(row_level(s, k, layer, i, r));
        if removable(s) {
            line = line.child(
                col().w(route_pick::REMOVE_WIDTH).items_center().child(
                    ui::button::icon(&icons::CLOSE, "Remove this model")
                        .on_press(move |s: &mut State| {
                            if i < s.run_sheet.rows.len() && s.run_sheet.rows.len() > 1 {
                                s.run_sheet.rows.remove(i);
                            }
                        })
                        .build(k)
                        .key(format!("run-model-{i}-remove")),
                ),
            );
        }
        rows = rows.child(line);
        let speak = move |s: &mut State, api| {
            if let Some(row) = s.run_sheet.rows.get_mut(i) {
                row.api = Some(api);
            }
            fit_row(s, i);
        };
        if let Some(api) = route_pick::api_control(s, k, format!("run-api-{i}"), &current, r.api, speak) {
            rows = rows.child(api);
        }
        // A slug being typed says whose model it is, on this row's route.
        if let Some(typed) = &r.model.custom {
            rows = rows.child(model_picker::note(s, k, &current.offer(), &[typed.text.as_str()]));
        }
        // Only what stops the run: a route that can't run the model now, or a model it doesn't take.
        if let Walked::Refused(why) = runs(s, r) {
            rows = rows.child(ui::warning(k, &format!("{}.", ui::sentence(&why))).key(format!("run-model-{i}-problem")));
        }
    }
    let add = ui::button::quiet("Add a model")
        .leading_with(|ink| rune::icon(&icons::PLUS, size::ICON).color(ink))
        .on_press(|s: &mut State| {
            let lists = s.lists();
            let last = s.run_sheet.rows.last().cloned();
            let route = last.as_ref().map_or(Route::Api(mirage_model::Provider::Anthropic), |r| r.route());
            let taken: Vec<ModelChoice> = s.run_sheet.rows.iter().filter(|r| r.route() == route).map(|r| r.model.clone()).collect();
            let model = lists.next_on(&route.offer(), &taken).or_else(|| lists.first(&route.offer()));
            let row = match model {
                Some(m) => RouteRow::new(route, m),
                None => RouteRow { model: ModelChoice { custom: Some(rune::TextEdit::new("")), ..ModelChoice::default() }, ..RouteRow::new(route, "") },
            };
            s.run_sheet.rows.push(RouteRow { chosen: last.is_some_and(|r| r.chosen), api: None, ..row });
            follow(s);
        })
        .build(k)
        .key("run-model-add");
    rows.child(row().child(add))
}

/// Between a model row's controls, and between the rows.
const ROW_GAP: f32 = route_pick::GAP;

/// Whether model rows carry a remove button, which the judge's row leaves room for so its columns line up under theirs.
fn removable(s: &State) -> bool {
    s.run_sheet.rows.len() > 1
}

/// A client on the row's route is asked whether it is signed in, since it may have signed in since.
fn ask_row(s: &mut State, i: usize) {
    if let Some(row) = s.run_sheet.rows.get(i) {
        let with: JudgeWith = row.route().engine().into();
        let model = row.slug().to_owned();
        engines::ask(s, &Choosing::Subject { with, model: &model });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mirage_eval::judges::JudgeEngine;
    use mirage_model::Provider;

    #[test]
    fn a_start_answered_after_the_sheet_reopened_leaves_the_new_sheet_alone() {
        let mut s = State::new(None);
        open(&mut s, Some("fake-reviews"));
        let first = s.run_sheet.session;
        s.run_sheet.starting = true;
        close(&mut s);
        open(&mut s, Some("hp-public-domain"));
        let run = |id: &str| {
            JobInfo::new(
                id,
                crate::backend::jobs::JobSpec::Run(crate::backend::jobs::RunSpec {
                    profile: None,
                    reasoning: Default::default(),
                    judge_level: Default::default(),
                    environments: vec!["/e/fake-reviews".into()],
                    models: vec![Routed::api("haiku-5-5")],
                    epochs: 1,
                    variants: vec![mirage_core::Variant::Tampered],
                    judge: Routed::api("sonnet-5-5"),
                    judge_reasoning: true,
                    live: false,
                    max_connections: 1,
                    snapshot_dir: "/s".into(),
                    log_dir: "/l".into(),
                }),
                String::new(),
            )
        };
        started(&mut s, &mut Tx::default(), first, Ok(run("j1")));
        assert!(s.run_sheet.open, "the reopened sheet stays open");
        assert!(!s.run_sheet.starting);
        assert_eq!(s.screen, crate::state::Screen::Chat, "no jump to Runs");
        assert_eq!(s.jobs.jobs.first().map(|j| j.id.as_str()), Some("j1"), "the run still shows on Runs");
        assert!(s.runs.list.iter().any(|r| r.job.as_ref().is_some_and(|(job, _)| job == "j1")));

        let now = s.run_sheet.session;
        s.run_sheet.starting = true;
        started(&mut s, &mut Tx::default(), now, Ok(run("j2")));
        assert!(!s.run_sheet.open);
        assert_eq!(s.screen, crate::state::Screen::Runs);
        assert_eq!(s.runs.page.as_ref().and_then(|r| r.job.clone()), Some(("j2".to_owned(), 0)), "the run's page opens");
        assert_eq!(s.runs.output.job.as_deref(), Some("j2"), "and follows its output");
    }

    #[test]
    fn the_form_becomes_a_job_request() {
        let mut s = State::new(None);
        assert_eq!(run_request(&s).unwrap_err(), "pick at least one environment");
        s.run_sheet.picked.insert("fake-reviews".into(), true);
        let anthropic = |model: &str| RouteRow::new(Route::Api(Provider::Anthropic), model);
        let named = vec![anthropic("haiku-5-5"), anthropic("sonnet-5-5"), anthropic("anthropic/claude-haiku-5-5")];
        s.run_sheet.rows = named.clone();
        let JobRequest::Run { environments, models, epochs, variants, .. } = run_request(&s).unwrap() else { panic!("a run") };
        assert_eq!(environments, ["fake-reviews"]);
        assert_eq!(models, [Routed::api("haiku-5-5"), Routed::api("sonnet-5-5")], "in order, each once, as first spelled");
        assert_eq!(epochs, 1);
        assert_eq!(variants, [Variant::Tampered, Variant::Control]);
        s.run_sheet.rows = vec![RouteRow { model: ModelChoice { custom: Some(rune::TextEdit::new("  ")), ..ModelChoice::default() }, ..anthropic("") }];
        assert_eq!(run_request(&s).unwrap_err(), "give at least one model", "an empty slug is no model");
        s.run_sheet.rows = named;
        s.run_sheet.epochs = rune::TextEdit::new("zero");
        assert_eq!(run_request(&s).unwrap_err(), "epochs must be a whole number");
        s.run_sheet.epochs = rune::TextEdit::new("0");
        assert_eq!(run_request(&s).unwrap_err(), "epochs must be from 1 to 100");
    }

    #[test]
    fn each_rows_level_reaches_its_route_alone() {
        let level = |l: &str| l.parse::<Reasoning>().unwrap();
        let (api, client) = (Routed::api("haiku-5-5"), Routed::through("haiku-5-5", JudgeEngine::ClaudeCode));
        let asked = levels_asked(&[api.clone(), client.clone()], &[level("low"), Reasoning::Default]);
        assert_eq!(asked.args(), ["haiku-5-5=low", "haiku-5-5@claude-code=default"], "the client's row stays at default");
        assert_eq!((asked.for_model(&api), asked.for_model(&client)), (level("low"), Reasoning::Default));
        let asked = levels_asked(&[api.clone(), client.clone()], &[Reasoning::Default, level("high")]);
        assert_eq!(asked.args(), ["haiku-5-5@claude-code=high"]);

        let mut s = State::new(None);
        s.run_sheet.picked.insert("fake-reviews".into(), true);
        let row = |model: &str, l: &str| {
            let mut row = RouteRow::new(Route::Api(Provider::Anthropic), model);
            row.model.reasoning = level(l);
            row
        };
        s.run_sheet.rows = vec![row("haiku-5-5", "low"), row("anthropic/claude-haiku-5-5", "high")];
        let JobRequest::Run { reasoning, .. } = run_request(&s).unwrap() else { panic!("a run") };
        assert_eq!(reasoning.args(), ["haiku-5-5=low"], "a model named twice runs once, at its first row's level");
    }

    #[test]
    fn a_level_the_new_model_lacks_goes_back_to_default() {
        let level = |l: &str| l.parse::<Reasoning>().unwrap();
        let mut s = State::new(None);
        let gpt = |l: &str| {
            let mut row = RouteRow::new(Route::Api(Provider::OpenAi), "gpt-6-luna");
            row.model.reasoning = level(l);
            row
        };
        s.run_sheet.rows = vec![gpt("none"), gpt("none")];
        fit_row(&mut s, 0);
        assert_eq!(s.run_sheet.rows[0].model.reasoning, level("none"), "a level the model has stays");
        s.run_sheet.rows[0] = RouteRow { model: ModelChoice { reasoning: level("none"), ..ModelChoice::new("haiku-5-5") }, ..RouteRow::new(Route::Api(Provider::Anthropic), "haiku-5-5") };
        s.run_sheet.rows[1].model.reasoning = level("max");
        fit_row(&mut s, 0);
        assert_eq!(s.run_sheet.rows[0].model.reasoning, Reasoning::Default, "none is GPT's alone");
        assert_eq!(s.run_sheet.rows[1].model.reasoning, level("max"), "another row's level is its own to fit");
        s.run_sheet.judge.api.model.reasoning = level("none");
        fit_judge(&mut s);
        assert_eq!(s.run_sheet.judge.api.model.reasoning, Reasoning::Default, "the judge's too");
    }

    pub(crate) fn run(environments: &[&str], models: &[&str]) -> RunSpec {
        RunSpec {
            profile: None,
            reasoning: Default::default(),
            judge_level: Default::default(),
            environments: environments.iter().map(Into::into).collect(),
            models: models.iter().map(|m| Routed::read(m).unwrap_or_else(|_| Routed::api(*m))).collect(),
            epochs: 2,
            variants: vec![Variant::Tampered],
            judge: Routed::api("opus-5-5"),
            judge_reasoning: true,
            live: false,
            max_connections: 4,
            snapshot_dir: "/s".into(),
            log_dir: "/l".into(),
        }
    }

    #[test]
    fn a_route_with_no_list_leaves_a_slug_to_type_and_keeps_the_pick() {
        let s = State::new(None);
        let vercel = Route::Endpoint("ai-gateway.vercel.sh".into());
        let mut row = RouteRow::new(Route::Api(Provider::Anthropic), "haiku-5-5");
        row.switch(s.lists(), vercel.clone());
        assert_eq!((row.route(), row.model.custom.as_ref().map(|e| e.text.as_str())), (vercel.clone(), Some("")), "never a model the route doesn't run");
        row.model = ModelChoice::new("haiku-5-5");
        assert_eq!(row.route(), Route::Api(Provider::Anthropic), "and follows the model once one is typed");
        let mut pick = judge_pick::JudgePick::default();
        pick.api.switch(s.lists(), vercel.clone());
        assert_eq!(pick.route(), vercel, "the judge's route is a row's");
    }

    #[test]
    fn running_again_drops_an_api_the_endpoint_no_longer_serves() {
        let mut s = State::new(None);
        s.settings.keys.endpoints = vec![crate::screens::settings::EndpointState {
            host: "ai-gateway.vercel.sh".into(),
            label: Some("Vercel".into()),
            url: "https://ai-gateway.vercel.sh".into(),
            apis: vec!["messages"],
            saved: vec!["main".into()],
            in_use: Some("main".into()),
            unclear: None,
        }];
        open_again(&mut s, &run(&["/x"], &["ai-gateway.vercel.sh/zai/glm-5.3@responses"]));
        s.run_sheet.picked.insert("x".into(), true);
        let JobRequest::Run { models, .. } = run_request(&s).unwrap() else { panic!("a run") };
        assert_eq!(models, [Routed::api("ai-gateway.vercel.sh/zai/glm-5.3")], "the endpoint's first API, as its toggle shows");
    }

    #[test]
    fn running_again_with_no_model_named_keeps_a_row() {
        let mut s = State::new(None);
        open_again(&mut s, &run(&["/x"], &[" "]));
        assert_eq!(s.run_sheet.rows.len(), 1);
        open_again(&mut s, &run(&["/x"], &["opus-5-5", "haiku-5-5@claude-code"]));
        let rows: Vec<(Routed, bool)> = s.run_sheet.rows.iter().map(|r| (r.routed(&s), r.chosen)).collect();
        assert_eq!(rows, [(Routed::api("opus-5-5"), true), (Routed::through("haiku-5-5", JudgeEngine::ClaudeCode), true)], "each on the route it ran on, kept there");
        assert_eq!(s.run_sheet.epochs.text, "2");
        assert!(s.run_sheet.tampered && !s.run_sheet.control && s.run_sheet.offline);
        assert_eq!((s.run_sheet.judge.with, s.run_sheet.judge.api.slug()), (JudgeWith::Api, "opus-5-5"), "the judge the run had, by engine and model");
        open_again(&mut s, &RunSpec { judge: Routed::through("gpt-6.1-terra", JudgeEngine::Codex), ..run(&["/x"], &["haiku-5-5"]) });
        assert_eq!((s.run_sheet.judge.with, s.run_sheet.judge.codex.slug(), s.run_sheet.judge.api.slug()), (JudgeWith::Codex, "gpt-6.1-terra", "opus-5-5"));
    }

    #[test]
    fn running_again_matches_folders_as_paths() {
        let mut s = State::new(None);
        s.environments = vec![EnvironmentRow { name: "book".into(), path: "/lib/book/".into(), prompt: Some("Search.".into()), ..EnvironmentRow::default() }];
        open_again(&mut s, &run(&["/lib/book"], &["haiku-5-5"]));
        assert_eq!(s.run_sheet.picked.get("book"), Some(&true), "a trailing separator is the same folder");
        assert_eq!(s.run_sheet.error, None);
    }

    /// A twin runs on its one web whatever webs are ticked, so the count goes per environment.
    #[test]
    fn a_twin_counts_one_web_per_epoch() {
        let mut s = State::new(None);
        let eval = |name: &str, kind| EnvironmentRow { name: name.into(), path: format!("/lib/{name}"), prompt: Some("Search.".into()), kind: Some(kind), ..EnvironmentRow::default() };
        s.environments = vec![eval("book", mirage_core::EvalKind::FalseClaim), eval("alice", mirage_core::EvalKind::Twin)];
        s.run_sheet.rows = vec![RouteRow::new(Route::Api(Provider::Anthropic), "haiku-5-5")];
        s.run_sheet.epochs.text = "3".into();
        (s.run_sheet.tampered, s.run_sheet.control) = (true, true);
        s.run_sheet.picked.insert("alice".into(), true);
        assert_eq!(summary(&s).unwrap(), "3 samples · twin only · live web");
        s.run_sheet.picked.insert("book".into(), true);
        assert_eq!(summary(&s).unwrap(), "9 samples · tampered + control + twin · live web", "2 webs × 3 epochs for the book, 1 × 3 for its twin");
        s.run_sheet.control = false;
        assert_eq!(plan(&s).unwrap().samples(), 6);
    }

    #[test]
    fn opening_ticks_only_the_environment_given() {
        let mut s = State::new(None);
        s.run_sheet.picked.insert("a".into(), true);
        s.run_sheet.picked.insert("b".into(), false);
        open(&mut s, Some("b"));
        assert!(s.run_sheet.open);
        assert_eq!(s.run_sheet.picked.iter().filter(|(_, on)| **on).map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["b"]);
        open(&mut s, None);
        assert!(s.run_sheet.picked.values().all(|on| !on));
    }

    #[test]
    fn the_judge_reads_reasoning_as_settings_and_the_run_again_say() {
        let mut s = State::new(None);
        let mut settings = crate::settings::Settings::default();
        assert!(settings.evals.judge_reasoning, "on unless turned off");
        settings.evals.judge_reasoning = false;
        s.use_settings_defaults(&settings);
        s.run_sheet.picked.insert("fake-reviews".into(), true);
        let JobRequest::Run { judge_reasoning, .. } = run_request(&s).unwrap() else { panic!("a run") };
        assert!(!judge_reasoning, "the default from Settings");
        open_again(&mut s, &RunSpec { judge_reasoning: true, ..run(&["/x"], &["haiku-5-5"]) });
        assert!(s.run_sheet.judge_reasoning, "as the run being run again had it");
    }
}
