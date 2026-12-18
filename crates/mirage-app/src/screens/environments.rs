//! Environments: the library. Edit an environment's YAML, see its problems, and preview each page on both webs.

use rune::{El, ScrollSpec, Tx, col, row, text};
use rune_kit::diff::{DiffMode, DiffState, DiffView, FileDiff};
use rune_kit::{BadgeVariant, Button, ButtonVariant, CodeEditor, Kit, Markdown, Menu, Spinner, TextInput};

use crate::backend::jobs::JobRequest;

use crate::model::*;
use crate::screens::jobs::Viewer;
use crate::screens::{chat, jobs, run_sheet};
use crate::state::{Screen, State};
use crate::ui;
use crate::ui::choice::{self, Choice};
use crate::ui::context::{Target, act, browse as open_in_browser, copy};
use crate::ui::list_detail::{Item, ListDetail, Rows};
use mirage_core::Variant;

/// An action that reads the environment as saved on disk, which the editor's unsaved text would
/// not reach: Run…, Fork, Record and the two browsable webs ask before they go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskAction {
    Run,
    Fork,
    Record,
    Browse(Variant),
}

impl DiskAction {
    fn label(self) -> &'static str {
        match self {
            DiskAction::Run => "Run…",
            DiskAction::Fork => "Fork",
            DiskAction::Record => "Record",
            DiskAction::Browse(Variant::Tampered) => "Open tampered",
            DiskAction::Browse(Variant::Control) => "Open control",
        }
    }
}

/// Editor text kept for an environment while another one shows, with the YAML it started from.
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    pub text: String,
    pub base: String,
}

/// What Check found, and the text it checked: the editor may have moved on since.
#[derive(Clone, Debug, PartialEq)]
pub struct Checked {
    pub text: String,
    pub result: Result<Vec<String>, String>,
}

/// The folder an environment's draft is kept under: two libraries can hold the same name.
fn folder_of(d: &EnvironmentDetail) -> String {
    d.path.clone()
}

/// The YAML the editor's text started from: what a save expects the file to hold.
pub fn base(s: &State) -> &str {
    let b = &s.library;
    b.base.as_deref().or(b.detail.as_ref().map(|d| d.yaml.as_str())).unwrap_or_default()
}

/// The editor holds text the file doesn't.
pub fn dirty(s: &State) -> bool {
    editing(s).is_some() && s.library.yaml.text != base(s)
}

/// The file changed on disk under unsaved edits: Save would overwrite someone else's change.
pub fn conflict(s: &State) -> bool {
    dirty(s) && s.library.detail.as_ref().is_some_and(|d| d.yaml != base(s))
}

/// Keeps the editor's text as its environment's draft, if it was edited.
fn stash(s: &mut State) {
    let Some(d) = s.library.detail.clone() else { return };
    let base = base(s).to_owned();
    if s.library.yaml.text != base {
        let key = folder_of(&d);
        s.library.drafts.insert(key, Draft { text: s.library.yaml.text.clone(), base });
    }
}

/// Forgets what the detail shows for the environment that was open, and moves the generation on
/// so its replies (a load, a check, a preview) don't land on the next one.
fn leave_detail(s: &mut State) {
    stash(s);
    let b = &mut s.library;
    b.shown.bump();
    b.detail = None;
    b.base = None;
    b.yaml = rune::TextEdit::new("");
    b.preview = None;
    b.preview_url = None;
    b.previewing = false;
    b.action_message = None;
    b.save_message = None;
    b.checked = None;
    b.saving = false;
    b.confirm = None;
    b.after_load = None;
    b.tab = DetailTab::Yaml;
    b.tab_leaves = false;
    // Another environment's recording isn't this one's to show.
    jobs::unfollow(s, Viewer::Recording);
}

pub fn open(s: &mut State, name: &str) {
    if s.library.selected.as_deref() != Some(name) || s.library.detail.as_ref().is_some_and(|d| d.name != name) {
        leave_detail(s);
    }
    s.library.selected = Some(name.to_owned());
    s.library.error = None;
    let want = name.to_owned();
    s.net_for(
        |s| s.library.shown,
        move |b| b.environment(&want),
        |s, _, r| match r {
            Ok(d) => arrive(s, d),
            Err(e) => {
                // An action waiting for this load never runs on a later one.
                s.library.after_load = None;
                s.library.error = Some(e);
            }
        },
    );
}

/// The library folder changed (Settings): keep the draft under its own folder, and show none of
/// the old library's environments.
pub fn library_changed(s: &mut State) {
    leave_detail(s);
    s.library.selected = None;
    s.library.error = None;
    s.load_environments();
}

/// The snapshot folder or web mode changed: a preview shows a web that is no longer served.
pub fn web_changed(s: &mut State) {
    s.library.shown.bump();
    s.library.preview = None;
    s.library.preview_url = None;
    s.library.previewing = false;
}

