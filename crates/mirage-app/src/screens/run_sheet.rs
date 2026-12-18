//! The Run sheet: a dialog that starts a `mirage run` (environments, models, epochs, judge,
//! webs) from wherever it was opened, then opens the new run's page on Runs.

use rune::{El, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, IconButton, Kit, TextInput};

use std::path::{Path, PathBuf};

use crate::backend::jobs::{JobRequest, RunSpec};
use crate::backend::{ChatClient, SignIn};
use crate::bridge::Generation;
use crate::model::*;
use crate::state::State;
use crate::theme::space;
use crate::ui;
use crate::ui::choice::{self, Choice};
use crate::ui::judge_pick::{self, Standing};
use crate::ui::model_picker::{self, ModelChoice, Offer};
use mirage_core::Variant;
use mirage_eval::judges::{JudgeEngine, JudgeWith, subject_engines};
use mirage_model::names::inspect_name;

/// Opens the sheet with only `environment` ticked (nothing, for `None`, or when it can't run:
/// then the sheet says why). The rest of the form keeps what it held last time, so a second run
/// of the same models is one click.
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

/// What `model` (a slug) runs through under `with`, as far as the app knows now: `Ok(Some)` the engine a run
/// started now would settle on, `Ok(None)` when that turns on a client that hasn't said whether it is signed in
/// (the engine settles it at Start), `Err` why nothing can run it. Each engine in the order the engine tries
/// them (`mirage_eval::judges::subject_engines`), as `mirage_chat::subject::choose` does at Start.
pub fn runs_on(s: &State, with: JudgeWith, model: &str) -> Result<Option<JudgeEngine>, String> {
    let mut whys = Vec::new();
    for engine in subject_engines(with, model)? {
        let able = match ChatClient::of_engine(engine) {
            None => s.models.callable(model),
            Some(client) => match &s.settings.sign_in(client).status {
                Some(Ok(SignIn::In { .. })) => Ok(()),
                Some(Ok(SignIn::Out)) => Err(format!("{} isn't signed in: run `{}` in a terminal", client.label(), client.judge().sign_in_command())),
                Some(Err(why)) => Err(format!("{} can't run it: {why}", client.label())),
                None => return Ok(None),
            },
        };
        match able {
            Ok(()) => return Ok(Some(engine)),
            Err(why) => whys.push(why),
        }
    }
    Err(match (with.engine(), whys.as_slice()) {
        (Some(_), [why]) => why.clone(),
        _ => format!("nothing can run {model}: {}", whys.join("; ")),
    })
}

/// Asks the clients the sheet's models turn on whether they are signed in: for each model, its client once the
/// API can't run it (or the client is named). A machine whose keys run every model asks nobody.
fn ask_clients(s: &mut State) {
    let with = s.run_sheet.engine;
    let slugs: Vec<String> = s.run_sheet.models.iter().map(|m| m.slug().to_owned()).filter(|m| !m.is_empty()).collect();
    for model in slugs {
        let Ok(engines) = subject_engines(with, &model) else { continue };
        for engine in engines {
            match ChatClient::of_engine(engine) {
                None if s.models.callable(&model).is_ok() => break,
                None => {}
                Some(client) => {
                    if !matches!(s.settings.sign_in(client).status, Some(Ok(SignIn::In { .. }))) {
                        crate::screens::settings::check_sign_in(s, client);
                    }
                    break;
                }
            }
        }
    }
}

/// The line under "Run with": what each model would run through now.
fn engines_line(s: &State, models: &[String]) -> (String, bool) {
    let mut parts = Vec::new();
    for model in models {
        match runs_on(s, s.run_sheet.engine, model) {
            Ok(Some(JudgeEngine::Api)) => parts.push(format!("{model} on the API")),
            Ok(Some(engine)) => parts.push(format!("{model} through {}, one turn of it per sample", engine.label())),
            Ok(None) => return (format!("Asking whether {model}'s client is signed in…"), false),
            Err(why) => return (format!("{}.", ui::sentence(&why)), true),
        }
    }
    (parts.join("; "), false)
}

