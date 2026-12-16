//! Jobs: every run, recording and browser preview the app started, and the selected one's output
//! live. Runs start from the Run sheet ([`crate::screens::run_sheet`]); a finished run opens in
//! Runs.

use std::sync::atomic::Ordering;

use rune::{El, col, row, text};
use rune_kit::{BadgeVariant, Button, ButtonVariant, Kit, LogView, Menu};
use serde_json::Value;

use crate::bridge::StreamState;
use crate::model::*;
use crate::screens::{run_sheet, runs};
use crate::state::{Screen, State};
use crate::ui;
use crate::ui::context::{Target, act, copy};
use crate::ui::list_detail::{Item, ListDetail};

pub fn load_jobs(s: &mut State) {
    s.net(
        |b| parse::<Vec<Job>>("jobs", b.jobs()),
        |s, _, r| match r {
            Ok(jobs) => {
                s.jobs.jobs = jobs;
                s.jobs.jobs_error = None;
            }
            Err(e) => s.jobs.jobs_error = Some(e),
        },
    );
}

/// Goes to the Jobs screen with `job` selected (one just started elsewhere).
pub fn show(s: &mut State, job: Job) {
    let id = job.id.clone();
    add(s, job);
    s.enter(Screen::Jobs);
    select(s, &id);
}

/// Lists a job the engine just started, unless a refresh already listed it.
pub fn add(s: &mut State, job: Job) {
    if !s.jobs.jobs.iter().any(|j| j.id == job.id) {
        s.jobs.jobs.insert(0, job);
    }
}

/// Goes to the Jobs screen with the job `id` selected.
pub fn show_id(s: &mut State, id: &str) {
    s.enter(Screen::Jobs);
    select(s, id);
}

pub fn select(s: &mut State, id: &str) {
    s.jobs.selected = Some(id.to_owned());
    s.jobs.log.clear();
    s.jobs.log_next = 0;
    s.jobs.ended = None;
    let mine = s.jobs.stream_gen.fetch_add(1, Ordering::SeqCst) + 1;
    if let Some(b) = &s.bridge {
        b.follow_job(id.to_owned(), s.jobs.stream_gen.clone(), mine, on_event, |s, st| s.jobs.stream = st);
    }
}

fn on_event(s: &mut State, event: &str, data: Value) {
    match event {
        "line" => {
            let n = data.get("n").and_then(Value::as_u64).unwrap_or(s.jobs.log_next);
            if n < s.jobs.log_next {
                return; // a reconnect replays what we have
            }
            s.jobs.log_next = n + 1;
            if let Some(line) = data.get("line").and_then(Value::as_str) {
                s.jobs.log.push(&format!("{line}\n"));
            }
        }
        "end" => {
            if let Some(job) = data.get("job").cloned().and_then(|j| parse::<Job>("job", j).ok()) {
                if let Some(slot) = s.jobs.jobs.iter_mut().find(|x| x.id == job.id) {
                    *slot = job.clone();
                }
                s.jobs.ended = Some(job);
            }
            s.jobs.stream = StreamState::Idle;
        }
        _ => {}
    }
}

fn cancel(s: &mut State, id: String) {
    s.net(
        move |b| b.cancel_job(&id),
        |s, tx, r| match r {
            Ok(_) => load_jobs(s),
            Err(e) => s.show_notice(tx, e),
        },
    );
}

/// The run a finished run job wrote, in Runs: its detail when it wrote one log, else the list
/// (a run of several environments or models writes one log each).
pub fn open_run(s: &mut State, logs: &[String]) {
    s.enter(Screen::Runs);
    match logs {
        [one] => runs::open(s, one),
        _ => s.runs.open = None,
    }
}

