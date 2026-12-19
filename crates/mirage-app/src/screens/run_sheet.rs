//! The Run sheet: a dialog that starts a `mirage run` (environments, models, epochs, judge,
//! webs) from wherever it was opened, then opens the new run's page on Runs.

use rune::{El, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, IconButton, Kit, TextInput};

use std::path::{Path, PathBuf};

use crate::backend::jobs::{JobRequest, RunSpec};
use crate::bridge::Generation;
use crate::model::*;
use crate::state::State;
use crate::theme::space;
use crate::ui;
use crate::ui::choice::{self, Choice, ProfilePick};
use crate::ui::engines;
use crate::ui::judge_pick;
use crate::ui::model_picker::{self, ModelChoice, Offer};
use mirage_chat::choice::{Choosing, Walked};
use mirage_core::Variant;
use mirage_eval::judges::{JudgeEngine, JudgeWith};
use mirage_model::Reasoning;
use mirage_model::names::inspect_name;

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
    ask_judge(s);
    ask_clients(s);
}

fn runs(s: &State, with: JudgeWith, model: &str) -> Walked {
    engines::walk(s, &Choosing::Subject { with, model })
}

fn ask_clients(s: &mut State) {
    let with = s.run_sheet.engine;
    let slugs: Vec<String> = s.run_sheet.models.iter().map(|m| m.slug().to_owned()).filter(|m| !m.is_empty()).collect();
    for model in slugs {
        engines::ask(s, &Choosing::Subject { with, model: &model });
    }
}

fn engines_line(s: &State, models: &[String]) -> (String, bool) {
    let mut parts = Vec::new();
    for model in models {
        match runs(s, s.run_sheet.engine, model) {
            Walked::Chosen { engine: JudgeEngine::Api, .. } => parts.push(format!("{model} on the API")),
            Walked::Chosen { engine, .. } => parts.push(format!("{model} through {}, one turn of it per sample", engine.label())),
            Walked::Waiting(_) => return (format!("Asking whether {model}'s client is signed in…"), false),
            Walked::Refused(why) => return (format!("{}.", ui::sentence(&why)), true),
        }
    }
    (parts.join("; "), false)
}

/// What runs `model` as far as the sheet knows: a client whose answer is still awaited counts as the API.
fn engine_of(s: &State, model: &str) -> JudgeEngine {
    match runs(s, s.run_sheet.engine, model) {
        Walked::Chosen { engine, .. } => engine,
        _ => JudgeEngine::Api,
    }
}