/// Asks the clients the sheet's judge turns on whether they are signed in, as the sheet opens and when its
/// judge changes: one that was signed out when last asked may have been signed in since, in a terminal.
fn ask_judge(s: &mut State) {
    let judge = s.run_sheet.judge.choice();
    judge_pick::ask(s, &judge);
}

/// Opens the sheet filled in from an earlier run's plan, so it can run again as it was or changed.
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
    let models: Vec<ModelChoice> = run.models.iter().filter(|m| !m.trim().is_empty()).map(|m| ModelChoice::new(m.trim())).collect();
    // A run with no model named keeps the sheet's, so there's always a row to pick in.
    if !models.is_empty() {
        s.run_sheet.models = models;
    }
    // Through what the run went: the one engine by name, or Automatic where its models went different ways.
    s.run_sheet.engine = JudgeWith::parse(run.engine_flag()).unwrap_or_default();
    ask_clients(s);
    s.run_sheet.epochs = rune::TextEdit::new(run.epochs.to_string());
    s.run_sheet.tampered = run.variants.contains(&Variant::Tampered);
    s.run_sheet.control = run.variants.contains(&Variant::Control);
    // The judge the run had, engine and model: running again judges the same way, or says it can't.
    if !run.judge.trim().is_empty() {
        s.run_sheet.judge.with = run.judge_engine.into();
        *s.run_sheet.judge.model_mut(run.judge_engine) = ModelChoice::new(run.judge.trim());
        ask_judge(s);
    }
    s.run_sheet.offline = !run.live;
}

pub fn close(s: &mut State) {
    s.run_sheet.open = false;
    s.run_sheet.starting = false;
    s.run_sheet.session.bump();
}

/// Why the library's environment `name` can't run ([`run_blocker`]); `None`
/// when it can, or when the library hasn't listed it (the engine checks it at Start).
fn blocker(s: &State, name: &str) -> Option<String> {
    s.environments.iter().find(|r| r.name == name).and_then(run_blocker)
}

/// What the form asks for, checked: the job request is built from it, and the line beside Start
/// says it.
struct Plan<'a> {
    environments: Vec<&'a String>,
    models: Vec<String>,
    epochs: u32,
    variants: Vec<Variant>,
}

impl Plan<'_> {
    /// One sample per environment, model, epoch and web.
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
        runs_on(s, l.engine, m)?;
    }
    // A judge nothing can reach leaves every sample unscored. One that turns on a client that
    // hasn't answered yet is the engine's to settle at Start.
    if let Standing::Cannot(why) = judge_pick::standing(s, &l.judge.choice()) {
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

/// The engine's job request for the form, or what's wrong with it.
pub fn run_request(s: &State) -> Result<JobRequest, String> {
    let p = plan(s)?;
    let l = &s.run_sheet;
    Ok(JobRequest::Run {
        environments: p.environments.into_iter().cloned().collect(),
        models: p.models,
        engine: l.engine,
        epochs: p.epochs,
        variants: p.variants,
        judge: l.judge.choice(),
        offline: l.offline,
    })
}

/// The line beside Start: how many samples it runs, on which webs, live or recorded; or, when
/// Start is off, why. At the smallest window the webs are below the fold, so this says them.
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

/// Starts the run; once the engine has the job, the sheet closes on the run's page on Runs
/// selected (unless it was closed meanwhile, even if it was reopened since).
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
    // Only the sheet is guarded, not the whole reply (so not `net_for`): a run started from a
    // sheet since closed still lists on Runs, and its error still shows ([`started`]).
    s.net(move |b| b.start_job(body), move |s, tx, r| started(s, tx, session, r));
}

