//! Jobs: every run, recording and browser preview the app started, and the selected one's output
//! live. Runs start from the Run sheet ([`crate::screens::run_sheet`]); a finished run opens in
//! Runs. A job's badge says how its work ended (`done`, `partial`, `error`, `cancelled`), and
//! its detail says what that rests on (`JobInfo::summary`): a run that scored nothing is an
//! error, one that scored some of its samples is partial.

use std::path::Path;
use std::sync::atomic::Ordering;

use rune::{El, col, row, text};
use rune_kit::{BadgeVariant, Button, ButtonVariant, Kit, LogView, Menu, MenuItem};
use serde_json::Value;

use crate::backend::jobs::JobSpec;
use crate::bridge::StreamState;
use crate::model::*;
use crate::screens::{run_sheet, runs};
use crate::state::{Screen, State};
use crate::ui;
use crate::ui::context::{self, Target, act, copy};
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
/// (a run of several environments or models writes one log each). Runs lists the log folder in
/// Settings, so a run whose logs went to another folder (the setting changed since) says where
/// they are instead.
pub fn open_run(s: &mut State, tx: &mut rune::Tx, logs: &[String]) {
    if let Some(here) = s.backend().map(|b| b.folders().logs)
        && let Some(away) = elsewhere(logs, &here)
    {
        s.show_notice(tx, format!("This run's logs are in {}, but Runs lists the log folder in Settings ({}). Set it back to open them here.", away.display(), here.display()));
        return;
    }
    let names: Vec<String> = logs.iter().map(|l| short_name(l).to_owned()).collect();
    s.enter(Screen::Runs);
    match names.as_slice() {
        [one] => runs::open(s, one),
        _ => s.runs.open = None,
    }
}

/// The folder of the first log not in `here` (the log folder Runs lists), compared as paths.
fn elsewhere<'a>(logs: &'a [String], here: &Path) -> Option<&'a Path> {
    logs.iter().filter_map(|l| Path::new(l).parent()).find(|p| *p != here)
}

/// The environments a job is about.
pub fn subject(j: &Job) -> String {
    let names: Vec<String> = j.spec.iter().flat_map(JobSpec::environments).map(|p| p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())).collect();
    if names.is_empty() { j.kind.clone() } else { names.join(", ") }
}

/// What else tells the job apart: a run's models and epochs, a preview's web.
fn about(j: &Job) -> String {
    match &j.spec {
        Some(JobSpec::Run(r)) => {
            let models = r.models.iter().map(|m| short_model(m).to_owned()).collect::<Vec<_>>().join(", ");
            format!("run · {models} · {} epoch{}", r.epochs, if r.epochs == 1 { "" } else { "s" })
        }
        Some(JobSpec::Preview { web, .. }) => format!("preview · {web} web"),
        _ => j.kind.clone(),
    }
}

fn status_badge(k: &Kit, status: &str) -> El {
    let variant = match status {
        "running" => BadgeVariant::Accent,
        "done" => BadgeVariant::Success,
        "partial" => BadgeVariant::Warning,
        "error" => BadgeVariant::Danger,
        _ => BadgeVariant::Subtle,
    };
    ui::badge(k, status.to_owned(), variant)
}

/// The colour of the dot beside a job's summary line: how much its ending needs a look.
fn summary_tone(k: &Kit, status: &str) -> rune::Color {
    match status {
        "done" => k.c.success.icon,
        "partial" | "cancelled" => k.c.warning.icon,
        "error" => k.c.danger.icon,
        _ => k.c.text_faint,
    }
}

pub fn view(s: &State, k: &Kit) -> El {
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
    ld.detail("job-detail", detail(s, k)).build(k)
}