/// The environments a job is about, from its command line.
pub fn subject(j: &Job) -> String {
    let names: Vec<&str> = j.argv.iter().skip(2).take_while(|a| !a.starts_with('-')).map(|a| short_name(a)).collect();
    if names.is_empty() { j.argv.iter().skip(1).map(|a| short_name(a)).collect::<Vec<_>>().join(" ") } else { names.join(", ") }
}

/// What else tells the job apart: a run's models and epochs, a preview's web.
fn about(j: &Job) -> String {
    let after = |flag: &str| j.argv.iter().position(|a| a == flag).and_then(|i| j.argv.get(i + 1)).cloned();
    match j.kind.as_str() {
        "run" => {
            let models = after("-m").map(|m| m.split(',').map(|m| short_model(m).to_owned()).collect::<Vec<_>>().join(", ")).unwrap_or_default();
            let epochs = after("--epochs").map(|e| format!(" · {e} epoch{}", if e == "1" { "" } else { "s" })).unwrap_or_default();
            format!("run · {models}{epochs}")
        }
        "preview" => format!("preview · {} web", if j.argv.iter().any(|a| a == "--control") { "control" } else { "tampered" }),
        other => other.to_owned(),
    }
}

fn status_badge(k: &Kit, status: &str) -> El {
    let variant = match status {
        "running" => BadgeVariant::Accent,
        "done" => BadgeVariant::Success,
        "error" => BadgeVariant::Danger,
        _ => BadgeVariant::Subtle,
    };
    ui::badge(k, status.to_owned(), variant)
}

pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let l = &s.jobs;
    let mut ld =
        ListDetail::new("jobs", "job-list").title("Jobs").new_action("jobs-new", |s: &mut State| run_sheet::open(s, None)).new_label("New run…").empty("No jobs yet.").selected(l.selected.as_deref());
    if let Some(e) = &l.jobs_error {
        ld = ld.notice(ui::error(k, e));
    }
    for j in &l.jobs {
        let (id, target) = (j.id.clone(), Target::Job(j.id.clone()));
        ld = ld.item(
            Item::new(j.id.clone(), format!("job-{}", j.id), subject(j)).secondary(k, about(j)).trailing(status_badge(k, &j.status)).on_select(move |s: &mut State| select(s, &id)).menu_on(target),
        );
    }
    ld.detail("job-detail", detail(s, k)).build(k, layer)
}

/// A job's right-click menu: what its detail pane offers, plus running it again and copying its
/// command. `None` once the job has left the list.
pub fn menu(s: &State, id: &str, mut menu: Menu) -> Option<Menu> {
    let j = s.jobs.jobs.iter().find(|j| j.id == id)?;
    let open = j.id.clone();
    menu = menu.item(act("Show output", "job-show", move |s| select(s, &open)));
    if !j.running() && j.kind == "run" && !j.logs.is_empty() {
        let logs = j.logs.clone();
        menu = menu.item(act(if logs.len() == 1 { "Open run" } else { "Open runs" }, "job-open-run", move |s| open_run(s, &logs)));
    }
    if j.kind == "run" {
        let argv = j.argv.clone();
        menu = menu.item(act("Run again…", "job-run-again", move |s| run_sheet::open_again(s, &argv)));
    }
    menu = menu.separator().item(copy("Copy command", "job-copy-command", command_line(&j.argv))).item(copy("Copy job ID", "job-copy-id", j.id.clone()));
    if j.running() {
        let id = j.id.clone();
        menu = menu.separator().item(act("Cancel", "job-cancel-menu", move |s| cancel(s, id.clone())).danger(true));
    }
    Some(menu)
}

/// `argv` as one line a shell runs as it is: words with anything but safe characters single-quoted.
fn command_line(argv: &[String]) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "-_./,:=@+%".contains(c);
    argv.iter().map(|a| if !a.is_empty() && a.chars().all(safe) { a.clone() } else { format!("'{}'", a.replace('\'', "'\\''")) }).collect::<Vec<_>>().join(" ")
}