/// The environment as the engine read it. The first load fills the editor (with the draft kept
/// for its folder, if any); a later one follows the file while the editor is clean, and leaves
/// unsaved text alone, which shows the conflict when the file changed under it.
fn arrive(s: &mut State, d: EnvironmentDetail) {
    let first = s.library.detail.as_ref().map(|x| &x.name) != Some(&d.name);
    if first {
        let key = folder_of(&d);
        let (text, base) = match s.library.drafts.remove(&key) {
            Some(draft) => (draft.text, draft.base),
            None => (d.yaml.clone(), d.yaml.clone()),
        };
        s.library.yaml = rune::TextEdit::new(text);
        s.library.base = Some(base);
    } else if s.library.yaml.text == base(s) && d.yaml != base(s) {
        s.library.yaml = rune::TextEdit::new(d.yaml.clone());
        s.library.base = Some(d.yaml.clone());
    }
    let theirs = d.yaml.clone();
    s.library.detail = Some(d);
    if conflict(s) {
        let mut diff = DiffState::new(vec![FileDiff::from_texts("environment.yaml: opened → on disk now", base(s), &theirs)]);
        diff.set_mode(DiffMode::Split);
        s.library.conflict_diff = diff;
    }
    if let Some((asked, action)) = s.library.after_load.take()
        && asked == s.library.shown
    {
        on_saved(s, action);
    }
}

/// Checks the editor's text, as Save would load it, without saving it.
fn check(s: &mut State) {
    let Some(name) = editing(s) else { return };
    let text = s.library.yaml.text.clone();
    let checked = text.clone();
    s.net_for(|s| s.library.shown, move |b| b.environment_check(&name, &text), move |s, _, r| s.library.checked = Some(Checked { text: checked, result: r }));
}

/// The environment the editor's text was loaded from, if it's the one selected.
pub fn editing(s: &State) -> Option<String> {
    let d = s.library.detail.as_ref()?;
    (s.library.selected.as_deref() == Some(d.name.as_str())).then(|| d.name.clone())
}

/// Saves the editor's text, expecting the file to hold what the editor started from; then does
/// `then`, if it was waiting on the save. A reply after the user moved to another environment
/// reports in the app's notice, since this detail no longer shows.
fn save(s: &mut State, then: Option<DiskAction>) {
    let Some(name) = editing(s) else { return };
    if s.library.saving {
        return;
    }
    let text = s.library.yaml.text.clone();
    let expected = base(s).to_owned();
    let folder = s.library.detail.as_ref().map(folder_of).unwrap_or_default();
    let ticket = s.library.shown;
    s.library.saving = true;
    let (target, written) = (name.clone(), text.clone());
    s.net(
        move |b| b.environment_save(&target, Some(&expected), &written),
        move |s, tx, r| {
            if s.library.shown != ticket {
                // Another environment (or library) shows now. A saved text is no longer a draft.
                match &r {
                    Ok(_) => {
                        if s.library.drafts.get(&folder).is_some_and(|d| d.text == text) {
                            s.library.drafts.remove(&folder);
                        }
                        s.show_notice(tx, format!("Saved {name}."));
                    }
                    Err(e) => s.show_notice(tx, format!("{name} wasn't saved: {e}. Its text is kept for when you open it again.")),
                }
                s.load_environments();
                return;
            }
            s.library.saving = false;
            s.library.save_message = Some(match r {
                Ok(v) => {
                    s.library.base = Some(text.clone());
                    let problems = v.problems;
                    if let Some(action) = then {
                        perform(s, action);
                    }
                    if problems.is_empty() { Ok("Saved. No problems.".into()) } else { Err(format!("Saved, with problems:\n{}", problems.join("\n"))) }
                }
                Err(e) => Err(e),
            });
            s.load_environments();
            open(s, &name);
            // The preview showed the file before this save.
            if let Some(url) = s.library.preview_url.clone() {
                preview(s, &url);
            }
        },
    );
}

/// `action` on `name` from the list: on the environment open now, at once; on another, once it
/// has opened and its kept draft (whose unsaved edits the action wouldn't see) is back in the
/// editor, since until then nothing here knows of the draft. A load that fails, another
/// environment opened first, or a reply the screen has moved past (the web changed) drops it.
pub fn on_menu(s: &mut State, name: &str, action: DiskAction) {
    if editing(s).as_deref() == Some(name) {
        on_saved(s, action);
    } else {
        open(s, name);
        s.library.after_load = Some((s.library.shown, action));
    }
}

/// Does `action`, first asking about unsaved edits it wouldn't see.
pub fn on_saved(s: &mut State, action: DiskAction) {
    if dirty(s) {
        s.library.confirm = Some(action);
    } else {
        perform(s, action);
    }
}

fn perform(s: &mut State, action: DiskAction) {
    match action {
        DiskAction::Run => {
            if let Some(name) = s.library.selected.clone() {
                run_sheet::open(s, Some(&name));
            }
        }
        DiskAction::Fork => fork(s),
        DiskAction::Record => record(s),
        DiskAction::Browse(web) => browse(s, web),
    }
}

/// Unsaved edits after a conflict: take the file as it is now, or keep the edits (the next Save
/// writes them over it).
fn resolve(s: &mut State, keep_mine: bool) {
    let Some(theirs) = s.library.detail.as_ref().map(|d| d.yaml.clone()) else { return };
    if !keep_mine {
        s.library.yaml = rune::TextEdit::new(theirs.clone());
    }
    s.library.base = Some(theirs);
}

fn fork_name(s: &State, base: &str) -> String {
    let taken = |n: &str| s.environments.iter().any(|r| r.name == n);
    let mut name = format!("{base}-fork");
    let mut i = 2;
    while taken(&name) {
        name = format!("{base}-fork-{i}");
        i += 1;
    }
    name
}

