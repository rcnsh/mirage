//! The app's jobs (eval runs, recordings and browser previews) as the screens show them: they have no
//! screen of their own, and the sidebar lists what is running ([`activity_row`]).

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::backend::jobs::{JobInfo, JobSpec, JobStatus};
use crate::bridge::{JobEvent, StreamState};
use crate::model::*;
use crate::screens::{environments, runs};
use crate::state::{Followed, Screen, State};
use crate::theme::space;
use crate::ui;
use rune::{El, col, row, text};
use rune_kit::{BadgeVariant, Kit};

pub fn load_jobs(s: &mut State) {
    s.net(
        |b| Ok::<_, String>(b.jobs()),
        |s, _, r| match r {
            Ok(jobs) => {
                let finished = ended_since(&s.jobs.jobs, &jobs);
                s.jobs.jobs = listed_with(&s.jobs.jobs, jobs);
                s.jobs.jobs_error = None;
                runs::refilter(s);
                if finished && matches!(s.screen, Screen::Runs | Screen::Environments) {
                    runs::load(s);
                }
            }
            Err(e) => s.jobs.jobs_error = Some(e),
        },
    );
}

/// The engine only lets finished jobs go, so a job going that a listing lacks started after the
/// listing was read, and dropping it would close its run's page.
fn listed_with(before: &[JobInfo], mut now: Vec<JobInfo>) -> Vec<JobInfo> {
    let newer: Vec<JobInfo> = before.iter().filter(|j| j.running() && !now.iter().any(|n| n.id == j.id)).cloned().collect();
    now.splice(0..0, newer);
    now
}

/// Compared job by job, so finished jobs the engine let go meanwhile can't hide one that ended.
fn ended_since(before: &[JobInfo], now: &[JobInfo]) -> bool {
    let ends = |j: &JobInfo| (j.running(), j.tasks.iter().map(|t| t.ended.is_some()).collect::<Vec<_>>());
    now.iter().any(|j| match before.iter().find(|b| b.id == j.id) {
        Some(b) => ends(b) != ends(j),
        None => !j.running() || j.tasks.iter().any(|t| t.ended.is_some()),
    })
}

pub fn add(s: &mut State, job: JobInfo) {
    if !s.jobs.jobs.iter().any(|j| j.id == job.id) {
        s.jobs.jobs.insert(0, job);
        runs::refilter(s);
    }
}

pub fn job<'a>(s: &'a State, id: &str) -> Option<&'a JobInfo> {
    s.jobs.jobs.iter().find(|j| j.id == id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Viewer {
    Run,
    Recording,
}

impl Viewer {
    fn of(self, s: &mut State) -> &mut Followed {
        match self {
            Viewer::Run => &mut s.runs.output,
            Viewer::Recording => &mut s.library.output,
        }
    }

    pub fn following(self, s: &State) -> Option<&str> {
        match self {
            Viewer::Run => s.runs.output.job.as_deref(),
            Viewer::Recording => s.library.output.job.as_deref(),
        }
    }
}

pub fn follow(s: &mut State, viewer: Viewer, id: &str) {
    if viewer.following(s) == Some(id) {
        return;
    }
    let f = viewer.of(s);
    f.job = Some(id.to_owned());
    f.log.clear();
    f.next = 0;
    f.stream = StreamState::Idle;
    let (generation, mine) = (f.generation.clone(), f.generation.fetch_add(1, Ordering::SeqCst) + 1);
    // Each viewer's own handlers, as the stream takes them: plain functions, so one per viewer.
    let on_event: fn(&mut State, JobEvent) = match viewer {
        Viewer::Run => |s, e| on_event(s, Viewer::Run, e),
        Viewer::Recording => |s, e| on_event(s, Viewer::Recording, e),
    };
    let on_state: fn(&mut State, StreamState) = match viewer {
        Viewer::Run => |s, st| s.runs.output.stream = st,
        Viewer::Recording => |s, st| s.library.output.stream = st,
    };
    if let Some(b) = &s.bridge {
        b.follow_job(id.to_owned(), generation, mine, on_event, on_state);
    }
}

pub fn unfollow(s: &mut State, viewer: Viewer) {
    let f = viewer.of(s);
    f.generation.fetch_add(1, Ordering::SeqCst);
    f.job = None;
    f.log.clear();
    f.next = 0;
    f.stream = StreamState::Idle;
}

fn on_event(s: &mut State, viewer: Viewer, event: JobEvent) {
    match event {
        JobEvent::Line(n, line) => {
            let f = viewer.of(s);
            if n < f.next {
                return; // a reconnect replays what we have
            }
            f.next = n + 1;
            f.log.push(&format!("{line}\n"));
        }
        JobEvent::End(job) => {
            if let Some(slot) = s.jobs.jobs.iter_mut().find(|x| x.id == job.id) {
                *slot = (*job).clone();
            }
            viewer.of(s).stream = StreamState::Idle;
            runs::refilter(s);
            runs::load(s);
            runs::refresh_open(s);
        }
    }
}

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

/// Runs lists the log folder in Settings, so logs that went to another folder say where they are
/// instead.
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
        [one] => runs::open_log(s, one),
        _ => runs::close(s),
    }
}

fn deleted(logs: &[PathBuf]) -> Option<&'static str> {
    // Only a log known to be missing: one that can't be read (a drive not mounted) goes on to
    // Runs, which says why.
    (!logs.is_empty() && logs.iter().all(|l| matches!(l.try_exists(), Ok(false)))).then_some(if logs.len() == 1 { "This run's log was deleted." } else { "This run's logs were deleted." })
}

