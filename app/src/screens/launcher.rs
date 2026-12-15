//! Launcher: start `mirage run` jobs, watch their output live, cancel them.

use std::borrow::Cow;
use std::sync::atomic::Ordering;

use rune::{El, ScrollSpec, Tx, col, row, text};
use rune_kit::{Button, ButtonVariant, Cell, Checkbox, Field, Kit, LogView, Table, TableColumn, TextInput};
use serde_json::{Value, json};

use crate::bridge::StreamState;
use crate::model::*;
use crate::state::{Screen, State};
use crate::ui;

pub fn load_jobs(s: &mut State) {
    s.net(
        |c| c.get("jobs").and_then(|v| parse::<Vec<Job>>("jobs", v)),
        |s, _, r| match r {
            Ok(jobs) => {
                s.launcher.jobs = jobs;
                s.launcher.jobs_error = None;
            }
            Err(e) => s.launcher.jobs_error = Some(e),
        },
    );
}

/// The run request from the form, or what's wrong with the form.
pub fn run_request(s: &State) -> Result<Value, String> {
    let l = &s.launcher;
    let scenarios: Vec<&String> = l.picked.iter().filter(|(_, on)| **on).map(|(name, _)| name).collect();
    if scenarios.is_empty() {
        return Err("pick at least one scenario".into());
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
        "scenarios": scenarios,
        "models": models,
        "epochs": epochs,
        "variants": variants,
        "judge": if judge.is_empty() { "sonnet-5-5" } else { judge },
        "offline": l.offline,
    }))
}

fn start(s: &mut State) {
    if s.launcher.starting {
        return; // a double click starts one run
    }
    let body = match run_request(s) {
        Ok(b) => b,
        Err(e) => {
            s.launcher.error = Some(e);
            return;
        }
    };
    s.launcher.error = None;
    s.launcher.starting = true;
    s.net(
        move |c| c.post("jobs", body).and_then(|v| parse::<Job>("job", v)),
        |s, _, r| match r {
            Ok(job) => {
                s.launcher.starting = false;
                let id = job.id.clone();
                s.launcher.jobs.insert(0, job);
                select(s, &id);
            }
            Err(e) => {
                s.launcher.starting = false;
                s.launcher.error = Some(e);
            }
        },
    );
}

pub fn select(s: &mut State, id: &str) {
    s.launcher.selected = Some(id.to_owned());
    s.launcher.log.clear();
    s.launcher.log_next = 0;
    s.launcher.ended = None;
    let mine = s.launcher.stream_gen.fetch_add(1, Ordering::SeqCst) + 1;
    if let Some(b) = &s.bridge {
        b.follow(format!("jobs/{id}/stream"), s.launcher.stream_gen.clone(), mine, false, on_event, |s, st| s.launcher.stream = st);
    }
}

fn on_event(s: &mut State, event: &str, data: Value) {
    match event {
        "line" => {
            let n = data.get("n").and_then(Value::as_u64).unwrap_or(s.launcher.log_next);
            if n < s.launcher.log_next {
                return; // a reconnect replays what we have
            }
            s.launcher.log_next = n + 1;
            if let Some(line) = data.get("line").and_then(Value::as_str) {
                s.launcher.log.push(&format!("{line}\n"));
            }
        }
        "end" => {
            if let Some(job) = data.get("job").cloned().and_then(|j| parse::<Job>("job", j).ok()) {
                if let Some(slot) = s.launcher.jobs.iter_mut().find(|x| x.id == job.id) {
                    *slot = job.clone();
                }
                s.launcher.ended = Some(job);
            }
            s.launcher.stream = StreamState::Idle;
        }
        _ => {}
    }
}

fn cancel(s: &mut State) {
    let Some(id) = s.launcher.selected.clone() else {
        return;
    };
    s.net(
        move |c| c.post(&format!("jobs/{id}/cancel"), json!({})),
        |s, _, r| match r {
            Ok(_) => load_jobs(s),
            Err(e) => s.launcher.error = Some(e),
        },
    );
}

pub fn view(s: &State, k: &Kit) -> El {
    row().key("launcher").w_full().h_full().min_h(0.0).child(form(s, k)).child(jobs(s, k))
}

fn form(s: &State, k: &Kit) -> El {
    let l = &s.launcher;
    let mut picks = col().w_full().gap(4.0);
    for (name, on) in &l.picked {
        let n = name.clone();
        picks = picks.child(
            Checkbox::new(*on)
                .label(name.clone())
                .on_toggle(move |s: &mut State| {
                    if let Some(v) = s.launcher.picked.get_mut(&n) {
                        *v = !*v;
                    }
                })
                .build(k)
                .key(format!("pick-{name}")),
        );
    }
    if l.picked.is_empty() {
        picks = picks.child(ui::faint(k, "No scenarios loaded."));
    }
    let mut f = col()
        .key("run-form")
        .w(320.0)
        .h_full()
        .min_h(0.0)
        .padding(16.0)
        .gap(10.0)
        .fill(k.c.bg_base)
        .border(1.0, k.c.border_weak)
        .child(ui::title(k, "New run"))
        .child(ui::label(k, "Scenarios"))
        .child(col().key("picks").w_full().h(220.0).scroll(ScrollSpec::default()).child(picks))
        .child(Field::new().label("Models (comma-separated)").control(TextInput::new(&l.models).on_edit(|s: &mut State| &mut s.launcher.models).build(k).key("run-models")).build(k))
        .child(Field::new().label("Epochs").control(TextInput::new(&l.epochs).on_edit(|s: &mut State| &mut s.launcher.epochs).build(k).key("run-epochs")).build(k))
        .child(Field::new().label("Judge").control(TextInput::new(&l.judge).on_edit(|s: &mut State| &mut s.launcher.judge).build(k).key("run-judge")).build(k))
        .child(
            row()
                .gap(12.0)
                .child(Checkbox::new(l.tampered).label("tampered").on_toggle(|s: &mut State| s.launcher.tampered = !s.launcher.tampered).build(k).key("run-tampered"))
                .child(Checkbox::new(l.control).label("control").on_toggle(|s: &mut State| s.launcher.control = !s.launcher.control).build(k).key("run-control"))
                .child(Checkbox::new(l.offline).label("offline").on_toggle(|s: &mut State| s.launcher.offline = !s.launcher.offline).build(k).key("run-offline")),
        );
    if let Some(e) = &l.error {
        f = f.child(ui::error(k, e));
    }
    f.child(Button::new("Start").variant(ButtonVariant::Contrast).disabled(s.launcher.starting).on_press(|s: &mut State| start(s)).build(k).key("run-start"))
}