/// A job's right-click menu: what its detail pane offers, plus running it again and copying its
/// command. `None` once the job has left the list.
pub fn menu(s: &State, id: &str, mut menu: Menu) -> Option<Menu> {
    let j = s.jobs.jobs.iter().find(|j| j.id == id)?;
    let open = j.id.clone();
    menu = menu.item(act("Show output", "job-show", move |s| select(s, &open)));
    if !j.running() && j.kind == "run" && !j.logs.is_empty() {
        let logs = j.logs.clone();
        let open = MenuItem::new(if logs.len() == 1 { "Open run" } else { "Open runs" }).key(context::key("job-open-run")).on_select_tx(move |s: &mut State, tx: &mut rune::Tx| {
            s.menu = None;
            open_run(s, tx, &logs)
        });
        menu = menu.item(open);
    }
    if let Some(JobSpec::Run(run)) = &j.spec {
        let run = run.clone();
        menu = menu.item(act("Run again…", "job-run-again", move |s| run_sheet::open_again(s, &run)));
    }
    if !j.command.is_empty() {
        menu = menu.separator().item(copy("Copy command", "job-copy-command", j.command.clone()));
    }
    menu = menu.item(copy("Copy job ID", "job-copy-id", j.id.clone()));
    if j.running() {
        let id = j.id.clone();
        menu = menu.separator().item(act("Cancel", "job-cancel", move |s| cancel(s, id.clone())).danger(true));
    }
    Some(menu)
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
                Button::new(if logs.len() == 1 { "Open run" } else { "Open runs" })
                    .variant(ButtonVariant::Contrast)
                    .on_press(move |s: &mut State, tx: &mut rune::Tx| open_run(s, tx, &logs))
                    .build(k)
                    .key("job-open-run"),
            );
        }
        head = head.child(text(format!("exit {}", j.exit_code.map(|c| c.to_string()).unwrap_or_else(|| "–".into()))).font(k.ty.mono).color(k.c.text_muted));
    }
    let mut view = col().key("job-view").w_full().h_full().min_h(0.0).padding(16.0).gap(10.0).child(head);
    // How it ended, in a line: what a partial or failed run fell short by.
    if let Some(j) = job.filter(|j| !j.running())
        && let Some(summary) = &j.summary
    {
        view = view.child(
            row()
                .key("job-summary")
                .w_full()
                .gap(8.0)
                .items_center()
                .child(ui::dot(summary_tone(k, &j.status)).a11y_hidden())
                .child(ui::muted(k, ui::sentence(summary)).wrap().grow(1.0).shrink().w(0.0)),
        );
    }
    view.child(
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
    use crate::backend::jobs::RunSpec;

    fn run(environments: &[&str]) -> RunSpec {
        RunSpec {
            environments: environments.iter().map(Into::into).collect(),
            models: vec!["anthropic/claude-haiku-5-5".into()],
            epochs: 2,
            variants: vec!["tampered".into(), "control".into()],
            judge: "sonnet-5-5".into(),
            live: true,
            max_connections: 4,
            snapshot_dir: "/s".into(),
            log_dir: "/l".into(),
        }
    }

    #[test]
    fn a_job_names_its_environments_and_models() {
        let job = Job { kind: "run".into(), spec: Some(JobSpec::Run(run(&["/x/a", "/x/b"]))), ..Job::default() };
        assert_eq!(subject(&job), "a, b");
        assert_eq!(about(&job), "run · haiku-5-5 · 2 epochs");
        let preview = Job { kind: "preview".into(), spec: Some(JobSpec::Preview { environment: "/x/a".into(), web: "control".into(), snapshot_dir: "/s".into(), live: true }), ..Job::default() };
        assert_eq!(subject(&preview), "a");
        assert_eq!(about(&preview), "preview · control web");
    }

    #[test]
    fn a_run_whose_log_folder_moved_says_where_its_logs_are() {
        let logs = vec!["/data/logs/a.eval".to_owned()];
        assert_eq!(elsewhere(&logs, Path::new("/data/logs")), None);
        assert_eq!(elsewhere(&logs, Path::new("/data/logs/")), None, "a trailing separator is the same folder");
        assert_eq!(elsewhere(&logs, Path::new("/elsewhere")), Some(Path::new("/data/logs")));
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_log_folder_matches_with_either_separator() {
        let logs = vec![r"C:\Users\me\logs\a.eval".to_owned()];
        assert_eq!(elsewhere(&logs, Path::new(r"C:\Users\me\logs")), None);
        assert_eq!(elsewhere(&logs, Path::new("C:/Users/me/logs")), None);
    }

    #[test]
    fn a_job_reads_back_as_the_engine_wrote_it() {
        let jobs = crate::backend::jobs::Jobs::default();
        let spec = JobSpec::Run(run(&["/x/My Envs/a"]));
        let command = spec.command("mirage", mirage_gateway::clientenv::Shell::Posix);
        let (id, _) = jobs.create(spec.clone(), command.clone());
        jobs.set_logs(&id, vec!["/l/2026-12-15T11-02-40_mirage.eval".into()]);
        let job: Job = parse("job", jobs.get(&id).unwrap()).unwrap();
        assert_eq!(job.spec, Some(spec));
        assert_eq!(job.command, command);
        assert_eq!(job.logs, ["/l/2026-12-15T11-02-40_mirage.eval"]);
    }
}
