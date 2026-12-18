//! The app's jobs (eval runs, recordings and browser previews) as the screens show them. There is
//! no screen of their own: a run's environments on its models are rows on Runs, and its page there
//! has its output ([`crate::screens::runs`]); a recording and a preview show on their environment
//! ([`crate::screens::environments`]); the top bar counts what is running and lists it
//! ([`activity`]). A job's badge says how its work ended (`done`, `partial`, `error`,
//! `cancelled`), and its summary what that rests on (`JobInfo::summary`): a run that scored nothing
//! is an error, one that scored some of its samples is partial.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::backend::jobs::{JobInfo, JobSpec, JobStatus};
use crate::bridge::{JobEvent, StreamState};
use crate::model::*;
use crate::screens::{environments, run_sheet, runs};
use crate::state::{Screen, State};
use crate::ui;
use crate::ui::context::{act, copy};
use mirage_model::names;
use rune::El;
use rune_kit::{BadgeVariant, Button, ButtonVariant, Kit, Menu, MenuItem};

pub fn load_jobs(s: &mut State) {
    s.net(
        |b| Ok::<_, String>(b.jobs()),
        |s, _, r| match r {
            Ok(jobs) => {
                let finished = ended_since(&s.jobs.jobs, &jobs);
                s.jobs.jobs = jobs;
                s.jobs.jobs_error = None;
                // With nothing left running the top bar's list has no button to hang from, so it mustn't
                // come back open with the next job.
                if activity_line(s).is_none() {
                    s.activity = Default::default();
                }
                runs::refilter(s);
                if finished && matches!(s.screen, Screen::Runs | Screen::Environments) {
                    runs::load(s);
                }
            }
            Err(e) => s.jobs.jobs_error = Some(e),
        },
    );
}

/// Whether a job or one of a run's environments has ended between `before` and `now` (a job
/// listed only now that has ended counts): its log is finished, so Runs reads the folder again
/// to list it with the rest. Compared job by job, so finished jobs the engine let go meanwhile
/// can't hide one that ended.
fn ended_since(before: &[JobInfo], now: &[JobInfo]) -> bool {
    let ends = |j: &JobInfo| (j.running(), j.tasks.iter().map(|t| t.ended.is_some()).collect::<Vec<_>>());
    now.iter().any(|j| match before.iter().find(|b| b.id == j.id) {
        Some(b) => ends(b) != ends(j),
        None => !j.running() || j.tasks.iter().any(|t| t.ended.is_some()),
    })
}

/// Lists a job the engine just started, unless a refresh already listed it.
pub fn add(s: &mut State, job: JobInfo) {
    if !s.jobs.jobs.iter().any(|j| j.id == job.id) {
        s.jobs.jobs.insert(0, job);
        runs::refilter(s);
    }
}

/// The listed job `id`.
pub fn job<'a>(s: &'a State, id: &str) -> Option<&'a JobInfo> {
    s.jobs.jobs.iter().find(|j| j.id == id)
}

/// Follows job `id`'s output into `s.jobs.log`, from its first line, unless it is the one followed.
pub fn follow(s: &mut State, id: &str) {
    if s.jobs.selected.as_deref() == Some(id) {
        return;
    }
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
            runs::refilter(s);
            runs::load(s);
            // A run's page open on it reads its finished log.
            runs::refresh_open(s);
        }
    }
}

/// What cancelling job `j` says: a plan of several environments or models stops every run of it.
pub fn cancel_label(j: &JobInfo) -> String {
    if j.tasks.len() > 1 { format!("Cancel all {} runs", j.tasks.len()) } else { "Cancel".to_owned() }
}

pub fn cancel(s: &mut State, id: String) {
    s.net(
        move |b| b.cancel_job(&id),
        |s, tx, r| match r {
            Ok(_) => load_jobs(s),
            Err(e) => s.show_notice(tx, e),
        },
    );
}

/// The run behind `logs` (a finished run job's, or a judged chat's export), in Runs: its page for
/// one log, else the list (a run of several environments or models writes one log each). Runs
/// lists the log folder in Settings, so logs that went to another folder (the setting changed
/// since) say where they are instead, and logs deleted since say so.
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
        _ => runs::close(s),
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
pub fn about(j: &JobInfo) -> String {
    match &j.spec {
        JobSpec::Run(r) => {
            let models = r.models.iter().map(|m| names::short(m).to_owned()).collect::<Vec<_>>().join(", ");
            format!("run · {models} · {} epoch{}", r.epochs, if r.epochs == 1 { "" } else { "s" })
        }
        JobSpec::Preview { web, .. } => format!("browser · {web} web"),
        JobSpec::Record { .. } => "recording".to_owned(),
    }
}

pub fn status_badge(k: &Kit, status: JobStatus) -> El {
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
pub fn summary_tone(k: &Kit, status: JobStatus) -> rune::Color {
    match status {
        JobStatus::Done => k.c.success.icon,
        JobStatus::Partial | JobStatus::Cancelled => k.c.warning.icon,
        JobStatus::Error => k.c.danger.icon,
        JobStatus::Running => k.c.text_faint,
    }
}

/// A running run's right-click menu on Runs (task `task` of job `id`): open that row's page, run
/// the plan again, copy its command or the job's id, cancel it. `None` once the job has left the
/// list.
pub fn menu(s: &State, id: &str, task: usize, mut menu: Menu) -> Option<Menu> {
    let j = job(s, id)?;
    let open = j.id.clone();
    menu = menu.item(act("Open", "job-open", move |s| runs::open_task(s, &open, task)));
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
        menu = menu.separator().item(act(&cancel_label(j), "job-cancel", move |s| cancel(s, id.clone())).danger(true));
    }
    Some(menu)
}

