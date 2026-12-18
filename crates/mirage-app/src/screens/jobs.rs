//! Jobs: every run, recording and browser preview the app started, and the selected one's output
//! live. Runs start from the Run sheet ([`crate::screens::run_sheet`]); a finished run opens in
//! Runs. A job's badge says how its work ended (`done`, `partial`, `error`, `cancelled`), and
//! its detail says what that rests on (`JobInfo::summary`): a run that scored nothing is an
//! error, one that scored some of its samples is partial.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::backend::jobs::{JobInfo, JobSpec, JobStatus};
use crate::bridge::{JobEvent, StreamState};
use crate::model::*;
use crate::screens::{run_sheet, runs};
use crate::state::{Screen, State};
use crate::ui;
use crate::ui::context::{self, Target, act, copy};
use crate::ui::list_detail::{Item, ListDetail};
use mirage_model::names;
use rune::{El, col, row, text};
use rune_kit::{BadgeVariant, Button, ButtonVariant, Kit, LogView, Menu, MenuItem};

pub fn load_jobs(s: &mut State) {
    s.net(
        |b| Ok::<_, String>(b.jobs()),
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
pub fn show(s: &mut State, job: JobInfo) {
    let id = job.id.clone();
    add(s, job);
    s.enter(Screen::Jobs);
    select(s, &id);
}

/// Lists a job the engine just started, unless a refresh already listed it.
pub fn add(s: &mut State, job: JobInfo) {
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

fn on_event(s: &mut State, event: JobEvent) {
    match event {
        JobEvent::Line(n, line) => {
            if n < s.jobs.log_next {
                return; // a reconnect replays what we have
            }
            s.jobs.log_next = n + 1;
            s.jobs.log.push(&format!("{line}\n"));
        }
        JobEvent::End(job) => {
            if let Some(slot) = s.jobs.jobs.iter_mut().find(|x| x.id == job.id) {
                *slot = (*job).clone();
            }
            s.jobs.ended = Some(*job);
            s.jobs.stream = StreamState::Idle;
        }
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

/// The run behind `logs` (a finished run job's, or a judged chat's export), in Runs: its detail
/// for one log, else the list (a run of several environments or models writes one log each).
/// Runs lists the log folder in Settings, so logs that went to another folder (the setting
/// changed since) say where they are instead, and logs deleted since say so.
pub fn open_run(s: &mut State, tx: &mut rune::Tx, logs: &[PathBuf]) {
    if s.backend().is_some()
        && let Some(gone) = deleted(logs)
    {
        s.show_notice(tx, gone);
        return;
    }
    if let Some(here) = s.backend().map(|b| b.folders().logs)
        && let Some(away) = elsewhere(logs, &here)
    {
        s.show_notice(tx, format!("This run's logs are in {}, but Runs lists the log folder in Settings ({}). Set it back to open them here.", away.display(), here.display()));
        return;
    }
    let names: Vec<String> = logs.iter().map(|l| short_name(&l.to_string_lossy()).to_owned()).collect();
    s.enter(Screen::Runs);
    match names.as_slice() {
        [one] => runs::open(s, one),
        _ => s.runs.open = None,
    }
}

/// What to say when every one of `logs` is gone from disk (deleted on Runs, or by hand), so Open
/// run doesn't land on a log that isn't there.
fn deleted(logs: &[PathBuf]) -> Option<&'static str> {
    // Only a log known to be missing: one that can't be read (a drive not mounted) goes on to
    // Runs, which says why.
    (!logs.is_empty() && logs.iter().all(|l| matches!(l.try_exists(), Ok(false)))).then_some(if logs.len() == 1 { "This run's log was deleted." } else { "This run's logs were deleted." })
}

/// The folder of the first log not in `here` (the log folder Runs lists), compared as paths.
fn elsewhere<'a>(logs: &'a [PathBuf], here: &Path) -> Option<&'a Path> {
    logs.iter().filter_map(|l| l.parent()).find(|p| *p != here)
}

/// The environments a job is about.
pub fn subject(j: &JobInfo) -> String {
    let names: Vec<String> = j.spec.environments().iter().map(|p| p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())).collect();
    if names.is_empty() { j.spec.kind().to_owned() } else { names.join(", ") }
}

/// What else tells the job apart: a run's models and epochs, a preview's web.
fn about(j: &JobInfo) -> String {
    match &j.spec {
        JobSpec::Run(r) => {
            let models = r.models.iter().map(|m| names::short(m).to_owned()).collect::<Vec<_>>().join(", ");
            format!("run · {models} · {} epoch{}", r.epochs, if r.epochs == 1 { "" } else { "s" })
        }
        JobSpec::Preview { web, .. } => format!("preview · {web} web"),
        JobSpec::Record { .. } => j.spec.kind().to_owned(),
    }
}

fn status_badge(k: &Kit, status: JobStatus) -> El {
    let variant = match status {
        JobStatus::Running => BadgeVariant::Accent,
        JobStatus::Done => BadgeVariant::Success,
        JobStatus::Partial => BadgeVariant::Warning,
        JobStatus::Error => BadgeVariant::Danger,
        JobStatus::Cancelled => BadgeVariant::Subtle,
    };
    ui::badge(k, status.as_str(), variant)
}

/// The colour of the dot beside a job's summary line: how much its ending needs a look.
fn summary_tone(k: &Kit, status: JobStatus) -> rune::Color {
    match status {
        JobStatus::Done => k.c.success.icon,
        JobStatus::Partial | JobStatus::Cancelled => k.c.warning.icon,
        JobStatus::Error => k.c.danger.icon,
        JobStatus::Running => k.c.text_faint,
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
            Item::new(j.id.clone(), format!("job-{}", j.id), subject(j)).secondary(k, about(j)).trailing(status_badge(k, j.status)).on_select(move |s: &mut State| select(s, &id)).menu_on(target),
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
    if !j.running() && matches!(j.spec, JobSpec::Run(_)) && !j.logs.is_empty() {
        let logs = j.logs.clone();
        let open = MenuItem::new(if logs.len() == 1 { "Open run" } else { "Open runs" }).key(context::key("job-open-run")).on_select_tx(move |s: &mut State, tx: &mut rune::Tx| {
            s.menu = None;
            open_run(s, tx, &logs)
        });
        menu = menu.item(open);
    }
    if let JobSpec::Run(run) = &j.spec {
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
    let running = job.is_some_and(JobInfo::running);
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
        .children(job.map(|j| status_badge(k, j.status)))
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
        if matches!(j.spec, JobSpec::Run(_)) && !j.logs.is_empty() {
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
                .child(ui::dot(summary_tone(k, j.status)).a11y_hidden())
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
            engines: vec![mirage_eval::judges::JudgeEngine::Api],
            epochs: 2,
            variants: vec![mirage_core::Variant::Tampered, mirage_core::Variant::Control],
            judge: "sonnet-5-5".into(),
            judge_engine: mirage_eval::judges::JudgeEngine::Api,
            live: true,
            max_connections: 4,
            snapshot_dir: "/s".into(),
            log_dir: "/l".into(),
        }
    }

    #[test]
    fn open_run_says_a_log_was_deleted_only_when_every_one_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let (kept, gone) = (dir.path().join("kept.eval"), dir.path().join("gone.eval"));
        std::fs::write(&kept, "").unwrap();
        assert_eq!(deleted(std::slice::from_ref(&gone)), Some("This run's log was deleted."));
        assert_eq!(deleted(&[gone.clone(), dir.path().join("also.eval")]), Some("This run's logs were deleted."));
        assert_eq!(deleted(&[kept.clone(), gone]), None, "the rest still open in Runs");
        assert_eq!(deleted(&[kept]), None);
        assert_eq!(deleted(&[]), None);
    }

    #[test]
    fn a_job_names_its_environments_and_models() {
        let job = JobInfo::new("j1", JobSpec::Run(run(&["/x/a", "/x/b"])), String::new());
        assert_eq!(subject(&job), "a, b");
        assert_eq!(about(&job), "run · haiku-5-5 · 2 epochs");
        let preview = JobInfo::new("j2", JobSpec::Preview { environment: "/x/a".into(), web: mirage_core::Variant::Control, snapshot_dir: "/s".into(), live: true }, String::new());
        assert_eq!(subject(&preview), "a");
        assert_eq!(about(&preview), "preview · control web");
    }

    #[test]
    fn a_run_whose_log_folder_moved_says_where_its_logs_are() {
        let logs = vec![PathBuf::from("/data/logs/a.eval")];
        assert_eq!(elsewhere(&logs, Path::new("/data/logs")), None);
        assert_eq!(elsewhere(&logs, Path::new("/data/logs/")), None, "a trailing separator is the same folder");
        assert_eq!(elsewhere(&logs, Path::new("/elsewhere")), Some(Path::new("/data/logs")));
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_log_folder_matches_with_either_separator() {
        let logs = vec![PathBuf::from(r"C:\Users\me\logs\a.eval")];
        assert_eq!(elsewhere(&logs, Path::new(r"C:\Users\me\logs")), None);
        assert_eq!(elsewhere(&logs, Path::new("C:/Users/me/logs")), None);
    }
}