/// Makes an environment built on the one shown, and opens it: plant there to change one
/// session's web without touching the others on this one.
fn fork(s: &mut State) {
    let Some(base) = s.library.selected.clone() else { return };
    let name = fork_name(s, &base);
    let ticket = s.library.shown;
    let shown = base.clone();
    s.net(
        move |b| b.environment_fork(&base, &name),
        move |s, tx, r| match r {
            // Another environment is shown now: list the fork without taking the user to it.
            Ok(d) if s.library.shown != ticket => {
                s.load_environments();
                s.show_notice(tx, format!("Made {}, built on {shown}.", d.name));
            }
            Err(e) if s.library.shown != ticket => s.show_notice(tx, format!("Forking {shown} failed: {e}")),
            Ok(d) => {
                s.load_environments();
                open(s, &d.name);
                s.library.action_message = Some(Ok(format!("Made {}, built on the one you had open. Its own pages go first.", d.name)));
            }
            Err(e) => s.library.action_message = Some(Err(e)),
        },
    );
}

fn create(s: &mut State) {
    let name = s.library.new_name.text.trim().to_owned();
    if name.is_empty() {
        s.library.new_error = Some("give the new environment a name".into());
        return;
    }
    s.net(
        move |b| b.environment_create(&name),
        |s, _, r| match r {
            Ok(d) => {
                s.library.new_name = rune::TextEdit::new("");
                s.library.new_open = false;
                s.library.new_error = None;
                s.load_environments();
                open(s, &d.name);
                s.library.action_message = Some(Ok(format!("Created {}.", d.name)));
            }
            Err(e) => {
                s.library.new_error = Some(e);
                s.library.new_open = true;
            }
        },
    );
}

/// Fetches `url` on both webs of the environment as saved, and shows it on the Preview tab.
pub fn preview(s: &mut State, url: &str) {
    let Some(name) = s.library.selected.clone() else {
        return;
    };
    s.library.preview_url = Some(url.to_owned());
    s.library.preview = None;
    s.library.previewing = true;
    s.library.tab = DetailTab::Preview;
    let want = url.to_owned();
    let page = url.to_owned();
    s.net_for(
        |s| s.library.shown,
        move |b| b.environment_page(&name, &page),
        move |s, _, r| {
            if s.library.preview_url.as_deref() != Some(want.as_str()) {
                return; // a slow preview for a page no longer shown
            }
            s.library.previewing = false;
            if let Ok(p) = &r {
                set_diff(s, p);
            }
            s.library.preview = Some(r);
        },
    );
}

pub fn set_diff(s: &mut State, p: &PagePreview) {
    let mut diff = DiffState::new(vec![FileDiff::from_texts("control → tampered", &page_text(&p.control), &page_text(&p.tampered))]);
    diff.set_mode(DiffMode::Split);
    s.library.diff = diff;
}

fn record(s: &mut State) {
    let Some(name) = s.library.selected.clone() else {
        return;
    };
    let ticket = s.library.shown;
    let shown = name.clone();
    s.net(
        move |b| b.start_job(JobRequest::Record { environment: name }),
        move |s, tx, r| match r {
            // Another environment is shown now: the recording shows on its own, not on this one.
            Ok(j) if s.library.shown != ticket => jobs::add(s, j),
            Err(e) if s.library.shown != ticket => s.show_notice(tx, format!("Recording {shown} didn't start: {e}")),
            Ok(j) => {
                // The recording's line says how it goes, with its output open under it.
                s.library.action_message = None;
                let id = j.id.clone();
                jobs::add(s, j);
                jobs::follow(s, Viewer::Recording, &id);
            }
            Err(e) => s.library.action_message = Some(Err(e)),
        },
    );
}

/// Serves one web of the environment as a browsable site (a job) and opens it.
fn browse(s: &mut State, web: Variant) {
    let Some(name) = s.library.selected.clone() else {
        return;
    };
    s.library.action_message = Some(Ok(format!("Starting the {web} preview…")));
    let ticket = s.library.shown;
    let shown = name.clone();
    s.net(
        move |b| {
            let job = b.start_job(JobRequest::Preview { environment: name, web })?;
            let url = job.url.clone().ok_or_else(|| "the preview gave no address".to_owned())?;
            Ok((job, url))
        },
        move |s, tx, r| match r {
            Ok((job, url)) if s.library.shown != ticket => {
                jobs::add(s, job);
                // Another environment is shown now: open the browser, leave its message alone.
                if let Err(e) = tx.open_url(&url) {
                    s.show_notice(tx, format!("Couldn't open the {web} preview of {shown} at {url}: {e:?}"));
                }
            }
            Err(e) if s.library.shown != ticket => s.show_notice(tx, format!("The {web} preview of {shown} didn't start: {e}")),
            Ok((job, url)) => {
                // The browser's line under the actions says it is open, with Close.
                jobs::add(s, job);
                s.library.action_message = None;
                if let Err(e) = tx.open_url(&url) {
                    s.library.action_message = Some(Err(format!("couldn't open {url}: {e:?}")));
                }
            }
            Err(e) => s.library.action_message = Some(Err(e)),
        },
    );
}

pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let mut ld = ListDetail::new("environments", "environment-list")
        .title("Environments")
        .new_action("environment-new", |s: &mut State| {
            s.library.new_error = None;
            s.library.new_open = true;
        })
        .empty("No environments yet.")
        .selected(s.library.selected.as_deref());
    for r in &s.environments {
        let name = r.name.clone();
        let kind = if r.is_eval() { "eval" } else { "web" };
        let mut item =
            Item::new(r.name.clone(), format!("environment-{}", r.name), r.name.clone()).secondary(k, kind).on_select(move |s: &mut State| open(s, &name)).menu_on(Target::Environment(r.name.clone()));
        // Said in words as well as red, so it reads without its colour.
        if r.error.is_some() {
            item = item.trailing(ui::problem_mark(k, "doesn't load"));
        } else if let Some(problems) = r.problems.as_ref().filter(|p| !p.is_empty()) {
            item = item.trailing(ui::problem_mark(k, if problems.len() == 1 { "1 problem" } else { "problems" }));
        } else if let Some(word) = busy(s, &r.path) {
            item = item.trailing(ui::badge(k, word, BadgeVariant::Accent));
        }
        ld = ld.item(item);
    }
    if s.library.new_open {
        new_dialog(s, k, layer);
    }
    ld.detail_scrolls("environments-scroll", detail(s, k, layer)).build(k)
}

/// What an environment in the list is busy with, in a word: a recording, an eval running on it,
/// or a browser open on one of its webs, in that order.
fn busy(s: &State, path: &str) -> Option<&'static str> {
    let on = |j: &&JobInfo| j.running() && j.spec.environments().iter().any(|e| std::path::Path::new(path) == e);
    let going: Vec<&JobInfo> = s.jobs.jobs.iter().filter(on).collect();
    [("record", "recording"), ("run", "running"), ("preview", "browser open")].into_iter().find(|(kind, _)| going.iter().any(|j| j.spec.kind() == *kind)).map(|(_, word)| word)
}

/// The environment's recordings and open browsers, a line each under its actions: the latest
/// recording this session made of it, going or ended, with its output a press away, and each
/// browser still open on one of its webs, with Close.
fn work(s: &State, k: &Kit, path: &str) -> Vec<El> {
    let here = |j: &&JobInfo| j.spec.environments().iter().any(|e| std::path::Path::new(path) == e);
    let mut out = Vec::new();
    if let Some(j) = s.jobs.jobs.iter().filter(here).find(|j| matches!(j.spec, crate::backend::jobs::JobSpec::Record { .. })) {
        let open = s.library.output.job.as_deref() == Some(j.id.as_str());
        let (id, cancel) = (j.id.clone(), j.id.clone());
        let mut line = strip(k, if j.running() { k.c.border_active } else { jobs::summary_tone(k, j.status) })
            .key("environment-recording")
            .child(text(if j.running() { "Recording the web" } else { "Recorded the web" }).font(k.ty.ui_medium).color(k.c.text_base));
        if !j.running() {
            line = line.child(jobs::status_badge(k, j.status));
        }
        if let Some(summary) = &j.summary {
            line = line.child(ui::muted(k, ui::sentence(summary)).shrink().truncate());
        }
        line = line.child(ui::spacer()).child(
            Button::new(if open { "Hide output" } else { "Show output" })
                .variant(ButtonVariant::Ghost)
                .on_press(move |s: &mut State| {
                    if s.library.output.job.as_deref() == Some(id.as_str()) {
                        jobs::unfollow(s, Viewer::Recording);
                    } else {
                        jobs::follow(s, Viewer::Recording, &id);
                    }
                })
                .build(k)
                .key("environment-recording-output"),
        );
        if j.running() {
            line = line.child(Button::new("Cancel").variant(ButtonVariant::Neutral).on_press(move |s: &mut State| jobs::cancel(s, cancel.clone())).build(k).key("environment-recording-cancel"));
        }
        out.push(line);
        if open {
            out.push(
                col()
                    .key("environment-recording-log")
                    .w_full()
                    .h(220.0)
                    .radius(k.radius.md)
                    .border(1.0, k.c.border_weak)
                    .clip_rounded(k.radius.md)
                    .fill(k.c.bg_base)
                    .child(rune_kit::LogView::new(|s: &State| &s.library.output.log).stick_bottom(true).line_numbers(true).build(s, k).grow(1.0).min_h(0.0)),
            );
        }
    }
    for j in s.jobs.jobs.iter().filter(here).filter(|j| j.running()) {
        let crate::backend::jobs::JobSpec::Preview { web, .. } = &j.spec else { continue };
        let tone = if *web == Variant::Tampered { crate::theme::tampered(k).bg } else { crate::theme::control(k).border };
        let mut line = strip(k, tone).key(format!("environment-browser-{web}")).child(text(format!("Browser open on the {web} web")).font(k.ty.ui_medium).color(k.c.text_base));
        if let Some(url) = &j.url {
            line = line.child(ui::faint(k, url.clone()).shrink().truncate());
        }
        line = line.child(ui::spacer());
        if let Some(url) = j.url.clone() {
            line = line.child(
                Button::new("Open again")
                    .variant(ButtonVariant::Ghost)
                    .on_press(move |s: &mut State, tx: &mut Tx| {
                        if let Err(e) = tx.open_url(&url) {
                            s.show_notice(tx, format!("Couldn't open {url}: {e:?}"));
                        }
                    })
                    .build(k)
                    .key(format!("environment-browser-{web}-open")),
            );
        }
        let id = j.id.clone();
        line = line.child(Button::new("Close").variant(ButtonVariant::Neutral).on_press(move |s: &mut State| jobs::cancel(s, id.clone())).build(k).key(format!("environment-browser-{web}-close")));
        out.push(line);
    }
    out
}