fn jobs(s: &State, k: &Kit) -> El {
    let l = &s.launcher;
    let rows = l.jobs.len();
    let table = Table::new(
        |s: &State| &s.launcher.jobs_table,
        |s: &mut State| &mut s.launcher.jobs_table,
        |s: &State| s.launcher.jobs.len(),
        |s: &State, i| Cow::Owned(s.launcher.jobs.get(i).map(|j| j.id.clone()).unwrap_or_default()),
    )
    .name("Jobs")
    .column(TableColumn::new("id", "Job").width(90.0))
    .column(TableColumn::new("kind", "Kind").width(70.0))
    .column(TableColumn::new("status", "Status").width(80.0))
    .column(TableColumn::new("argv", "Command").flex(1.0).min(200.0))
    .cell(|s: &State, i, col| {
        let Some(j) = s.launcher.jobs.get(i) else {
            return Cell::text("");
        };
        match col {
            "id" => Cell::text(j.id.clone()),
            "kind" => Cell::text(j.kind.clone()),
            "status" => Cell::text(j.status.clone()),
            _ => Cell::text(j.argv.iter().skip(1).map(|a| short_name(a)).collect::<Vec<_>>().join(" ")),
        }
    })
    .on_select(|s: &mut State, id: &str, _: &mut Tx| select(s, id))
    .zebra(true)
    .build(s, k);
    let mut c = col()
        .key("jobs")
        .grow(1.0)
        .shrink()
        .w(0.0)
        .h_full()
        .min_h(0.0)
        .padding(16.0)
        .gap(10.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(ui::title(k, "Jobs"))
                .child(ui::spacer())
                .child(Button::new("Refresh").variant(ButtonVariant::Ghost).on_press(|s: &mut State| load_jobs(s)).build(k).key("jobs-refresh")),
        )
        .children(l.jobs_error.iter().map(|e| ui::error(k, e)))
        .child(
            col().key("jobs-frame").w_full().h((rows.clamp(2, 6) as f32) * 32.0 + 40.0).radius(k.radius.md).border(1.0, k.c.border_weak).clip_rounded(k.radius.md).child(table.grow(1.0).min_h(0.0)),
        );
    let Some(id) = &l.selected else {
        return c.child(ui::faint(k, "Pick a job to see its output."));
    };
    let job = l.jobs.iter().find(|j| &j.id == id);
    let running = job.is_some_and(Job::running) && l.ended.is_none();
    let mut head = row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(ui::title(k, format!("Job {id}")))
        .child(ui::faint(k, job.map(|j| j.status.clone()).unwrap_or_default()))
        .child(ui::faint(k, l.stream.label()))
        .child(ui::spacer());
    if running {
        head = head.child(Button::new("Cancel").variant(ButtonVariant::Danger).on_press(|s: &mut State| cancel(s)).build(k).key("job-cancel"));
    }
    if let Some(end) = &l.ended {
        if end.kind == "run" {
            head = head.child(Button::new("Show in Runs").variant(ButtonVariant::Contrast).on_press(|s: &mut State| s.enter(Screen::Runs)).build(k).key("job-show-runs"));
        }
        head = head.child(text(format!("exit {}", end.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "–".into()))).font(k.ty.mono).color(k.c.text_muted));
    }
    c = c.child(head).child(
        col()
            .key("log-frame")
            .w_full()
            .grow(1.0)
            .min_h(160.0)
            .radius(k.radius.md)
            .border(1.0, k.c.border_weak)
            .clip_rounded(k.radius.md)
            .fill(k.c.bg_base)
            .child(LogView::new(|s: &State| &s.launcher.log).stick_bottom(true).line_numbers(true).build(s, k).grow(1.0).min_h(0.0)),
    );
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_run_form_becomes_a_job_request() {
        let mut s = State::new(None);
        assert!(run_request(&s).unwrap_err().contains("scenario"));
        s.launcher.picked.insert("fake-reviews".into(), true);
        s.launcher.models = rune::TextEdit::new("haiku-5-5, sonnet-5-5");
        let r = run_request(&s).unwrap();
        assert_eq!(r["scenarios"], json!(["fake-reviews"]));
        assert_eq!(r["models"], json!(["haiku-5-5", "sonnet-5-5"]));
        assert_eq!(r["epochs"], json!(2));
        assert_eq!(r["variants"], json!(["tampered", "control"]));
        s.launcher.epochs = rune::TextEdit::new("zero");
        assert!(run_request(&s).is_err());
    }
}