/// Shows job `id` where it lives: a run's page on Runs (its first environment still to end, else
/// its first), a recording or a preview on its environment.
pub fn show(s: &mut State, id: &str) {
    let Some(j) = job(s, id).cloned() else { return };
    match &j.spec {
        JobSpec::Run(_) => {
            let task = (0..j.tasks.len()).find(|&i| j.task_going(i)).unwrap_or(0);
            s.enter(Screen::Runs);
            runs::open_task(s, &j.id, task);
        }
        JobSpec::Record { environment, .. } | JobSpec::Preview { environment, .. } => {
            let name = s.environments.iter().find(|r| Path::new(&r.path) == environment).map(|r| r.name.clone());
            s.enter(Screen::Environments);
            if let Some(name) = name {
                environments::open(s, &name);
            }
            if matches!(j.spec, JobSpec::Record { .. }) {
                s.library.output_job = Some(j.id.clone());
                follow(s, &j.id);
            }
        }
    }
}

/// What the top bar counts: the runs, recordings and browsers going, in a line ("1 run · 1
/// recording"); `None` when nothing is.
pub fn activity_line(s: &State) -> Option<String> {
    let count = |kind: &str| s.jobs.jobs.iter().filter(|j| j.running() && j.spec.kind() == kind).count();
    let plural = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let parts: Vec<String> = [("run", "run", "runs"), ("record", "recording", "recordings"), ("preview", "browser", "browsers")]
        .iter()
        .map(|(kind, one, many)| (count(kind), one, many))
        .filter(|(n, _, _)| *n > 0)
        .map(|(n, one, many)| plural(n, one, many))
        .collect();
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// What a running job reads as in the top bar's list.
fn activity_item(j: &JobInfo) -> String {
    match &j.spec {
        JobSpec::Run(_) => {
            let (done, total) = j.tasks.iter().filter_map(|t| t.totals.as_ref()).fold((0, 0), |(d, n), t| (d + t.finished, n + t.total));
            let progress = if total == 0 { "starting".to_owned() } else { format!("{done} of {total} samples") };
            format!("{} · {} · {progress}", subject(j), about(j).trim_start_matches("run · "))
        }
        JobSpec::Record { .. } => format!("Recording {}", subject(j)),
        JobSpec::Preview { web, .. } => format!("Browser on {}'s {web} web", subject(j)),
    }
}

/// The top bar's count of what is running, a button that lists it; each entry goes to where it
/// shows. Nothing when nothing runs.
pub fn activity(s: &State, k: &Kit, layer: &mut Vec<El>) -> Option<El> {
    let line = activity_line(s)?;
    let trigger = Button::new(line.clone()).variant(ButtonVariant::Neutral).help("What's running").build(k).label(format!("Running: {line}"));
    let mut menu = Menu::new("activity").trigger(trigger).open_state(&s.activity, |s: &mut State| &mut s.activity);
    for j in s.jobs.jobs.iter().filter(|j| j.running()) {
        let id = j.id.clone();
        menu = menu.item(MenuItem::new(activity_item(j)).key(format!("activity-{}", j.id)).on_select(move |s: &mut State| {
            s.activity = Default::default();
            show(s, &id);
        }));
    }
    // Keyed by the menu: `activity-trigger` is the button, which the list is anchored to.
    Some(menu.build(k, layer))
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
        assert_eq!(activity_item(&job), "a, b · haiku-5-5 · 2 epochs · starting");
        let preview = JobInfo::new("j2", JobSpec::Preview { environment: "/x/a".into(), web: mirage_core::Variant::Control, snapshot_dir: "/s".into(), live: true }, String::new());
        assert_eq!(subject(&preview), "a");
        assert_eq!(about(&preview), "browser · control web");
        assert_eq!(activity_item(&preview), "Browser on a's control web");
    }

    /// A run that ends is noticed even when, in the same refresh, the engine lets go of an older
    /// finished one: the list is read again either way.
    #[test]
    fn an_ending_is_noticed_job_by_job() {
        let going = JobInfo::new("new", JobSpec::Run(run(&["/x/a"])), String::new());
        let mut old = JobInfo::new("old", JobSpec::Run(run(&["/x/b"])), String::new());
        old.status = JobStatus::Done;
        old.tasks[0].ended = Some(mirage_eval::RunStatus::Success);
        let mut ended = going.clone();
        ended.status = JobStatus::Done;
        ended.tasks[0].ended = Some(mirage_eval::RunStatus::Success);
        assert!(ended_since(&[going.clone(), old.clone()], std::slice::from_ref(&ended)), "the old one dropped as the new one ended");
        assert!(!ended_since(&[going.clone(), old], std::slice::from_ref(&going)), "a job let go is no ending");
        assert!(ended_since(&[], &[ended]), "one listed only once it ended");
    }

    /// The top bar counts what is running by kind, and nothing once nothing runs.
    #[test]
    fn the_top_bar_counts_what_is_running() {
        let mut s = State::new(None);
        assert_eq!(activity_line(&s), None);
        let record = |id: &str| JobInfo::new(id, JobSpec::Record { environment: "/x/a".into(), snapshot_dir: "/s".into() }, String::new());
        let mut done = JobInfo::new("j0", JobSpec::Run(run(&["/x/a"])), String::new());
        done.status = JobStatus::Done;
        s.jobs.jobs = vec![JobInfo::new("j1", JobSpec::Run(run(&["/x/a"])), String::new()), record("j2"), record("j3"), done];
        assert_eq!(activity_line(&s).as_deref(), Some("1 run · 2 recordings"));
        for j in &mut s.jobs.jobs {
            j.status = JobStatus::Cancelled;
        }
        assert_eq!(activity_line(&s), None);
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