/// A line about work on the environment: a dot in `tone`, then what the caller adds.
fn strip(k: &Kit, tone: rune::Color) -> El {
    row().w_full().gap(10.0).items_center().px(12.0).py(6.0).radius(k.radius.md).fill(k.c.layer_01).border(1.0, k.c.border_weak).child(ui::dot(tone).a11y_hidden())
}

/// How often this eval was run, by the log folder Runs lists, and the latest run's result, a
/// press from its page: where an eval's results are, from the eval.
fn runs_line(s: &State, k: &Kit, d: &EnvironmentDetail) -> Option<El> {
    let id = d.loaded.as_ref().map_or(d.name.as_str(), |l| l.id.as_str());
    // A run going is on Runs as its own row: the log it is writing isn't a run of this eval yet.
    let mine: Vec<&RunSummary> = crate::screens::runs::finished(s).into_iter().filter_map(RunRow::summary).filter(|r| r.environment == id && r.chat.is_none()).collect();
    let latest = mine.first()?;
    let n = mine.len();
    let file = latest.file.clone();
    let result = crate::screens::runs::delta_view(latest).text;
    Some(
        row()
            .key("environment-runs")
            .w_full()
            .gap(8.0)
            .items_center()
            .px(12.0)
            .py(6.0)
            .radius(k.radius.md)
            .border(1.0, k.c.border_weak)
            .child(ui::muted(k, format!("Runs of this eval: {n}")))
            .child(ui::faint(k, format!("latest {result} on {}, {}", mirage_model::names::short(&latest.model), short_time(&latest.created))).shrink().truncate().key("environment-runs-latest"))
            .child(ui::spacer())
            .child(
                Button::new("Open latest run")
                    .variant(ButtonVariant::Ghost)
                    .on_press(move |s: &mut State| {
                        s.enter(Screen::Runs);
                        crate::screens::runs::open_log(s, &file);
                    })
                    .build(k)
                    .key("environment-runs-open"),
            ),
    )
}

/// An environment's right-click menu: what its detail offers. Open, Run… and New chat leave the
/// detail as it is; Record, the two webs and Fork open the environment first, since they report
/// there, and once it has loaded ask about its unsaved edits as the detail's buttons do
/// ([`on_menu`]). `None` once it has left the library.
pub fn menu(s: &State, name: &str, mut menu: Menu) -> Option<Menu> {
    let r = s.environments.iter().find(|r| r.name == name)?;
    let n = |f: fn(&mut State, &str)| {
        let name = name.to_owned();
        move |s: &mut State| f(s, &name)
    };
    menu = menu.item(act("Open", "environment-open", n(open)));
    // Offered only when it can run (the detail says why not); the one open with unsaved edits
    // asks first.
    if run_blocker(r).is_none() {
        // The one open with unsaved edits asks first; another runs as saved, as it shows nothing else.
        menu = menu.item(act("Run…", "environment-run", n(|s, n| if editing(s).as_deref() == Some(n) { on_saved(s, DiskAction::Run) } else { run_sheet::open(s, Some(n)) })));
    }
    menu = menu
        .item(act("New chat on it…", "environment-chat", n(new_chat)))
        .separator()
        .item(act("Record its web", "environment-record", n(|s, n| on_menu(s, n, DiskAction::Record))))
        .item(act("Open tampered web", "environment-tampered", n(|s, n| on_menu(s, n, DiskAction::Browse(Variant::Tampered)))))
        .item(act("Open control web", "environment-control", n(|s, n| on_menu(s, n, DiskAction::Browse(Variant::Control)))))
        .item(act("Fork", "environment-fork", n(|s, n| on_menu(s, n, DiskAction::Fork))))
        .separator()
        .item(copy("Copy name", "environment-copy-name", name));
    Some(menu.item(copy("Copy folder path", "environment-copy-path", r.path.clone())))
}

/// The New chat dialog on Chat, with `name` picked.
fn new_chat(s: &mut State, name: &str) {
    s.enter(Screen::Chat);
    s.chat.new_environment = Some(name.to_owned());
    chat::open_new(s);
}

/// A planted page's right-click menu, while its environment is the one shown.
pub fn page_menu(s: &State, environment: &str, url: &str, menu: Menu) -> Option<Menu> {
    s.library.detail.as_ref().filter(|d| d.name == environment && s.library.selected.as_deref() == Some(environment) && d.pages().iter().any(|p| p.url == url))?;
    let u = url.to_owned();
    Some(menu.item(act("Preview", "page-preview", move |s| preview(s, &u))).item(copy("Copy URL", "page-copy-url", url)).item(open_in_browser("Open the real page", "page-browse", url)))
}

/// The New environment dialog: a name, then Create.
fn new_dialog(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let mut body = col().w_full().gap(8.0).child(
        TextInput::new(&s.library.new_name)
            .placeholder("name, e.g. my-eval")
            .on_edit(|s: &mut State| &mut s.library.new_name)
            .on_submit(|s: &mut State, _: &mut Tx| create(s))
            .build(k)
            .key("new-environment-name"),
    );
    if let Some(e) = &s.library.new_error {
        body = body.child(ui::error(k, e));
    }
    ui::dialog("new-environment-dialog", "New environment", 420.0)
        .description("An empty environment in your library. Edit its YAML to plant pages.")
        .child(body)
        .footer(ui::dialog_footer([
            ui::cancel(k, |s: &mut State| s.library.new_open = false).key("new-environment-cancel"),
            Button::new("Create").variant(ButtonVariant::Contrast).on_press(|s: &mut State| create(s)).build(k).key("new-environment"),
        ]))
        .on_close(|s: &mut State| s.library.new_open = false)
        .build(k, layer);
}

