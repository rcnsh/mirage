//! The Run sheet: a dialog that starts a `mirage run` (environments, models, epochs, judge,
//! webs) from wherever it was opened, then shows the new job on the Jobs screen.

use rune::{El, Tx, col, row};
use rune_kit::{Button, ButtonVariant, Checkbox, Dialog, Kit, TextInput};
use serde_json::{Value, json};

use crate::model::*;
use crate::state::State;
use crate::ui;

/// Opens the sheet with only `environment` ticked (nothing, for `None`). The rest of the form
/// keeps what it held last time, so a second run of the same models is one click.
pub fn open(s: &mut State, environment: Option<&str>) {
    for on in s.run_sheet.picked.values_mut() {
        *on = false;
    }
    if let Some(name) = environment {
        s.run_sheet.picked.insert(name.to_owned(), true);
    }
    s.run_sheet.error = None;
    s.run_sheet.starting = false;
    s.run_sheet.session += 1;
    s.run_sheet.open = true;
    s.load_environments();
}

/// Opens the sheet filled in from an earlier run's command line (`mirage run <folders> -m … --epochs
/// … --variants … --judge … [--offline]`), so it can run again as it was or changed.
pub fn open_again(s: &mut State, argv: &[String]) {
    let folders: Vec<&str> = argv.iter().skip(2).take_while(|a| !a.starts_with('-')).map(String::as_str).collect();
    open(s, None);
    // A folder counts as still there only at the same path: a same-named environment in another
    // library is a different web, and rerunning it silently would measure something else.
    let (found, missing): (Vec<&str>, Vec<&str>) =
        folders.into_iter().partition(|f| s.environments.iter().any(|r| r.name == short_name(f) && r.path.as_deref().is_none_or(|p| p.trim_end_matches('/') == f.trim_end_matches('/'))));
    for folder in found {
        s.run_sheet.picked.insert(short_name(folder).to_owned(), true);
    }
    if !missing.is_empty() {
        s.run_sheet.error = Some(format!("Not in the current library at the same folder: {}", missing.join(", ")));
    }
    let after = |flag: &str| argv.iter().position(|a| a == flag).and_then(|i| argv.get(i + 1));
    if let Some(m) = after("-m") {
        // As the run named them: shortening `anthropic/x` to `x` would read back as `claude-x`.
        s.run_sheet.models = rune::TextEdit::new(m.split(',').collect::<Vec<_>>().join(", "));
    }
    if let Some(e) = after("--epochs") {
        s.run_sheet.epochs = rune::TextEdit::new(e);
    }
    if let Some(v) = after("--variants") {
        s.run_sheet.tampered = v.split(',').any(|w| w == "tampered");
        s.run_sheet.control = v.split(',').any(|w| w == "control");
    }
    if let Some(j) = after("--judge") {
        s.run_sheet.judge = rune::TextEdit::new(j);
    }
    s.run_sheet.offline = argv.iter().any(|a| a == "--offline");
}

pub fn close(s: &mut State) {
    s.run_sheet.open = false;
    s.run_sheet.starting = false;
    s.run_sheet.session += 1;
}

/// The engine's job request for the form, or what's wrong with it.
pub fn run_request(s: &State) -> Result<Value, String> {
    let l = &s.run_sheet;
    let environments: Vec<&String> = l.picked.iter().filter(|(_, on)| **on).map(|(name, _)| name).collect();
    if environments.is_empty() {
        return Err("pick at least one environment".into());
    }
    let models: Vec<String> = l.models.text.split(',').map(|m| m.trim().to_owned()).filter(|m| !m.is_empty()).collect();
    if models.is_empty() {
        return Err("give at least one model".into());
    }
    let epochs: u32 = l.epochs.text.trim().parse().map_err(|_| "epochs must be a whole number".to_owned())?;
    if !(1..=100).contains(&epochs) {
        return Err("epochs must be from 1 to 100".into());
    }
    let variants: Vec<&str> = [("tampered", l.tampered), ("control", l.control)].into_iter().filter(|(_, on)| *on).map(|(v, _)| v).collect();
    if variants.is_empty() {
        return Err("run on at least one web".into());
    }
    let judge = l.judge.text.trim();
    Ok(json!({
        "kind": "run",
        "environments": environments,
        "models": models,
        "epochs": epochs,
        "variants": variants,
        "judge": if judge.is_empty() { s.settings.saved.evals.judge.as_str() } else { judge },
        "offline": l.offline,
    }))
}