fn elsewhere<'a>(logs: &'a [PathBuf], here: &Path) -> Option<&'a Path> {
    logs.iter().filter_map(|l| l.parent()).find(|p| *p != here)
}

pub fn subject(j: &JobInfo) -> String {
    let names: Vec<String> = j.spec.environments().iter().map(|p| p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned())).collect();
    if names.is_empty() { j.spec.kind().to_owned() } else { names.join(", ") }
}

pub fn about(j: &JobInfo) -> String {
    match &j.spec {
        JobSpec::Run(r) => {
            let models = r.models.iter().map(mirage_eval::Routed::short).collect::<Vec<_>>().join(", ");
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

pub fn summary_tone(k: &Kit, status: JobStatus) -> rune::Color {
    match status {
        JobStatus::Done => k.c.success.icon,
        JobStatus::Partial | JobStatus::Cancelled => k.c.warning.icon,
        JobStatus::Error => k.c.danger.icon,
        JobStatus::Running => ui::running(k),
    }
}

pub fn show(s: &mut State, id: &str) {
    let Some(j) = job(s, id).cloned() else { return };
    match &j.spec {
        JobSpec::Run(_) => {
            let task = (0..j.tasks.len()).find(|&i| j.task_going(i)).unwrap_or(0);
            s.enter(Screen::Runs);
            runs::open_job(s, &j.id, task);
        }
        JobSpec::Record { environment, .. } | JobSpec::Preview { environment, .. } => {
            let name = s.environments.iter().find(|r| Path::new(&r.path) == environment).map(|r| r.name.clone());
            s.enter(Screen::Environments);
            if let Some(name) = name {
                environments::open(s, &name);
            }
            if matches!(j.spec, JobSpec::Record { .. }) {
                follow(s, Viewer::Recording, &j.id);
            }
        }
    }
}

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

/// A job's row in the sidebar's Running section: each model's run of each environment with how
/// far it has got, or the one thing a recording or a browser is doing. A press goes to where the
/// job shows, its run's page or its environment.
pub fn activity_row(k: &Kit, j: &JobInfo) -> El {
    let line = |what: String, about: Option<String>, more: El| {
        let mut words = row().gap(space::XS).grow(1.0).shrink().min_w(0.0).child(text(what).font(k.ty.ui).color(k.c.text_muted).truncate().shrink());
        if let Some(about) = about {
            words = words.child(text(about).font(k.ty.ui).color(k.c.text_faint).truncate().shrink());
        }
        row().w_full().gap(space::S).items_center().child(words).child(more)
    };
    let id = j.id.clone();
    let mut r = col()
        .key(format!("activity-{}", j.id))
        .label(activity_item(j))
        .focusable(true)
        .press_on_return()
        .focus_ring(2.0, -2.0, k.c.border_focus)
        .focus_ring_radius(k.radius.md)
        .w_full()
        .px(space::S)
        .py(space::XS)
        .gap(space::XS)
        .radius(k.radius.md)
        .fill(k.c.bg_base)
        .on_press(move |s: &mut State| show(s, &id));
    match &j.spec {
        JobSpec::Run(_) if !j.tasks.is_empty() => {
            for t in &j.tasks {
                let (value, count) = match &t.totals {
                    Some(x) if x.total > 0 => (Some(x.finished as f32 / x.total as f32), format!("{}/{}", x.finished, x.total)),
                    Some(_) => (Some(0.0), "starting".to_owned()),
                    None => (Some(0.0), "waiting".to_owned()),
                };
                r = r.child(line(t.environment_name(), Some(mirage_model::names::short(&t.model).to_owned()), ui::faint(k, count)).a11y_hidden()).child(ui::progress(value).build(k).a11y_hidden());
            }
        }
        JobSpec::Run(_) => r = r.child(line(subject(j), None, ui::faint(k, "starting")).a11y_hidden()).child(ui::progress(Some(0.0)).build(k).a11y_hidden()),
        JobSpec::Record { .. } | JobSpec::Preview { .. } => r = r.child(line(activity_item(j), None, ui::spinner(k)).a11y_hidden()),
    }
    k.interactive_with(r, k.c.layer_01, k.c.layer_02)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::jobs::RunSpec;

    fn run(environments: &[&str]) -> RunSpec {
        RunSpec {
            profile: None,
            reasoning: Default::default(),
            judge_level: Default::default(),
            environments: environments.iter().map(Into::into).collect(),
            models: vec![mirage_eval::Routed::api("anthropic/claude-haiku-5-5")],
            epochs: 2,
            variants: vec![mirage_core::Variant::Tampered, mirage_core::Variant::Control],
            judge: mirage_eval::Routed::api("sonnet-5-5"),
            judge_reasoning: true,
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

    #[test]
    fn a_listing_from_before_a_start_keeps_the_job_started() {
        let started = JobInfo::new("new", JobSpec::Run(run(&["/x/a"])), String::new());
        let mut gone = JobInfo::new("gone", JobSpec::Run(run(&["/x/b"])), String::new());
        gone.status = JobStatus::Done;
        let kept = JobInfo::new("kept", JobSpec::Run(run(&["/x/c"])), String::new());
        let ids = |jobs: Vec<JobInfo>| jobs.into_iter().map(|j| j.id).collect::<Vec<_>>();
        assert_eq!(ids(listed_with(&[started, gone, kept.clone()], vec![kept])), ["new", "kept"]);
    }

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