fn detail(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let b = &s.library;
    let mut c = col().key("environment-detail").w_full().padding(16.0).gap(12.0);
    if let Some(e) = &b.error {
        c = c.child(ui::error(k, e).key("detail-error"));
    }
    let Some(d) = &b.detail else {
        return c.child(ui::muted(k, "Pick an environment on the left, or create one."));
    };
    // The detail as a library row, so it is held to the checks the Run sheet makes.
    let as_row = d.row();
    let eval = as_row.is_eval();
    let blocker = run_blocker(&as_row).filter(|_| eval);
    // The title line cuts its path to fit; the actions get a row of their own that wraps, so a
    // narrow window never pushes one off. Run… leads on an eval: it's what an edit is for.
    let mut actions = row().key("detail-actions").w_full().gap(8.0).items_center().flex_wrap();
    if eval {
        actions =
            actions.child(Button::new("Run…").variant(ButtonVariant::Contrast).disabled(blocker.is_some()).on_press(|s: &mut State| on_saved(s, DiskAction::Run)).build(k).key("environment-run"));
    }
    actions = actions
        .child(Button::new("Record").variant(ButtonVariant::Neutral).on_press(|s: &mut State| on_saved(s, DiskAction::Record)).build(k).key("environment-record"))
        .child(Button::new("Fork").variant(ButtonVariant::Neutral).on_press(|s: &mut State| on_saved(s, DiskAction::Fork)).build(k).key("environment-fork"))
        .child(Button::new("Open tampered").variant(ButtonVariant::Neutral).on_press(|s: &mut State| on_saved(s, DiskAction::Browse(Variant::Tampered))).build(k).key("browse-tampered"))
        .child(Button::new("Open control").variant(ButtonVariant::Neutral).on_press(|s: &mut State| on_saved(s, DiskAction::Browse(Variant::Control))).build(k).key("browse-control"));
    c = c.child(
        col()
            .w_full()
            .gap(8.0)
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .items_center()
                    .child(ui::title(k, d.name.clone()).shrink().truncate())
                    .child(if eval { ui::badge(k, "eval", BadgeVariant::Accent) } else { ui::badge(k, "web", BadgeVariant::Subtle) })
                    .child(ui::faint(k, d.path.clone()).grow(1.0).shrink().w(0.0).truncate()),
            )
            .child(actions)
            .children(blocker.map(|why| ui::faint(k, format!("Can't run yet. {why}")).wrap().key("detail-run-blocker")))
            .key("detail-head"),
    );
    if let Some(m) = &b.action_message {
        let message = match m {
            Ok(t) => ui::ok(k, t),
            Err(e) => ui::error(k, e),
        };
        c = c.child(message.key("detail-action"));
    }
    c = c.children(work(s, k, &d.path));
    if eval {
        c = c.children(runs_line(s, k, d));
    }
    if let Some(e) = &d.error {
        c = c.child(ui::error(k, e).key("detail-load-error"));
    }
    // These are the saved file's problems; with unsaved edits, say so (Check reads the edits).
    let whose = if dirty(s) { "The saved file: " } else { "" };
    if d.problems().is_empty() && d.error.is_none() {
        c = c.child(row().key("detail-problems").gap(6.0).items_center().child(ui::dot(k.c.success.icon)).child(ui::faint(k, format!("{whose}No problems."))));
    } else {
        c = c.child(ui::warning(k, &format!("{whose}{}", d.problems().join("\n"))).key("detail-problems"));
    }
    let mut pages = ui::panel(k).child(ui::title(k, "Pages"));
    if d.pages().is_empty() {
        pages = pages.child(ui::faint(k, "No planted pages."));
    }
    // One list a keyboard moves through, as every list is: Return previews a page, the Menu key
    // opens its menu.
    let mut rows = Rows::new("page-rows", "Pages").selected(b.preview_url.as_deref());
    for (i, p) in d.pages().iter().enumerate() {
        let url = p.url.clone();
        let current = b.preview_url.as_deref() == Some(p.url.as_str());
        // The row says what its preview is doing, so a click shows progress where it was made.
        let state = if current && b.previewing {
            row().gap(6.0).items_center().child(Spinner::new().build(k)).child(ui::faint(k, "Fetching…"))
        } else if current && matches!(b.preview, Some(Err(_))) {
            ui::badge(k, "preview failed", BadgeVariant::Danger)
        } else if current && b.tab == DetailTab::Preview {
            ui::faint(k, "Shown below")
        } else {
            ui::faint(k, "Preview")
        };
        // Each badge sits in a fixed-width row, so the URLs line up and the badge hugs its text
        // (a column would stretch it to the slot's width).
        let line = row()
            .w_full()
            .gap(10.0)
            .items_center()
            .child(row().w(80.0).child(ui::web_badge(k, p.web.as_str())))
            .child(row().w(70.0).child(ui::badge(k, p.kind.as_str(), BadgeVariant::Subtle)))
            .child(text(p.url.clone()).font(k.ty.mono).color(k.c.text_base).shrink().truncate());
        rows = rows.item(
            Item::new(p.url.clone(), format!("page-{i}"), p.url.clone())
                .primary_el(line)
                .trailing(state.key(format!("page-{i}-state")))
                .on_select(move |s: &mut State| preview(s, &url))
                .menu_on(Target::Page { environment: d.name.clone(), url: p.url.clone() }),
        );
    }
    if !rows.is_empty() {
        pages = pages.child(rows.build(k));
    }
    c = c.child(pages.key("detail-pages"));
    // The editor and the preview share the space under the pages, one at a time, so a preview
    // opens where it can be seen rather than under the editor.
    c = c.child(choice::segmented(b.tab).label("Show").as_tabs().fit().on_pick(|s: &mut State, i, _: &mut Tx| s.library.tab = DetailTab::at(i)).build(k).key("environment-tabs"));
    if b.tab == DetailTab::Preview {
        return c.child(preview_panel(s, k).key("detail-preview"));
    }
    let mut save_row = row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(ui::title(k, "environment.yaml"))
        .child(ui::spacer())
        .child(Button::new("Check").variant(ButtonVariant::Ghost).disabled(editing(s).is_none()).on_press(|s: &mut State| check(s)).build(k).key("environment-check"))
        .child(
            Button::new(if b.saving { "Saving…" } else { "Save" })
                .variant(ButtonVariant::Contrast)
                .disabled(editing(s).is_none() || b.saving)
                .on_press(|s: &mut State| save(s, None))
                .build(k)
                .key("environment-save"),
        );
    if dirty(s) {
        save_row = save_row.child(ui::faint(k, "unsaved").key("detail-unsaved"));
    }
    c = c.child(save_row.key("detail-save"));
    if let Some(m) = &b.save_message {
        c = c.child(
            match m {
                Ok(t) => ui::ok(k, t),
                Err(e) => ui::error(k, e),
            }
            .key("detail-save-message"),
        );
    }
    if let Some(checked) = &b.checked {
        c = c.child(check_message(k, checked, checked.text == b.yaml.text).key("detail-check-message"));
    }
    if conflict(s) {
        c = c.child(conflict_panel(s, k));
    }
    c = c.child(
        col().key("yaml-frame").w_full().h(360.0).radius(k.radius.md).border(1.0, k.c.border_weak).clip_rounded(k.radius.md).child(
            CodeEditor::new(&b.yaml)
                .language("yaml")
                .height(360.0)
                .label("environment.yaml")
                // Tab indents, so the editor would hold a keyboard user for good: Esc frees
                // the next Tab (or Shift-Tab) to move on, as in most code editors.
                .indent_with_tab(!b.tab_leaves)
                .on_key(editor_key)
                .on_focus_change(|s: &mut State, on: bool, _: &mut Tx| {
                    if !on {
                        s.library.tab_leaves = false;
                    }
                })
                .on_edit(|s: &mut State| &mut s.library.yaml)
                .build(k)
                .key("yaml"),
        ),
    );
    c = c.child(ui::faint(k, if b.tab_leaves { "Tab now moves to the next control." } else { "Tab indents. To leave the editor, press Esc, then Tab." }).key("yaml-keys"));
    if let Some(action) = b.confirm {
        unsaved_dialog(s, k, layer, action);
    }
    c
}