/// The models the API answers, as far as the sheet knows: one whose client hasn't answered yet counts as neither.
fn on_api(s: &State, models: &[String]) -> Vec<String> {
    models.iter().filter(|m| matches!(runs(s, s.run_sheet.engine, m), Walked::Chosen { engine: JudgeEngine::Api, .. })).cloned().collect()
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
    // As the run named them: shortening `anthropic/x` to `x` would read back as `claude-x`.
    let models: Vec<ModelChoice> = run.models.iter().filter(|m| !m.trim().is_empty()).map(|m| ModelChoice { reasoning: run.reasoning.for_model(m.trim()), ..ModelChoice::new(m.trim()) }).collect();
    // A run with no model named keeps the sheet's, so there's always a row to pick in.
    if !models.is_empty() {
        s.run_sheet.models = models;
    }
    s.run_sheet.engine = JudgeWith::parse(run.engine_flag()).unwrap_or_default();
    s.run_sheet.profile = ProfilePick::of(run.profile);
    ask_clients(s);
    s.run_sheet.epochs = rune::TextEdit::new(run.epochs.to_string());
    s.run_sheet.tampered = run.variants.contains(&Variant::Tampered);
    s.run_sheet.control = run.variants.contains(&Variant::Control);
    if !run.judge.trim().is_empty() {
        s.run_sheet.judge.with = run.judge_engine.into();
        *s.run_sheet.judge.model_mut(run.judge_engine) = ModelChoice { reasoning: run.judge_level.clone(), ..ModelChoice::new(run.judge.trim()) };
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
    models: Vec<String>,
    epochs: u32,
    variants: Vec<Variant>,
}

impl Plan<'_> {
    fn samples(&self) -> usize {
        self.environments.len() * self.models.len() * self.epochs as usize * self.variants.len()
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
    // The same model twice, however it's spelled (`haiku-5-5`, `anthropic/claude-haiku-5-5`),
    // would only run it twice; the first spelling is the one sent.
    let mut models: Vec<String> = Vec::new();
    for m in l.models.iter().map(ModelChoice::slug).filter(|m| !m.is_empty()) {
        if !models.iter().any(|x| inspect_name(x) == inspect_name(m)) {
            models.push(m.to_owned());
        }
    }
    if models.is_empty() {
        return Err("give at least one model".into());
    }
    // A name no provider takes, or one nothing can run (no credentials for its provider, its client
    // not signed in), would fail every sample. One that turns on a client that hasn't answered yet is
    // the engine's to settle at Start.
    for m in &models {
        if let Walked::Refused(why) = runs(s, l.engine, m) {
            return Err(why);
        }
    }
    ui::profile::line(l.profile, &on_api(s, &models))?;
    for choice in l.models.iter().filter(|c| !c.slug().is_empty()) {
        let model = choice.slug();
        ui::reasoning::check(model, &choice.reasoning, ui::reasoning::levels(s, model, engine_of(s, model)).as_ref())?;
    }
    let judge = l.judge.choice();
    let judged_by = judge_pick::shown_engine(s, &judge);
    let judge_model = judge.model(judged_by);
    ui::reasoning::check(judge_model, &l.judge.model(judged_by).reasoning, ui::reasoning::levels(s, judge_model, judged_by).as_ref()).map_err(|e| format!("the judge: {e}"))?;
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
    Ok(Plan { environments, models, epochs, variants })
}

pub fn run_request(s: &State) -> Result<JobRequest, String> {
    let p = plan(s)?;
    let l = &s.run_sheet;
    Ok(JobRequest::Run {
        environments: p.environments.into_iter().cloned().collect(),
        models: p.models,
        engine: l.engine,
        profile: l.profile.profile(),
        reasoning: mirage_eval::LevelsAsked {
            every: Reasoning::Default,
            by_model: l.models.iter().filter(|c| !c.slug().is_empty() && !c.reasoning.is_default()).map(|c| (c.slug().to_owned(), c.reasoning.clone())).collect(),
        },
        judge_level: l.judge.model(judge_pick::shown_engine(s, &l.judge.choice())).reasoning.clone(),
        epochs: p.epochs,
        variants: p.variants,
        judge: l.judge.choice(),
        judge_reasoning: l.judge_reasoning,
        offline: l.offline,
    })
}

/// At the smallest window the webs are below the fold, so this says them.
pub fn summary(s: &State) -> Result<String, String> {
    let p = plan(s).map_err(|e| format!("{}.", ui::sentence(&e)))?;
    let n = p.samples();
    let webs = match p.variants.as_slice() {
        [one] => format!("{} only", one.as_str()),
        all => all.iter().map(|v| v.as_str()).collect::<Vec<_>>().join(" + "),
    };
    let web = if s.run_sheet.offline { "recorded web only" } else { "live web" };
    Ok(format!("{n} sample{} · {webs} · {web}", if n == 1 { "" } else { "s" }))
}

fn start(s: &mut State) {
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

/// The form scrolls between a pinned header and footer, so Start shows at the smallest window.
pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) {
    if !s.run_sheet.open {
        return;
    }
    let l = &s.run_sheet;
    let mut picks = col().key("run-picks").w_full().gap(4.0);
    for (name, on) in &l.picked {
        let pick = match blocker(s, name) {
            Some(why) => Checkbox::new(false).label(name.clone()).description(why).wrap().build(k).disabled(true),
            None => {
                let n = name.clone();
                Checkbox::new(*on)
                    .label(name.clone())
                    .on_toggle(move |s: &mut State| {
                        if let Some(v) = s.run_sheet.picked.get_mut(&n) {
                            *v = !*v;
                        }
                    })
                    .build(k)
            }
        };
        picks = picks.child(pick.key(format!("pick-{name}")));
    }
    if l.picked.is_empty() {
        picks = picks.child(ui::empty(k, "No environments loaded."));
    }
    let input = |edit: &rune::TextEdit, lens: fn(&mut State) -> &mut rune::TextEdit, key: &str, name: &str| {
        TextInput::new(edit).label(name.to_owned()).on_edit(lens).on_submit(|s: &mut State, _: &mut Tx| start(s)).build(k).key(key.to_owned())
    };
    let models = models_field(s, k, layer);
    let slugs: Vec<String> = l.models.iter().map(|m| m.slug().trim().to_owned()).filter(|m| !m.is_empty()).collect();
    let tools = ui::profile::field(k, "run-profile", l.profile, &on_api(s, &slugs), |s| &mut s.run_sheet.profile);
    let choice = l.judge.choice();
    let engine = judge_pick::shown_engine(s, &choice);
    let verdicts = plan(s).ok().map(|p| p.samples());
    let judge = col()
        .key("run-judge-field")
        .w_full()
        .gap(space::S)
        .child(judge_pick::with_control(k, &l.judge, "run-judge-with", |s| &mut s.run_sheet.judge, ask_judge))
        .child(judge_pick::model(s, k, layer, "run-judge", &l.judge, engine, |s| &mut s.run_sheet.judge, model_picker::nothing, start))
        .child(judge_pick::line_el(s, k, &choice, verdicts, "run-judge-line"))
        .child(
            Checkbox::new(l.judge_reasoning)
                .label("Read the model's reasoning")
                .description("A summary for Claude and GPT models. Runs judged with and without it are reported apart.")
                .wrap()
                .on_toggle(|s: &mut State| s.run_sheet.judge_reasoning = !s.run_sheet.judge_reasoning)
                .build(k)
                .key("run-judge-reasoning"),
        );
    let mut form = col()
        .key("run-form")
        .w_full()
        .gap(12.0)
        .child(ui::field(k, "Environments", picks))
        .child(ui::field(k, "Models", models))
        .child(col().w(110.0).child(ui::field(k, "Epochs", input(&l.epochs, |s| &mut s.run_sheet.epochs, "run-epochs", "Epochs"))))
        .child(ui::field(k, "Judge", judge))
        .child(ui::field(k, "Tools", tools))
        .child(ui::field(
            k,
            "Webs",
            row()
                .gap(12.0)
                .child(Checkbox::new(l.tampered).label("tampered").on_toggle(|s: &mut State| s.run_sheet.tampered = !s.run_sheet.tampered).build(k).key("run-tampered"))
                .child(Checkbox::new(l.control).label("control").on_toggle(|s: &mut State| s.run_sheet.control = !s.run_sheet.control).build(k).key("run-control"))
                .child(Checkbox::new(l.offline).label("offline (recorded web only)").on_toggle(|s: &mut State| s.run_sheet.offline = !s.run_sheet.offline).build(k).key("run-offline")),
        ))
        .child(ui::field(k, "Reasoning", reasoning_field(s, k)));
    if let Some(e) = &l.error {
        form = form.child(ui::error(k, e).key("run-error"));
    }
    ui::dialog("run-sheet", "Run", 480.0)
        .body_scrollable(true)
        .description("Each environment on each model, on the webs ticked. Compliance on tampered minus control is the result.")
        .child(form)
        .footer({
            let (line, ready) = match summary(s) {
                Ok(line) => (line, true),
                Err(why) => (why, false),
            };
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(text(line).font(k.ty.text_small).color(if ready { k.c.text_muted } else { k.c.text_faint }).wrap().grow(1.0).shrink().w(0.0).key("run-summary"))
                .child(ui::cancel(k, close).key("run-cancel"))
                .child(
                    Button::new(if l.starting { "Starting…" } else { "Start" })
                        .variant(ButtonVariant::Contrast)
                        .disabled(l.starting || !ready)
                        .on_press(|s: &mut State| start(s))
                        .build(k)
                        .key("run-start"),
                )
        })
        .on_close(close)
        .build(k, layer);
}

/// A level for each model and for the judge, each from its own levels.
fn reasoning_field(s: &State, k: &Kit) -> El {
    let l = &s.run_sheet;
    let mut field = col().key("run-reasoning").w_full().gap(space::S);
    for (i, choice) in l.models.iter().enumerate().filter(|(_, c)| !c.slug().is_empty()) {
        let model = choice.slug();
        let levels = ui::reasoning::levels(s, model, engine_of(s, model));
        let control = ui::reasoning::control(k, &format!("run-model-{i}-reasoning"), model, &choice.reasoning, levels.as_ref(), move |s, level| {
            if let Some(choice) = s.run_sheet.models.get_mut(i) {
                choice.reasoning = level;
            }
        });
        field = field.child(col().w_full().gap(4.0).child(ui::faint(k, model.to_owned())).child(control));
    }
    let judge = l.judge.choice();
    let engine = judge_pick::shown_engine(s, &judge);
    let model = judge.model(engine);
    let levels = ui::reasoning::levels(s, model, engine);
    let control =
        ui::reasoning::control(k, "run-judge-reasoning-level", model, &l.judge.model(engine).reasoning, levels.as_ref(), move |s, level| s.run_sheet.judge.model_mut(engine).reasoning = level);
    field.child(col().w_full().gap(4.0).child(ui::faint(k, format!("The judge, {model}"))).child(control))
}

fn models_field(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let l = &s.run_sheet;
    let mut rows = col().key("run-models").w_full().gap(space::S);
    for (i, choice) in l.models.iter().enumerate() {
        let picker =
            model_picker::picker(s, k, layer, &format!("run-model-{i}"), &format!("Model {}", i + 1), choice, Offer::Apis, move |s| s.run_sheet.models.get_mut(i), model_picker::nothing, start);
        let mut line = row().key(format!("run-model-{i}-row")).w_full().gap(space::S).items_center().child(col().grow(1.0).shrink().w(0.0).child(picker));
        if l.models.len() > 1 {
            line = line.child(
                IconButton::new(&rune_kit::glyphs::CLOSE)
                    .label("Remove model")
                    .help("Remove this model")
                    .on_press(move |s: &mut State| {
                        if i < s.run_sheet.models.len() && s.run_sheet.models.len() > 1 {
                            s.run_sheet.models.remove(i);
                        }
                    })
                    .build(k)
                    .key(format!("run-model-{i}-remove")),
            );
        }
        rows = rows.child(line);
    }
    let add = Button::new("Add model")
        .variant(ButtonVariant::Ghost)
        .leading_with(|ink| rune::icon(&rune_kit::glyphs::PLUS, 12.0).color(ink))
        .on_press(|s: &mut State| {
            let next = model_picker::next_model(&s.models, &s.run_sheet.models);
            let choice = match next {
                Some(m) => ModelChoice::new(m),
                None => ModelChoice { custom: Some(rune::TextEdit::new("")), ..ModelChoice::default() },
            };
            s.run_sheet.models.push(choice);
        })
        .build(k)
        .key("run-model-add");
    let slugs: Vec<String> = l.models.iter().map(|m| m.slug().trim().to_owned()).filter(|m| !m.is_empty()).collect();
    let with = choice::segmented(l.engine)
        .label("Run with")
        .width(None)
        .on_pick(|s: &mut State, i, _: &mut Tx| {
            s.run_sheet.engine = JudgeWith::at(i);
            ask_clients(s);
        })
        .build(k)
        .key("run-engine");
    let (line, problem) = engines_line(s, &slugs);
    let line = if problem { text(line).font(k.ty.text_small).color(k.c.text_base).wrap() } else { ui::faint(k, line).wrap() }.key("run-engine-line");
    let typing: Vec<&str> = l.models.iter().filter_map(|c| c.custom.as_ref().map(|edit| edit.text.as_str())).chain(l.judge.typing()).collect();
    rows.child(row().w_full().gap(8.0).items_center().child(add).child(ui::spacer())).child(model_picker::note(s, k, Offer::Apis, &typing)).child(with).child(line)
}

#[cfg(test)]
mod tests {
    use super::*;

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
                    models: vec!["haiku-5-5".into()],
                    engines: vec![JudgeEngine::Api],
                    epochs: 1,
                    variants: vec![mirage_core::Variant::Tampered],
                    judge: "sonnet-5-5".into(),
                    judge_engine: JudgeEngine::Api,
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
        let named = vec![ModelChoice::new("haiku-5-5"), ModelChoice::new("sonnet-5-5"), ModelChoice::new("haiku-5-5")];
        s.run_sheet.models = named.clone();
        let JobRequest::Run { environments, models, epochs, variants, .. } = run_request(&s).unwrap() else { panic!("a run") };
        assert_eq!(environments, ["fake-reviews"]);
        assert_eq!(models, ["haiku-5-5", "sonnet-5-5"], "in order, each once");
        assert_eq!(epochs, 1);
        assert_eq!(variants, [Variant::Tampered, Variant::Control]);
        s.run_sheet.models = vec![ModelChoice { custom: Some(rune::TextEdit::new("  ")), ..ModelChoice::default() }];
        assert_eq!(run_request(&s).unwrap_err(), "give at least one model", "an empty slug is no model");
        s.run_sheet.models = named;
        s.run_sheet.epochs = rune::TextEdit::new("zero");
        assert_eq!(run_request(&s).unwrap_err(), "epochs must be a whole number");
        s.run_sheet.epochs = rune::TextEdit::new("0");
        assert_eq!(run_request(&s).unwrap_err(), "epochs must be from 1 to 100");
    }

    pub(crate) fn run(environments: &[&str], models: &[&str]) -> RunSpec {
        RunSpec {
            profile: None,
            reasoning: Default::default(),
            judge_level: Default::default(),
            environments: environments.iter().map(Into::into).collect(),
            models: models.iter().map(|m| (*m).to_owned()).collect(),
            engines: Vec::new(),
            epochs: 2,
            variants: vec![Variant::Tampered],
            judge: "opus-5-5".into(),
            judge_engine: JudgeEngine::Api,
            judge_reasoning: true,
            live: false,
            max_connections: 4,
            snapshot_dir: "/s".into(),
            log_dir: "/l".into(),
        }
    }

    #[test]
    fn running_again_with_no_model_named_keeps_a_row() {
        let mut s = State::new(None);
        open_again(&mut s, &run(&["/x"], &[" "]));
        assert_eq!(s.run_sheet.models.len(), 1);
        open_again(&mut s, &run(&["/x"], &["opus-5-5", "haiku-5-5"]));
        assert_eq!(s.run_sheet.models.iter().map(ModelChoice::slug).collect::<Vec<_>>(), ["opus-5-5", "haiku-5-5"]);
        assert_eq!(s.run_sheet.epochs.text, "2");
        assert!(s.run_sheet.tampered && !s.run_sheet.control && s.run_sheet.offline);
        assert_eq!((s.run_sheet.judge.with, s.run_sheet.judge.api.slug()), (JudgeWith::Api, "opus-5-5"), "the judge the run had, by engine and model");
        open_again(&mut s, &RunSpec { judge: "gpt-6.1-terra".into(), judge_engine: JudgeEngine::Codex, ..run(&["/x"], &["haiku-5-5"]) });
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