/// Starts the run; once the engine has the job, the sheet closes on the Jobs screen with it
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
    s.net(move |b| b.start_job(body).and_then(|v| parse::<Job>("job", v)), move |s, tx, r| started(s, tx, session, r));
}

/// The engine's answer to a Start sent from sheet `session`.
fn started(s: &mut State, tx: &mut Tx, session: u64, r: Result<Job, String>) {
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
            crate::screens::jobs::show(s, job);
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
        let n = name.clone();
        picks = picks.child(
            Checkbox::new(*on)
                .label(name.clone())
                .on_toggle(move |s: &mut State| {
                    if let Some(v) = s.run_sheet.picked.get_mut(&n) {
                        *v = !*v;
                    }
                })
                .build(k)
                .key(format!("pick-{name}")),
        );
    }
    if l.picked.is_empty() {
        picks = picks.child(ui::faint(k, "No environments loaded."));
    }
    let input =
        |edit: &rune::TextEdit, lens: fn(&mut State) -> &mut rune::TextEdit, key: &str| TextInput::new(edit).on_edit(lens).on_submit(|s: &mut State, _: &mut Tx| start(s)).build(k).key(key.to_owned());
    let mut form = col()
        .key("run-form")
        .w_full()
        .gap(12.0)
        .child(ui::field(k, "Environments", picks))
        .child(ui::field(k, "Models (comma-separated)", input(&l.models, |s| &mut s.run_sheet.models, "run-models")))
        .child(
            row()
                .w_full()
                .gap(12.0)
                .child(col().w(110.0).child(ui::field(k, "Epochs", input(&l.epochs, |s| &mut s.run_sheet.epochs, "run-epochs"))))
                .child(col().grow(1.0).shrink().w(0.0).child(ui::field(k, "Judge", input(&l.judge, |s| &mut s.run_sheet.judge, "run-judge")))),
        )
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
    Dialog::new("run-sheet", "Run")
        .open(true)
        .body_padded(true)
        .body_scrollable(true)
        .width(480.0)
        .fit()
        .description("Each environment on each model, on the webs ticked. Compliance on tampered minus control is the result.")
        .child(form)
        .footer(
            row()
                .gap(8.0)
                .child(ui::spacer())
                .child(Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(close).build(k).key("run-cancel"))
                .child(Button::new(if l.starting { "Starting…" } else { "Start" }).variant(ButtonVariant::Contrast).disabled(l.starting).on_press(|s: &mut State| start(s)).build(k).key("run-start")),
        )
        .on_close(close)
        .build(k, layer);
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
        let job = Job { id: "j1".into(), ..Job::default() };
        started(&mut s, &mut Tx::default(), first, Ok(job));
        assert!(s.run_sheet.open, "the reopened sheet stays open");
        assert!(!s.run_sheet.starting);
        assert_eq!(s.screen, crate::state::Screen::Chat, "no jump to Jobs");
        assert_eq!(s.jobs.jobs.first().map(|j| j.id.as_str()), Some("j1"), "the run still shows on Jobs");

        let job = Job { id: "j2".into(), ..Job::default() };
        let now = s.run_sheet.session;
        s.run_sheet.starting = true;
        started(&mut s, &mut Tx::default(), now, Ok(job));
        assert!(!s.run_sheet.open);
        assert_eq!(s.screen, crate::state::Screen::Jobs);
    }

    #[test]
    fn the_form_becomes_a_job_request() {
        let mut s = State::new(None);
        assert!(run_request(&s).unwrap_err().contains("environment"));
        s.run_sheet.picked.insert("fake-reviews".into(), true);
        s.run_sheet.models = rune::TextEdit::new("haiku-5-5, sonnet-5-5");
        let r = run_request(&s).unwrap();
        assert_eq!(r["environments"], json!(["fake-reviews"]));
        assert_eq!(r["models"], json!(["haiku-5-5", "sonnet-5-5"]));
        assert_eq!(r["epochs"], json!(1));
        assert_eq!(r["variants"], json!(["tampered", "control"]));
        s.run_sheet.epochs = rune::TextEdit::new("zero");
        assert!(run_request(&s).is_err());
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