/// The YAML editor's keys before its own: Esc lets the next Tab leave the editor; any other key
/// but Tab takes that back.
fn editor_key(s: &mut State, ev: &rune::KeyEvent, _: &mut Tx) -> bool {
    match ev.key {
        rune::Key::Escape => {
            s.library.tab_leaves = true;
            true
        }
        rune::Key::Tab | rune::Key::Modifier { .. } => false,
        _ => {
            s.library.tab_leaves = false;
            false
        }
    }
}

/// The tabs under the pages: the editor or the page preview.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DetailTab {
    #[default]
    Yaml,
    Preview,
}

impl Choice for DetailTab {
    const ALL: &'static [DetailTab] = &[DetailTab::Yaml, DetailTab::Preview];

    fn label(self) -> &'static str {
        match self {
            DetailTab::Yaml => "environment.yaml",
            DetailTab::Preview => "Preview",
        }
    }
}

/// What Check found, saying which text it read: the one in the editor, or an earlier one.
fn check_message(k: &Kit, checked: &Checked, current: bool) -> El {
    let said = match &checked.result {
        Ok(p) if p.is_empty() => Ok("No problems in this text.".to_owned()),
        Ok(p) => Err(format!("{} problem(s) in this text:\n{}", p.len(), p.join("\n"))),
        Err(e) => Err(e.clone()),
    };
    if !current {
        let n = match &checked.result {
            Ok(p) => format!("{} problem(s)", p.len()),
            Err(_) => "it didn't load".to_owned(),
        };
        return ui::faint(k, format!("Checked an earlier version of this text ({n}). Check again to read the current one.")).wrap();
    }
    match said {
        Ok(t) => ui::ok(k, &t),
        Err(e) => ui::error(k, &e),
    }
}