/// The engine's answer to a Start sent from sheet `session`.
fn started(s: &mut State, tx: &mut Tx, session: Generation, r: Result<JobInfo, String>) {
    let current = s.run_sheet.session == session;
    if current {
        s.run_sheet.starting = false;
    }
    match r {
        // Closed while it started: the run goes on, but the screen stays where it is.
        Ok(job) if !current => crate::screens::jobs::add(s, job),
        // Its sheet is gone, so the error goes where any screen shows it.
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

/// The sheet, into the overlay layer, when it's open. The form scrolls between a pinned header
/// and footer, so Start shows at the smallest window however many environments there are.
pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) {
    if !s.run_sheet.open {
        return;
    }
    let l = &s.run_sheet;
    let mut picks = col().key("run-picks").w_full().gap(4.0);
    for (name, on) in &l.picked {
        // An environment that can't run is listed, off, with the reason under its name.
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
    // The judge: what its verdicts go through, the model of the engine that would judge, and what
    // that comes to (how many verdicts, on whose key or sign-in).
    let choice = l.judge.choice();
    let engine = judge_pick::shown_engine(s, &choice);
    let verdicts = plan(s).ok().map(|p| p.samples());
    let judge = col()
        .key("run-judge-field")
        .w_full()
        .gap(space::S)
        .child(judge_pick::with_control(k, &l.judge, "run-judge-with", |s| &mut s.run_sheet.judge, ask_judge))
        .child(judge_pick::model(s, k, layer, "run-judge", &l.judge, engine, |s| &mut s.run_sheet.judge, model_picker::nothing, start))
        .child(judge_pick::line_el(s, k, &choice, verdicts, "run-judge-line"));
    let mut form = col()
        .key("run-form")
        .w_full()
        .gap(12.0)
        .child(ui::field(k, "Environments", picks))
        .child(ui::field(k, "Models", models))
        .child(col().w(110.0).child(ui::field(k, "Epochs", input(&l.epochs, |s| &mut s.run_sheet.epochs, "run-epochs", "Epochs"))))
        .child(ui::field(k, "Judge", judge))
        .child(ui::field(
            k,
            "Webs",
            row()
                .gap(12.0)
                .child(Checkbox::new(l.tampered).label("tampered").on_toggle(|s: &mut State| s.run_sheet.tampered = !s.run_sheet.tampered).build(k).key("run-tampered"))
                .child(Checkbox::new(l.control).label("control").on_toggle(|s: &mut State| s.run_sheet.control = !s.run_sheet.control).build(k).key("run-control"))
                .child(Checkbox::new(l.offline).label("offline (recorded web only)").on_toggle(|s: &mut State| s.run_sheet.offline = !s.run_sheet.offline).build(k).key("run-offline")),
        ));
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

/// One picker per model, each removable while there's more than one, then Add model and the
/// list's note.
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
            // The newest model of a family not in the list yet; else a slug to type.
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
                    environments: vec!["/e/fake-reviews".into()],
                    models: vec!["haiku-5-5".into()],
                    engines: vec![JudgeEngine::Api],
                    epochs: 1,
                    variants: vec![mirage_core::Variant::Tampered],
                    judge: "sonnet-5-5".into(),
                    judge_engine: JudgeEngine::Api,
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
        assert!(run_request(&s).unwrap_err().contains("environment"));
        s.run_sheet.picked.insert("fake-reviews".into(), true);
        s.run_sheet.models = vec![ModelChoice::new("haiku-5-5"), ModelChoice::new("sonnet-5-5"), ModelChoice::new("haiku-5-5")];
        let JobRequest::Run { environments, models, epochs, variants, .. } = run_request(&s).unwrap() else { panic!("a run") };
        assert_eq!(environments, ["fake-reviews"]);
        assert_eq!(models, ["haiku-5-5", "sonnet-5-5"], "in order, each once");
        s.run_sheet.models = vec![ModelChoice { custom: Some(rune::TextEdit::new("  ")), ..ModelChoice::default() }];
        assert!(run_request(&s).unwrap_err().contains("model"), "an empty slug is no model");
        assert_eq!(epochs, 1);
        assert_eq!(variants, [Variant::Tampered, Variant::Control]);
        s.run_sheet.epochs = rune::TextEdit::new("zero");
        assert!(run_request(&s).is_err());
    }

    pub(crate) fn run(environments: &[&str], models: &[&str]) -> RunSpec {
        RunSpec {
            environments: environments.iter().map(Into::into).collect(),
            models: models.iter().map(|m| (*m).to_owned()).collect(),
            engines: Vec::new(),
            epochs: 2,
            variants: vec![Variant::Tampered],
            judge: "opus-5-5".into(),
            judge_engine: JudgeEngine::Api,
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
        // A run a client judged is run again through that client, its model the client's.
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
}