fn detail(s: &State, k: &Kit) -> El {
    let l = &s.jobs;
    let Some(id) = &l.selected else {
        let mut empty = col().key("jobs-empty").w_full().h_full().center().padding(24.0).gap(10.0);
        if l.jobs.is_empty() {
            empty = empty
                .child(ui::title(k, "No jobs yet"))
                .child(ui::muted(k, "Runs, recordings and previews show here with their output as they go.").wrap().max_w(420.0))
                .child(Button::new("New run…").variant(ButtonVariant::Contrast).on_press(|s: &mut State| run_sheet::open(s, None)).build(k).key("jobs-empty-new"));
        } else {
            empty = empty.child(ui::muted(k, "Pick a job on the left to see its output."));
        }
        return empty;
    };
    let listed = l.jobs.iter().find(|j| &j.id == id);
    // The end event carries the job as it ended; the list catches up on its next refresh.
    let job = l.ended.as_ref().filter(|e| &e.id == id).or(listed);
    let running = job.is_some_and(Job::running);
    let mut head = row()
        .key("job-head")
        .w_full()
        .gap(8.0)
        .items_center()
        .child(
            col()
                .gap(2.0)
                .grow(1.0)
                .shrink()
                .w(0.0)
                .child(ui::title(k, job.map(subject).unwrap_or_else(|| format!("Job {id}"))).truncate())
                .child(ui::faint(k, job.map(about).unwrap_or_default()).truncate()),
        )
        .children(job.map(|j| status_badge(k, &j.status)))
        .child(ui::faint(k, l.stream.label()));
    if running {
        head = head.child(
            Button::new("Cancel")
                .variant(ButtonVariant::Danger)
                .on_press(|s: &mut State| {
                    if let Some(id) = s.jobs.selected.clone() {
                        cancel(s, id)
                    }
                })
                .build(k)
                .key("job-cancel"),
        );
    }
    if let Some(j) = job.filter(|j| !j.running()) {
        if j.kind == "run" && !j.logs.is_empty() {
            let logs = j.logs.clone();
            head = head.child(
                Button::new(if logs.len() == 1 { "Open run" } else { "Open runs" }).variant(ButtonVariant::Contrast).on_press(move |s: &mut State| open_run(s, &logs)).build(k).key("job-open-run"),
            );
        }
        head = head.child(text(format!("exit {}", j.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "–".into()))).font(k.ty.mono).color(k.c.text_muted));
    }
    col().key("job-view").w_full().h_full().min_h(0.0).padding(16.0).gap(10.0).child(head).child(
        col()
            .key("log-frame")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .radius(k.radius.md)
            .border(1.0, k.c.border_weak)
            .clip_rounded(k.radius.md)
            .fill(k.c.bg_base)
            .child(LogView::new(|s: &State| &s.jobs.log).stick_bottom(true).line_numbers(true).build(s, k).grow(1.0).min_h(0.0)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_names_its_environments_and_models() {
        let argv = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let run = Job { kind: "run".into(), argv: argv(&["mirage", "run", "/x/a", "/x/b", "-m", "anthropic/claude-haiku-5-5", "--epochs", "2"]), ..Job::default() };
        assert_eq!(subject(&run), "a, b");
        assert_eq!(about(&run), "run · haiku-5-5 · 2 epochs");
        let preview = Job { kind: "preview".into(), argv: argv(&["mirage", "preview", "/x/a", "--control"]), ..Job::default() };
        assert_eq!(subject(&preview), "a");
        assert_eq!(about(&preview), "preview · control web");
    }

    #[test]
    fn a_job_copies_as_a_command_a_shell_runs() {
        let argv = ["mirage", "run", "/Users/me/My Envs/a", "-m", "haiku-5-5", "--judge", "it's"].map(str::to_owned);
        assert_eq!(command_line(&argv), "mirage run '/Users/me/My Envs/a' -m haiku-5-5 --judge 'it'\\''s'");
    }
}