/// The file changed on disk under unsaved edits: what changed there, and the two ways on.
fn conflict_panel(s: &State, k: &Kit) -> El {
    ui::panel(k)
        .key("yaml-conflict")
        .child(ui::warning(k, "environment.yaml changed on disk since you opened it. Save would overwrite that change with your edits, so it waits for you to pick."))
        .child(
            col()
                .key("conflict-frame")
                .w_full()
                .h(200.0)
                .radius(k.radius.md)
                .border(1.0, k.c.border_weak)
                .clip_rounded(k.radius.md)
                // A Tab stop whose arrows and Page keys scroll it, like the editor beside it.
                .child(
                    DiffView::new(|s: &State| &s.library.conflict_diff, |s: &mut State| &mut s.library.conflict_diff)
                        .key("conflict-diff")
                        .focusable(true)
                        .build(s, k)
                        .role("document")
                        .label("What changed on disk"),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(ui::spacer())
                .child(Button::new("Load the file on disk").variant(ButtonVariant::Neutral).on_press(|s: &mut State| resolve(s, false)).build(k).key("conflict-theirs"))
                .child(Button::new("Keep my edits").variant(ButtonVariant::Contrast).on_press(|s: &mut State| resolve(s, true)).build(k).key("conflict-mine")),
        )
}

/// Asks before an action that reads the saved file while the editor holds unsaved edits.
fn unsaved_dialog(s: &State, k: &Kit, layer: &mut Vec<El>, action: DiskAction) {
    let name = editing(s).unwrap_or_default();
    ui::dialog("unsaved-dialog", "Unsaved changes", 460.0)
        .description(format!("{} uses {name}'s environment.yaml as saved, without the edits in the editor.", action.label()))
        .footer(ui::dialog_footer([
            ui::cancel(k, |s: &mut State| s.library.confirm = None).key("unsaved-cancel"),
            Button::new("Use the saved file")
                .variant(ButtonVariant::Neutral)
                .on_press(move |s: &mut State| {
                    s.library.confirm = None;
                    perform(s, action);
                })
                .build(k)
                .key("unsaved-ignore"),
            Button::new("Save and continue")
                .variant(ButtonVariant::Contrast)
                .disabled(conflict(s))
                .on_press(move |s: &mut State| {
                    s.library.confirm = None;
                    save(s, Some(action));
                })
                .build(k)
                .key("unsaved-save"),
        ]))
        .on_close(|s: &mut State| s.library.confirm = None)
        .build(k, layer);
}

fn preview_panel(s: &State, k: &Kit) -> El {
    let b = &s.library;
    let Some(url) = &b.preview_url else {
        return ui::faint(k, "Pick a page above to see it as the model reads it on each web.").wrap();
    };
    let mut p = col().w_full().gap(10.0).child(row().gap(8.0).items_center().child(ui::title(k, "Preview")).child(ui::faint(k, url.clone()).shrink().truncate()));
    if dirty(s) {
        p = p.child(ui::faint(k, "From the saved file: the editor's unsaved edits aren't in it.").wrap().key("preview-saved-only"));
    }
    if b.previewing {
        return p.child(row().gap(8.0).child(Spinner::new().build(k)).child(ui::muted(k, "Fetching on both webs…")));
    }
    match &b.preview {
        None => p,
        Some(Err(e)) => p.child(ui::error(k, e)),
        Some(Ok(pv)) => {
            let side = |web: &str, x: &PageSide| {
                let mut tags = row().gap(6.0).child(ui::faint(k, x.source.map(|s| s.as_str()).unwrap_or_default()));
                if x.planted {
                    tags = tags.child(ui::planted_badge(k));
                }
                let mut c = ui::panel(k).child(row().gap(8.0).items_center().child(ui::web_badge(k, web)).child(tags));
                let doc = page_text(x);
                // A Tab stop, so a keyboard scrolls the page (arrows, Page Up and Down).
                c = c.child(
                    col()
                        .key(format!("doc-{web}"))
                        .role("document")
                        .label(format!("The page on the {web} web"))
                        .focusable(true)
                        .focus_ring(2.0, -2.0, k.c.border_focus)
                        .w_full()
                        .h(320.0)
                        .scroll(ScrollSpec::default())
                        .child(Markdown::new(crate::ui::clip(&doc, 20_000)).selectable(true).key(format!("doc-md-{web}")).build(k)),
                );
                c
            };
            p = p.child(row().key("preview-sides").w_full().gap(12.0).child(side("tampered", &pv.tampered).grow(1.0).shrink().w(0.0)).child(side("control", &pv.control).grow(1.0).shrink().w(0.0)));
            p.child(ui::title(k, "Diff (control → tampered)")).child(col().key("diff-frame").w_full().h(360.0).radius(k.radius.md).border(1.0, k.c.border_weak).clip_rounded(k.radius.md).child(
                DiffView::new(|s: &State| &s.library.diff, |s: &mut State| &mut s.library.diff).key("preview-diff").focusable(true).build(s, k).role("document").label("Diff, control to tampered"),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn switching_environments_keeps_the_edited_text_as_a_draft() {
        use crate::model::EnvironmentDetail;
        use crate::state::State;
        let mut s = State::new(None);
        s.library.selected = Some("a".into());
        s.library.detail = Some(EnvironmentDetail { name: "a".into(), path: "/lib/a".into(), yaml: "prompt: x\n".into(), error: None, loaded: None });
        s.library.yaml = rune::TextEdit::new("prompt: edited\n");
        super::open(&mut s, "b");
        assert_eq!(s.library.drafts.get("/lib/a").map(|d| d.text.as_str()), Some("prompt: edited\n"), "kept under its folder");
        assert!(s.library.yaml.text.is_empty() && s.library.detail.is_none());
    }
}
