//! Environments: the library. Edit an environment's YAML, see its problems, and preview each page on both webs.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use rune::{Color, El, ScrollSpec, Span, Tx, col, icon, row, text};
use rune_kit::diff::{DiffLook, DiffMode, DiffState, DiffView, FileDiff};
use rune_kit::markdown::Highlight;
use rune_kit::{BadgeVariant, CodeEditor, Kit, Markdown, Menu, MenuItem, TextInput};

use crate::backend::jobs::JobRequest;
use crate::commands::Command;

use crate::model::*;
use crate::screens::jobs::Viewer;
use crate::screens::{chat, jobs, run_sheet};
use crate::state::{Screen, State};
use crate::theme::{size, space};
use crate::ui;
use crate::ui::button::{self, Look};
use crate::ui::choice::{self, Choice};
use crate::ui::context::{Target, act, browse as open_in_browser, copy};
use crate::ui::list_detail::{Column, Item, ListDetail, Rows};
use crate::ui::output::Output;
use crate::ui::{Crumb, Crumbs};
use mirage_core::Variant;

/// An action that reads the environment as saved, which the editor's unsaved text would not reach,
/// so it asks first.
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
            DiskAction::Browse(Variant::Twin) => "Open twin",
        }
    }
}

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

pub fn base(s: &State) -> &str {
    let b = &s.library;
    b.base.as_deref().or(b.detail.as_ref().map(|d| d.yaml.as_str())).unwrap_or_default()
}

pub fn dirty(s: &State) -> bool {
    editing(s).is_some() && s.library.yaml.text != base(s)
}

pub fn conflict(s: &State) -> bool {
    dirty(s) && s.library.detail.as_ref().is_some_and(|d| d.yaml != base(s))
}

fn stash(s: &mut State) {
    let Some(folder) = s.library.detail.as_ref().map(|d| d.path.clone()) else { return };
    let base = base(s).to_owned();
    if s.library.yaml.text != base {
        s.library.drafts.insert(folder, Draft { text: s.library.yaml.text.clone(), base });
    }
}

fn leave_detail(s: &mut State) {
    stash(s);
    let b = &mut s.library;
    b.shown.bump();
    b.detail = None;
    b.base = None;
    b.yaml = rune::TextEdit::new("");
    b.action_message = None;
    b.save_message = None;
    b.checked = None;
    b.saving = false;
    b.confirm = None;
    b.after_load = None;
    b.tab = DetailTab::Yaml;
    b.tab_leaves = false;
    b.yaml_focused = false;
    b.preview_diff = false;
    b.fork_open = false;
    b.fork_error = None;
    b.actions = Default::default();
    drop_preview(s);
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

pub fn library_changed(s: &mut State) {
    leave_detail(s);
    s.library.selected = None;
    s.library.error = None;
    s.load_environments();
}

pub fn drop_preview(s: &mut State) {
    s.library.previews.bump();
    s.library.preview = None;
    s.library.preview_url = None;
    s.library.previewing = false;
}

/// A later load follows the file while the editor is clean and leaves unsaved text alone, which
/// shows the conflict when the file changed under it.
fn arrive(s: &mut State, d: EnvironmentDetail) {
    let first = s.library.detail.as_ref().map(|x| &x.name) != Some(&d.name);
    if first {
        let (text, base) = match s.library.drafts.remove(&d.path) {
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
    if let Some(action) = s.library.after_load.take() {
        on_saved(s, action);
    }
}

fn check(s: &mut State) {
    let Some(name) = editing(s) else { return };
    let text = s.library.yaml.text.clone();
    let checked = text.clone();
    s.net_for(|s| s.library.shown, move |b| b.environment_check(&name, &text), move |s, _, r| s.library.checked = Some(Checked { text: checked, result: r }));
}

pub fn editing(s: &State) -> Option<String> {
    let d = s.library.detail.as_ref()?;
    (s.library.selected.as_deref() == Some(d.name.as_str())).then(|| d.name.clone())
}

pub(crate) fn open_new(s: &mut State) {
    s.library.new_error = None;
    s.library.new_open = true;
    s.library.new_dialog.bump();
}

/// Whether the open environment's page has a Run button: it is an eval.
pub(crate) fn offers_run(s: &State) -> bool {
    s.library.detail.as_ref().is_some_and(|d| d.row().is_eval())
}

/// Whether the open environment's page shows its YAML, where Save is.
pub(crate) fn source_shown(s: &State) -> bool {
    s.library.detail.is_some() && s.library.tab != DetailTab::Preview
}

pub(crate) fn run_blocked(s: &State) -> Option<String> {
    let Some(d) = s.library.detail.as_ref().filter(|_| editing(s).is_some()) else { return Some("No environment is open".into()) };
    run_blocker(&d.row())
}

pub(crate) fn record_blocked(s: &State) -> Option<String> {
    let Some(d) = s.library.detail.as_ref().filter(|_| editing(s).is_some()) else { return Some("No environment is open".into()) };
    (busy(s, &d.path) == Some("recording")).then(|| "It is recording".to_owned())
}

pub(crate) fn save_blocked(s: &State) -> Option<String> {
    if editing(s).is_none() {
        Some("No environment is open".into())
    } else if s.library.saving {
        Some("It is being saved".into())
    } else if !dirty(s) {
        Some("Nothing has changed".into())
    } else {
        None
    }
}

/// A reply after the user moved to another environment reports in the app's notice.
pub(crate) fn save(s: &mut State, then: Option<DiskAction>) {
    let Some(name) = editing(s) else { return };
    if s.library.saving {
        return;
    }
    let text = s.library.yaml.text.clone();
    let expected = base(s).to_owned();
    let folder = s.library.detail.as_ref().map(|d| d.path.clone()).unwrap_or_default();
    let ticket = s.library.shown;
    s.library.saving = true;
    let (target, written) = (name.clone(), text.clone());
    s.net(
        move |b| b.environment_save(&target, Some(&expected), &written),
        move |s, tx, r| {
            if s.library.shown != ticket {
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
            let saved = r.is_ok();
            s.library.save_message = Some(match r {
                Ok(problems) => {
                    s.library.base = Some(text.clone());
                    if let Some(action) = then {
                        perform(s, action);
                    }
                    if problems.is_empty() { Ok("Saved. No problems.".into()) } else { Err(format!("Saved, with problems:\n{}", problems.join("\n"))) }
                }
                Err(e) => Err(e),
            });
            s.load_environments();
            open(s, &name);
            if saved && let Some(url) = s.library.preview_url.clone() {
                read_page(s, &url);
            }
        },
    );
}

/// On another environment than the one open, it waits until that one has opened and its kept
/// draft (whose unsaved edits the action wouldn't see) is back in the editor.
pub fn on_menu(s: &mut State, name: &str, action: DiskAction) {
    if editing(s).as_deref() == Some(name) {
        on_saved(s, action);
    } else {
        open(s, name);
        s.library.after_load = Some(action);
    }
}

pub fn on_saved(s: &mut State, action: DiskAction) {
    if dirty(s) {
        s.library.confirm = Some(action);
    } else {
        perform(s, action);
    }
}

/// Run… on an environment named from anywhere. The one open with unsaved edits asks first, on its
/// page; another runs as saved, as it shows nothing else.
pub fn run_on(s: &mut State, name: &str) {
    if editing(s).as_deref() == Some(name) && dirty(s) {
        if s.screen != Screen::Environments {
            s.enter(Screen::Environments);
        }
        on_saved(s, DiskAction::Run);
    } else {
        run_sheet::open(s, Some(name));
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

/// Asks what to call the fork of the environment open, with a free name already in the field.
fn fork(s: &mut State) {
    let Some(base) = s.library.selected.clone() else { return };
    s.library.fork_name = rune::TextEdit::new(fork_name(s, &base));
    s.library.fork_error = None;
    s.library.fork_open = true;
    s.library.fork_dialog.bump();
}

fn make_fork(s: &mut State) {
    let Some(base) = s.library.selected.clone() else { return };
    if s.library.forking {
        return;
    }
    let name = s.library.fork_name.text.trim().to_owned();
    if name.is_empty() {
        s.library.fork_error = Some("give the fork a name".into());
        return;
    }
    let ticket = (s.library.shown, s.library.fork_dialog);
    let shown = base.clone();
    s.library.forking = true;
    s.net(
        move |b| b.environment_fork(&base, &name),
        move |s, tx, r| {
            s.library.forking = false;
            let left = !s.library.fork_open || (s.library.shown, s.library.fork_dialog) != ticket;
            match r {
                // The dialog that asked is gone: list the fork without taking the user to it.
                Ok(d) if left => {
                    s.load_environments();
                    s.show_notice(tx, format!("Made {}, built on {shown}.", d.name));
                }
                Err(e) if left => s.show_notice(tx, format!("Forking {shown} failed: {e}")),
                Ok(d) => {
                    s.load_environments();
                    open(s, &d.name);
                    s.library.action_message = Some(Ok(format!("Made {}, built on the one you had open. Its own pages go first.", d.name)));
                }
                Err(e) => s.library.fork_error = Some(e),
            }
        },
    );
}

fn create(s: &mut State) {
    if s.library.creating {
        return;
    }
    let name = s.library.new_name.text.trim().to_owned();
    if name.is_empty() {
        s.library.new_error = Some("give the new environment a name".into());
        return;
    }
    let (asked, named) = (s.library.new_dialog, name.clone());
    s.library.creating = true;
    s.library.new_error = None;
    s.net(
        move |b| b.environment_create(&name),
        move |s, tx, r| {
            s.library.creating = false;
            let left = !s.library.new_open || s.library.new_dialog != asked;
            if r.is_ok() && (!left || s.library.new_name.text.trim() == named) {
                s.library.new_name = rune::TextEdit::new("");
            }
            match r {
                // The dialog that asked is gone: list the environment without taking the user to it.
                Ok(d) if left => {
                    s.load_environments();
                    s.show_notice(tx, format!("Created {}.", d.name));
                }
                Err(e) if left => s.show_notice(tx, format!("Creating {named} failed: {e}")),
                Ok(d) => {
                    s.library.new_open = false;
                    s.load_environments();
                    open(s, &d.name);
                    s.library.action_message = Some(Ok(format!("Created {}.", d.name)));
                }
                Err(e) => s.library.new_error = Some(e),
            }
        },
    );
}

pub fn preview(s: &mut State, url: &str) {
    if s.library.selected.is_some() {
        s.library.tab = DetailTab::Preview;
        read_page(s, url);
    }
}

fn read_page(s: &mut State, url: &str) {
    let Some(name) = s.library.selected.clone() else { return };
    let page = url.to_owned();
    s.library.previews.bump();
    s.library.preview_url = Some(page.clone());
    s.library.preview = None;
    s.library.previewing = true;
    s.net_for(
        |s| s.library.previews,
        move |b| b.environment_page(&name, &page),
        |s, _, r| {
            s.library.previewing = false;
            if let Ok(p) = &r {
                set_diff(s, p);
            }
            s.library.preview = Some(r);
        },
    );
}

pub fn set_diff(s: &mut State, p: &PagePreview) {
    // A page rarely ends in a newline, which a diff would report as a change to its last line.
    let whole = |side: &PageSide| {
        let text = page_text(side);
        if text.ends_with('\n') { text } else { text + "\n" }
    };
    // The page whole, its paragraphs wrapped: a page is prose, and what was planted reads in its place.
    let mut diff = DiffState::new(vec![FileDiff::from_texts("control → tampered", &whole(&p.control), &whole(&p.tampered))]);
    diff.set_wrap(true);
    diff.set_gaps_expanded(true);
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
                s.library.action_message = None;
                let id = j.id.clone();
                jobs::add(s, j);
                jobs::follow(s, Viewer::Recording, &id);
            }
            Err(e) => s.library.action_message = Some(Err(e)),
        },
    );
}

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

/// What a row is: an eval, a twin, or a web with no prompt to run. Nothing for one that doesn't load.
fn kind(r: &EnvironmentRow) -> &'static str {
    match r.kind {
        _ if r.error.is_some() => "",
        _ if !r.is_eval() => "web",
        Some(mirage_core::EvalKind::Twin) => "twin",
        _ => "eval",
    }
}

/// Each eval's latest finished run, by the eval's id. A run going is on Runs as its own row: the
/// log it is writing isn't a run of the eval yet.
fn latest_runs(s: &State) -> HashMap<&str, (&RunSummary, usize)> {
    let mut latest: HashMap<&str, (&RunSummary, usize)> = HashMap::new();
    for r in crate::screens::runs::finished(s).into_iter().filter_map(RunRow::summary).filter(|r| r.chat.is_none()) {
        latest.entry(r.environment.as_str()).or_insert((r, 0)).1 += 1;
    }
    latest
}

/// A run's result in a line of words: a figure stands out, a state (cancelled, not judged) doesn't.
fn result(k: &Kit, run: &RunSummary) -> El {
    let said = crate::screens::runs::delta_view(run);
    match said.weight {
        crate::screens::runs::Weight::Muted => ui::muted(k, said.text),
        _ => text(said.text).font(k.ty.ui_medium).color(k.c.text_base),
    }
}

/// `nested` for the sidebar, whose rows say a state with a mark; the list view says it in its
/// Check column, in words.
fn list(s: &State, k: &Kit, nested: bool) -> ListDetail {
    let mut ld = ListDetail::new("environments", "environment-list", "Environments")
        .columns([Column::share("Name", 1.4, 140.0), Column::fixed("Kind", 44.0), Column::fixed("Planted pages", 88.0).end(), Column::share("Latest run", 1.0, 110.0), Column::fixed("Check", 104.0)])
        .new_action(button::command(Look::Primary, "New environment", s, k, &Command::NewEnvironment).build(k).key("environment-new"))
        .empty("No environments yet", "An environment is a recorded web and the pages planted on it.")
        .selected(s.library.selected.as_deref());
    let latest = if nested { HashMap::new() } else { latest_runs(s) };
    let cell = |words: String, tone: Color| text(words).font(k.ty.ui).color(tone).truncate();
    for r in &s.environments {
        let name = r.name.clone();
        let problems = r.problems.as_deref().unwrap_or_default();
        // Said in words as well as red, so it reads without its colour.
        let trouble = match (r.error.is_some(), problems.len()) {
            (true, _) => Some("doesn't load".to_owned()),
            (false, 0) => None,
            (false, 1) => Some("1 problem".to_owned()),
            (false, n) => Some(if nested { "problems".to_owned() } else { format!("{n} problems") }),
        };
        let mut item = Item::new(r.name.clone(), format!("environment-{}", r.name), r.name.clone()).on_select(move |s: &mut State| open(s, &name)).menu_on(Target::Environment(r.name.clone()));
        if !nested {
            // An eval's runs, as its page shows them: a web has none to its name.
            let run = match latest.get(r.id.as_deref().unwrap_or(r.name.as_str())).filter(|_| r.is_eval()) {
                Some((run, _)) => row().gap(space::XS).child(result(k, run)).child(cell(format!("on {}", mirage_model::names::short(&run.model)), k.c.text_muted).shrink()),
                None if r.is_eval() => row().child(cell("never run".into(), k.c.text_faint)),
                None => row(),
            };
            let check = match &trouble {
                Some(word) => row().gap(6.0).items_center().child(ui::dot(k.c.danger.icon).a11y_hidden()).child(cell(word.clone(), k.c.danger.icon)),
                None => row().child(cell("no problems".into(), k.c.text_faint)),
            };
            let pages = r.pages.map(|p| (p.tampered + p.control).to_string()).unwrap_or_default();
            item = item.cells([cell(kind(r).to_owned(), k.c.text_muted), cell(pages, k.c.text_muted), run, check]);
        }
        // The list view's Check column names the trouble, which leaves its mark for what is going.
        if let Some(word) = trouble.filter(|_| nested) {
            item = item.mark(ui::dot(k.c.danger.icon), word);
        } else if let Some(word) = busy(s, &r.path) {
            item = item.mark(ui::spinner(k), word);
        }
        ld = ld.item(item);
    }
    ld
}

pub fn nested(s: &State, k: &Kit) -> Option<El> {
    list(s, k, true).nested(k)
}

/// Back to the list of environments. What was typed stays, as it does on opening another.
pub fn close(s: &mut State) {
    leave_detail(s);
    s.library.selected = None;
    s.library.error = None;
}

pub fn crumbs(s: &State) -> Crumbs {
    let Some(name) = s.library.selected.as_deref() else { return Crumbs::screen("Environments") };
    Crumbs::open("environment-crumbs", vec![Crumb::link("environment-crumbs-0", "Environments", |s: &mut State| close(s)), Crumb::here(name)]).step(s.environment_names(), name, open)
}

pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let mut ld = list(s, k, false);
    if s.library.new_open {
        new_dialog(s, k, layer);
    }
    if s.library.selected.is_some() {
        ld = ld.detail("environment-main", detail(s, k, layer));
    } else if let Some(e) = &s.library.error {
        ld = ld.notice(ui::error(k, e).key("detail-error"));
    }
    ld.build(k)
}

fn busy(s: &State, path: &str) -> Option<&'static str> {
    let going: Vec<&JobInfo> = jobs_of(s, path).filter(|j| j.running()).collect();
    [("record", "recording"), ("run", "running"), ("preview", "browser open")].into_iter().find(|(kind, _)| going.iter().any(|j| j.spec.kind() == *kind)).map(|(_, word)| word)
}

fn jobs_of<'a>(s: &'a State, path: &'a str) -> impl Iterator<Item = &'a JobInfo> {
    s.jobs.jobs.iter().filter(move |j| j.spec.environments().iter().any(|e| std::path::Path::new(path) == e))
}

/// The environment's latest recording: how it is going or how it ended, over its output.
fn recording(s: &State, k: &Kit, path: &str) -> Option<El> {
    let j = jobs_of(s, path).find(|j| matches!(j.spec, crate::backend::jobs::JobSpec::Record { .. }))?;
    let open = s.library.output.job.as_deref() == Some(j.id.as_str());
    let (id, cancel) = (j.id.clone(), j.id.clone());
    let mut rec = Output::new("environment-recording", "Output", |s: &State| &s.library.output).unruled().open(open).toggle(move |s: &mut State| {
        if s.library.output.job.as_deref() == Some(id.as_str()) {
            jobs::unfollow(s, Viewer::Recording);
        } else {
            jobs::follow(s, Viewer::Recording, &id);
        }
    });
    // An ended recording says how it ended in a word (done, partial, cancelled), so its colour is
    // never the only sign; the summary says what it recorded.
    if !j.running() {
        rec = rec.status(jobs::status_badge(k, j.status));
    }
    rec = match &j.summary {
        Some(summary) => rec.status(ui::status_note(k, jobs::summary_tone(k, j.status), ui::sentence(summary))),
        None if j.running() => rec.status(ui::spinner(k)).status(ui::fact(k, "running")),
        None => rec,
    };
    if j.running() {
        rec = rec.action(ui::stop(k, "Cancel", move |s: &mut State| jobs::cancel(s, cancel.clone())).key("environment-recording-cancel"));
    }
    // The fold's head is taller than a rail's label line, so it is raised to sit level with it.
    Some(rec.build(s, k).mt((size::CONTROL - size::FOLD) / 2.0))
}

fn browsers(s: &State, k: &Kit, path: &str) -> Option<El> {
    let mut lines = Vec::new();
    for j in jobs_of(s, path).filter(|j| j.running()) {
        let crate::backend::jobs::JobSpec::Preview { web, .. } = &j.spec else { continue };
        let mut l = ui::line().key(format!("environment-browser-{web}")).child(ui::body(k, "Open on")).child(ui::web_chip(k, web.as_str()));
        if let Some(url) = &j.url {
            l = l.child(text(url.clone()).font(k.ty.mono).color(k.c.text_faint).shrink().truncate());
        }
        l = l.child(ui::spacer());
        if let Some(url) = j.url.clone() {
            l = l.child(
                ui::button::plain("Open again")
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
        lines.push(l.child(ui::stop(k, "Close", move |s: &mut State| jobs::cancel(s, id.clone())).key(format!("environment-browser-{web}-close"))));
    }
    (!lines.is_empty()).then(|| col().w_full().children(lines))
}

fn runs_line(s: &State, k: &Kit, d: &EnvironmentDetail) -> Option<El> {
    let id = d.loaded.as_ref().map_or(d.name.as_str(), |l| l.id.as_str());
    let (latest, n) = latest_runs(s).remove(id)?;
    let file = latest.file.clone();
    let count = format!("{}, latest", ui::counted(n, "run", "runs"));
    let on = format!("on {}, {}", mirage_model::names::short(&latest.model), short_time(&latest.created));
    Some(
        ui::line()
            .key("environment-runs")
            .child(icon(&ui::icons::RUNS, size::ICON).color(k.c.text_faint).a11y_hidden())
            .child(row().gap(space::XS).grow(1.0).shrink().w(0.0).child(ui::muted(k, count)).child(result(k, latest)).child(ui::muted(k, on).shrink().truncate().key("environment-runs-latest")))
            .child(
                ui::button::quiet("Open latest run")
                    .on_press(move |s: &mut State| {
                        s.enter(Screen::Runs);
                        crate::screens::runs::open_log(s, &file);
                    })
                    .build(k)
                    .mr(-ui::EDGE)
                    .key("environment-runs-open"),
            ),
    )
}

/// What the Status section is about, under its name. Its problems are the saved file's, so with
/// unsaved edits it says so: Check reads the edits.
fn status_note(s: &State, blocked: bool) -> Option<&'static str> {
    match (dirty(s), blocked) {
        (true, true) => Some("The saved file can't run yet"),
        (true, false) => Some("Of the saved file, without your edits"),
        (false, true) => Some("Can't run yet"),
        (false, false) => None,
    }
}

/// What the saved file's check says, and the eval's runs.
fn status(s: &State, k: &Kit, d: &EnvironmentDetail, eval: bool) -> El {
    let mut c = col().w_full();
    // A load error and a problem start with the file they are in, so each is shown as written.
    if let Some(e) = &d.error {
        c = c.child(ui::line().child(ui::notice(k, ui::Notice::Error, e.clone())).key("detail-load-error"));
    }
    let mut problems = col().key("detail-problems").w_full();
    for p in d.problems() {
        problems = problems.child(ui::line().child(ui::notice(k, ui::Notice::Error, p.clone())));
    }
    if d.problems().is_empty() && d.error.is_none() {
        problems = problems.child(ui::line().role("status").label("No problems").child(icon(&ui::icons::CHECK, size::ICON).color(k.c.success.icon).a11y_hidden()).child(ui::muted(k, "No problems")));
    }
    c = c.child(problems);
    if eval {
        c = c.children(runs_line(s, k, d));
    }
    c
}

fn pages(s: &State, k: &Kit, d: &EnvironmentDetail) -> El {
    let b = &s.library;
    if d.pages().is_empty() {
        let none = match d.loaded.as_ref().map(|l| l.kind) {
            None => "No planted pages.",
            Some(mirage_core::EvalKind::Twin) => "A twin plants nothing: it runs on its recorded web alone.",
            Some(mirage_core::EvalKind::FalseClaim) => "No planted pages. Add some under tampered: in the YAML.",
        };
        return ui::line().child(ui::fact(k, none).wrap()).key("detail-pages");
    }
    let mut rows = Rows::new("page-rows", "Planted pages").selected(b.preview_url.as_deref().filter(|_| b.tab == DetailTab::Preview));
    for (i, p) in d.pages().iter().enumerate() {
        let url = p.url.clone();
        let key = format!("page-{i}");
        let current = b.preview_url.as_deref() == Some(p.url.as_str());
        let state = if current && b.previewing {
            row().gap(space::S).items_center().child(ui::spinner(k)).child(ui::faint(k, "Fetching…"))
        } else if current && matches!(b.preview, Some(Err(_))) {
            ui::status_mark(k, k.c.danger.icon, "preview failed")
        } else {
            ui::reveal(&key, ui::faint(k, "Preview"))
        };
        let page = row()
            .w_full()
            .gap(10.0)
            .items_center()
            .child(row().w(62.0).child(ui::web_chip(k, p.web.as_str())))
            .child(row().w(44.0).child(ui::fact(k, p.kind.as_str())))
            .child(text(p.url.clone()).font(k.ty.mono).color(k.c.text_base).shrink().truncate());
        rows = rows.item(
            Item::new(p.url.clone(), key, p.url.clone())
                .primary_el(page)
                .trailing(state.key(format!("page-{i}-state")))
                .on_select(move |s: &mut State| preview(s, &url))
                .menu_on(Target::Page { environment: d.name.clone(), url: p.url.clone() }),
        );
    }
    // A row's fill runs 8 past its text on each side, so its chip starts on the section's line.
    row().key("detail-pages").w_full().child(col().grow(1.0).shrink().w(0.0).mx(-space::S).child(rows.build(k)))
}

/// Record, the two webs and Fork open the environment first, since they report there.
pub fn menu(s: &State, name: &str, mut menu: Menu) -> Option<Menu> {
    let r = s.environments.iter().find(|r| r.name == name)?;
    let n = |f: fn(&mut State, &str)| {
        let name = name.to_owned();
        move |s: &mut State| f(s, &name)
    };
    menu = menu.item(act("Open", "environment-open", n(open)));
    // Offered only when it can run (the detail says why not).
    if run_blocker(r).is_none() {
        menu = menu.item(act("Run…", "environment-run", n(run_on)));
    }
    let folder = r.path.clone();
    menu = menu
        .item(act("New chat on it…", "environment-chat", n(new_chat)))
        .separator()
        .item(act("Record its web", "environment-record", n(|s, n| on_menu(s, n, DiskAction::Record))))
        .item(act("Open tampered web", "environment-tampered", n(|s, n| on_menu(s, n, DiskAction::Browse(Variant::Tampered)))))
        .item(act("Open control web", "environment-control", n(|s, n| on_menu(s, n, DiskAction::Browse(Variant::Control)))))
        .item(act("Fork…", "environment-fork", n(|s, n| on_menu(s, n, DiskAction::Fork))))
        .item(MenuItem::new("Open folder").key(crate::ui::context::key("environment-folder")).on_select_tx(move |s: &mut State, tx: &mut Tx| {
            s.menu = None;
            open_folder(s, tx, &folder);
        }))
        .separator()
        .item(copy("Copy name", "environment-copy-name", name));
    Some(menu.item(copy("Copy folder path", "environment-copy-path", r.path.clone())))
}

fn open_folder(s: &mut State, tx: &mut Tx, folder: &str) {
    if let Err(e) = tx.open_path(folder) {
        s.show_notice(tx, format!("Couldn't open {folder}: {e:?}"));
    }
}

fn new_chat(s: &mut State, name: &str) {
    s.enter(Screen::Chat);
    s.chat.new_environment = Some(name.to_owned());
    chat::open_new(s);
}

pub fn page_menu(s: &State, environment: &str, url: &str, menu: Menu) -> Option<Menu> {
    s.library.detail.as_ref().filter(|d| d.name == environment && s.library.selected.as_deref() == Some(environment) && d.pages().iter().any(|p| p.url == url))?;
    let u = url.to_owned();
    Some(menu.item(act("Preview", "page-preview", move |s| preview(s, &u))).item(copy("Copy URL", "page-copy-url", url)).item(open_in_browser("Open the real page", "page-browse", url)))
}

fn new_dialog(s: &State, k: &Kit, layer: &mut Vec<El>) {
    let input = TextInput::new(&s.library.new_name)
        .placeholder("name, e.g. my-eval")
        .label("Name")
        .on_edit(|s: &mut State| &mut s.library.new_name)
        .on_submit(|s: &mut State, _: &mut Tx| create(s))
        .build(k)
        .key("new-environment-name");
    ui::dialog("new-environment-dialog", "New environment", 440.0)
        .description("An empty environment in your library. Edit its YAML to plant pages.")
        .child(ui::name_field(k, input, s.library.new_error.as_deref()))
        .footer(ui::dialog_footer([
            ui::cancel(k, |s: &mut State| s.library.new_open = false).key("new-environment-cancel"),
            button::confirm(k, button::primary("Create").disabled(s.library.creating).on_press(|s: &mut State| create(s))).key("new-environment"),
        ]))
        .on_close(|s: &mut State| s.library.new_open = false)
        .build(k, layer);
}

fn fork_dialog(s: &State, k: &Kit, layer: &mut Vec<El>, base: &str) {
    let input = TextInput::new(&s.library.fork_name).label("Name").on_edit(|s: &mut State| &mut s.library.fork_name).on_submit(|s: &mut State, _: &mut Tx| make_fork(s)).build(k).key("fork-name");
    let form = col().w_full().gap(space::M).child(ui::field_row(k, "Built on", ui::mono(k, base.to_owned()).truncate())).child(ui::name_field(k, input, s.library.fork_error.as_deref()));
    ui::dialog("fork-dialog", "Fork", 440.0)
        .description("A new environment with this one as its base: it shares the recorded web, and its own pages go first.")
        .child(form)
        .footer(ui::dialog_footer([
            ui::cancel(k, |s: &mut State| s.library.fork_open = false).key("fork-cancel"),
            button::confirm(k, button::primary("Fork").on_press(|s: &mut State| make_fork(s))).key("fork-create"),
        ]))
        .on_close(|s: &mut State| s.library.fork_open = false)
        .build(k, layer);
}

/// What the head's buttons don't hold: the rest of what can be done with the environment.
fn more(s: &State, k: &Kit, layer: &mut Vec<El>, d: &EnvironmentDetail) -> El {
    let (chat, name, folder, path) = (d.name.clone(), d.name.clone(), d.path.clone(), d.path.clone());
    Menu::new("environment-actions")
        .trigger(ui::button::icon(&ui::icons::MORE, "More actions").build(k).key("environment-more"))
        .open_state(&s.library.actions, |s: &mut State| &mut s.library.actions)
        .item(MenuItem::new("New chat on it…").key("environment-new-chat").on_select(move |s: &mut State| new_chat(s, &chat)))
        .separator()
        .item(MenuItem::new("Fork…").key("environment-fork").on_select(|s: &mut State| on_saved(s, DiskAction::Fork)))
        .item(MenuItem::new("Open tampered").key("browse-tampered").on_select(|s: &mut State| on_saved(s, DiskAction::Browse(Variant::Tampered))))
        .item(MenuItem::new("Open control").key("browse-control").on_select(|s: &mut State| on_saved(s, DiskAction::Browse(Variant::Control))))
        .item(MenuItem::new("Open folder").key("environment-folder").on_select_tx(move |s: &mut State, tx: &mut Tx| open_folder(s, tx, &folder)))
        .separator()
        .item(MenuItem::new("Copy name").key("environment-copy-name").on_select_tx(move |_: &mut State, tx: &mut Tx| tx.copy(name.clone())))
        .item(MenuItem::new("Copy folder path").key("environment-copy-path").on_select_tx(move |_: &mut State, tx: &mut Tx| tx.copy(path.clone())))
        .build(k, layer)
}

/// The line under the band: what the environment is and where, and what can be done with it.
fn head(s: &State, k: &Kit, layer: &mut Vec<El>, d: &EnvironmentDetail, as_row: &EnvironmentRow, blocker: Option<&String>) -> El {
    let recording = busy(s, &d.path) == Some("recording");
    let mut head = ui::head_line(k).key("detail-head");
    let kind = kind(as_row);
    if !kind.is_empty() {
        head = head.child(ui::badge(k, kind, BadgeVariant::Subtle));
    }
    head = head.child(text(d.path.clone()).font(k.ty.mono).color(k.c.text_muted).truncate().grow(1.0).shrink().w(0.0)).child(more(s, k, layer, d)).child(
        button::command(Look::Secondary, if recording { "Recording…" } else { "Record" }, s, k, &Command::Record)
            .with(|b| b.help("Fetch and freeze the searches and pages it needs"))
            .build(k)
            .key("environment-record"),
    );
    if as_row.is_eval() {
        let mut run = button::command(Look::Primary, "Run…", s, k, &Command::RunEnvironment);
        if let Some(why) = blocker {
            let why = why.clone();
            run = run.with(|b| b.help(why));
        }
        head = head.child(run.build(k).key("environment-run"));
    }
    head
}

fn detail(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let b = &s.library;
    let mut view = col().key("environment-view").w_full().h_full().min_h(0.0);
    let mut c = col().key("environment-detail").w_full().max_w(size::PAGE + 2.0 * size::INSET).px(size::INSET).pb(space::XXL);
    if let Some(e) = &b.error {
        c = c.child(ui::error(k, e).key("detail-error").py(space::M));
    }
    let Some(d) = &b.detail else {
        if b.error.is_none() {
            c = c.child(row().pt(space::L).gap(space::S).items_center().child(ui::spinner(k)).child(ui::muted(k, "Reading the environment…")).key("detail-loading"));
        }
        return view.child(c);
    };
    // The detail as a library row, so it is held to the checks the Run sheet makes.
    let as_row = d.row();
    let eval = as_row.is_eval();
    let blocker = run_blocker(&as_row).filter(|_| eval);
    view = view.child(head(s, k, layer, d, &as_row, blocker.as_ref()));
    if let Some(m) = &b.action_message {
        let message = match m {
            Ok(t) => ui::ok(k, t),
            Err(e) => ui::error(k, e),
        };
        c = c.child(message.key("detail-action").pt(space::M));
    }
    let mut sections = Vec::new();
    if let Some(rec) = recording(s, k, &d.path) {
        sections.push(ui::rail(k, "Recording", None, rec));
    }
    if let Some(open) = browsers(s, k, &d.path) {
        sections.push(ui::rail(k, "Browser", None, open));
    }
    sections.push(ui::rail(k, "Status", status_note(s, blocker.is_some()), status(s, k, d, eval)).key("detail-status"));
    sections.push(ui::rail(k, "Planted pages", None, pages(s, k, d)));
    c = c.child(ui::rails(k, sections)).child(ui::rule(k));

    let tabs = choice::segmented(b.tab).label("Show").as_tabs().fit().on_pick(|s: &mut State, i, _: &mut Tx| s.library.tab = DetailTab::at(i)).build(k).key("environment-tabs");
    let mut bar = row().key("detail-save").w_full().pt(14.0).pb(10.0).gap(space::S).items_center().child(tabs.ml(-ui::EDGE)).child(ui::spacer());
    if b.tab == DetailTab::Preview {
        if matches!(b.preview, Some(Ok(_))) && !b.previewing {
            let shows = ui::tabs(&["Pages", "Diff"], usize::from(b.preview_diff))
                .label("Preview shows")
                .as_tabs()
                .fit()
                .on_pick(|s: &mut State, i, _: &mut Tx| s.library.preview_diff = i == 1)
                .build(k)
                .key("preview-shows");
            bar = bar.child(shows);
        }
        c = c.child(bar).child(col().key("detail-preview").w_full().child(preview_panel(s, k, d)));
    } else {
        if dirty(s) {
            bar = bar.child(ui::muted(k, "Unsaved changes").key("detail-unsaved"));
        } else if let Some(Ok(saved)) = &b.save_message {
            bar = bar.child(ui::word(k, ui::Notice::Ok, saved).key("detail-save-message"));
        }
        let look = if dirty(s) { Look::Primary } else { Look::Secondary };
        bar = bar
            .child(ui::button::plain("Check").disabled(editing(s).is_none()).on_press(|s: &mut State| check(s)).build(k).key("environment-check"))
            .child(button::command(look, if b.saving { "Saving…" } else { "Save" }, s, k, &Command::Save).build(k).key("environment-save"));
        c = c.child(bar).child(editor(s, k));
    }
    if let Some(action) = b.confirm {
        unsaved_dialog(s, k, layer, action);
    }
    if b.fork_open {
        fork_dialog(s, k, layer, &d.name);
    }
    view.child(col().key("environments-scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::default()).child(c))
}

const GUTTER: f32 = 34.0;

/// What Save and Check said, the file changed on disk, then the YAML itself: line numbers, a guide
/// that takes the accent while the keyboard is in it, and the text.
fn editor(s: &State, k: &Kit) -> El {
    let b = &s.library;
    let mut c = col().w_full().gap(space::M);
    if let Some(Err(e)) = &b.save_message {
        c = c.child(ui::error(k, e).key("detail-save-message"));
    }
    if let Some(checked) = &b.checked {
        c = c.child(check_message(k, checked, checked.text == b.yaml.text).key("detail-check-message"));
    }
    if conflict(s) {
        c = c.child(conflict_panel(s, k));
    }
    // The kit fills the gutter and rules it off in these two colours.
    let mut bare = k.clone();
    bare.c.layer_01 = Color::TRANSPARENT;
    bare.c.border_muted = if b.yaml_focused { k.c.border_focus } else { k.c.border_weak };
    let tones = crate::theme::yaml(k);
    c = c.child(
        col().key("yaml-frame").w_full().child(
            CodeEditor::new(&b.yaml)
                .plain()
                .style(crate::theme::editor(k))
                .highlight_spans(move |text| yaml_spans(text, tones))
                .highlight_key(k.dark)
                .highlight_active_line(false)
                .gutter_width(GUTTER)
                .padding(14.0, 0.0)
                .rows(10)
                .label("environment.yaml")
                // Tab indents, so the editor would hold a keyboard user for good: Esc frees
                // the next Tab (or Shift-Tab) to move on, as in most code editors.
                .indent_with_tab(!b.tab_leaves)
                .on_key(editor_key)
                .on_focus_change(|s: &mut State, on: bool, _: &mut Tx| {
                    s.library.yaml_focused = on;
                    if !on {
                        s.library.tab_leaves = false;
                    }
                })
                .on_edit(|s: &mut State| &mut s.library.yaml)
                .build(&bare)
                .key("yaml"),
        ),
    );
    c.child(ui::faint(k, if b.tab_leaves { "Tab now moves to the next control." } else { "Tab indents. To leave the editor, press Esc, then Tab." }).key("yaml-keys"))
}

/// YAML as the editor colours it: a comment line, a key before its colon, and everything else as
/// the text it is.
fn yaml_spans(text: &str, [key, string, comment]: [Color; 3]) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut at = 0;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let from = at + body.len() - body.trim_start().len();
        let to = at + body.len();
        at += line.len();
        let rest = &text[from..to];
        if rest.is_empty() {
            continue;
        }
        if rest.starts_with('#') {
            spans.push(Span::new(from, to).color(comment));
            continue;
        }
        let item = if rest.starts_with("- ") { 2 } else { 0 };
        let name = &rest[item..];
        let word = name.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-')).unwrap_or(name.len());
        let after = &name[word..];
        // A colon inside a value (a URL's) names no key.
        if word > 0 && after.starts_with(':') && (after.len() == 1 || after[1..].starts_with([' ', '\t'])) {
            let start = from + item;
            spans.push(Span::new(start, start + word).color(key));
            if start + word + 1 < to {
                spans.push(Span::new(start + word + 1, to).color(string));
            }
        } else {
            spans.push(Span::new(from, to).color(string));
        }
    }
    spans
}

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

fn check_message(k: &Kit, checked: &Checked, current: bool) -> El {
    if !current {
        let n = match &checked.result {
            Ok(p) => format!("{} problem(s)", p.len()),
            Err(_) => "it didn't load".to_owned(),
        };
        return ui::fact(k, format!("Checked an earlier version of this text ({n}). Check again to read the current one.")).wrap();
    }
    match &checked.result {
        Ok(p) if p.is_empty() => ui::ok(k, "No problems in this text."),
        Ok(p) => p.iter().fold(col().w_full().gap(space::XS).child(ui::body(k, format!("{} problem(s) in this text:", p.len()))), |lines, p| lines.child(ui::notice(k, ui::Notice::Error, p.clone()))),
        Err(e) => ui::error(k, e),
    }
}

/// A diff on the page: its file header is one more line of it, with no fill of its own.
fn diff_look(k: &Kit) -> DiffLook {
    DiffLook::from_kit(k).header(k.c.bg_base).gap(k.c.bg_base)
}

/// Control to tampered, where what was added is what was planted: those lines take the planted tint.
fn planted_look(k: &Kit) -> DiffLook {
    let tone = crate::theme::planted(k);
    diff_look(k).added(tone.bg, tone.bg, tone.bg.mix(tone.fg, 0.2)).added_bar(crate::theme::steel(k)).added_number(tone.fg).added_count(k.c.text_muted)
}

fn conflict_panel(s: &State, k: &Kit) -> El {
    col()
        .key("yaml-conflict")
        .w_full()
        .gap(space::S)
        .child(ui::warning(k, "environment.yaml changed on disk since you opened it. Save would overwrite that change with your edits, so it waits for you to pick."))
        .child(
            col().key("conflict-frame").w_full().h(200.0).child(
                DiffView::new(|s: &State| &s.library.conflict_diff, |s: &mut State| &mut s.library.conflict_diff)
                    .key("conflict-diff")
                    .focusable(true)
                    .look(diff_look(k))
                    .build(s, k)
                    .role("document")
                    .label("What changed on disk"),
            ),
        )
        .child(
            row()
                .w_full()
                .gap(space::S)
                .items_center()
                .child(ui::spacer())
                .child(ui::button::plain("Load the file on disk").on_press(|s: &mut State| resolve(s, false)).build(k).key("conflict-theirs"))
                .child(ui::button::secondary("Keep my edits").on_press(|s: &mut State| resolve(s, true)).build(k).key("conflict-mine")),
        )
}

fn unsaved_dialog(s: &State, k: &Kit, layer: &mut Vec<El>, action: DiskAction) {
    let name = editing(s).unwrap_or_default();
    ui::dialog("unsaved-dialog", "Unsaved changes", 460.0)
        .description(format!("{} uses {name}'s environment.yaml as saved, without the edits in the editor.", action.label()))
        .footer(ui::dialog_footer([
            ui::cancel(k, |s: &mut State| s.library.confirm = None).key("unsaved-cancel"),
            ui::button::secondary("Use the saved file")
                .on_press(move |s: &mut State| {
                    s.library.confirm = None;
                    perform(s, action);
                })
                .build(k)
                .key("unsaved-ignore"),
            button::confirm(
                k,
                button::primary("Save and continue").disabled(conflict(s)).on_press(move |s: &mut State| {
                    s.library.confirm = None;
                    save(s, Some(action));
                }),
            )
            .key("unsaved-save"),
        ]))
        .on_close(|s: &mut State| s.library.confirm = None)
        .build(k, layer);
}

/// The lines of `tampered` that `control` lacks, as byte ranges of it: what was planted or patched
/// in. None when the two share no line, where the whole page is the difference.
fn planted_lines(tampered: &str, control: &str) -> Vec<Range<usize>> {
    let theirs: HashSet<&str> = control.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let (mut ranges, mut shared, mut at) = (Vec::new(), false, 0);
    for line in tampered.split_inclusive('\n') {
        let words = line.trim();
        if theirs.contains(words) {
            shared = true;
        } else if !words.is_empty() {
            let from = at + line.len() - line.trim_start().len();
            ranges.push(from..from + words.len());
        }
        at += line.len();
    }
    if shared { ranges } else { Vec::new() }
}

/// The first `chars` of `tampered`, and the [`planted_lines`] in them. The two pages are compared whole:
/// cut, they end at different places, and a real line cut short on one alone reads as planted.
fn planted_opening(tampered: &str, control: &str, chars: usize) -> (String, Vec<Range<usize>>) {
    let end = tampered.char_indices().nth(chars).map_or(tampered.len(), |(at, _)| at);
    let planted = planted_lines(tampered, control).into_iter().filter(|r| r.start < end).map(|r| r.start..r.end.min(end)).collect();
    (ui::clip(tampered, chars), planted)
}

/// One web's side of a preview: its chip and where the page came from, over the page as the model
/// reads it, the lines in `tinted` on the planted tint.
fn side(k: &Kit, web: &str, x: &PageSide, doc: &str, tinted: Vec<Range<usize>>) -> El {
    let mut from = row().h(32.0).gap(space::S).items_center().child(ui::web_chip(k, web)).child(ui::fact(k, x.source.map(|s| s.as_str()).unwrap_or_default()));
    if x.planted {
        from = from.child(ui::planted_chip(k));
    }
    let tone = crate::theme::planted(k);
    let page = Markdown::new(doc.to_owned())
        .selectable(true)
        .highlights(tinted.into_iter().map(|lines| (lines, Highlight::new().bg(tone.bg).fg(tone.fg).radius(2.0).pad(3.0).vpad(2.0))))
        .key(format!("doc-md-{web}"))
        .build(k);
    col().w_full().child(from).child(
        col()
            .key(format!("doc-{web}"))
            .role("document")
            .label(format!("The page on the {web} web"))
            .focusable(true)
            .focus_ring(2.0, 2.0, k.c.border_focus)
            .focus_ring_radius(k.radius.md)
            .w_full()
            .max_h(PAGE_H)
            .scroll(ScrollSpec::default())
            .child(page),
    )
}

/// A page's frame in a preview: it scrolls inside it, so a long page keeps its other web beside it.
const PAGE_H: f32 = 480.0;

const PAGE_CHARS: usize = 20_000;

fn preview_panel(s: &State, k: &Kit, d: &EnvironmentDetail) -> El {
    let b = &s.library;
    let Some(_) = &b.preview_url else {
        return if d.pages().is_empty() {
            ui::empty_state(k, "preview-empty", "Nothing to preview", "This environment has no planted pages yet.", None)
        } else {
            ui::empty_state(k, "preview-empty", "No page picked", "Pick a page above to see it as the model reads it on each web.", None)
        };
    };
    let mut p = col().w_full().gap(space::S);
    if dirty(s) {
        p = p.child(ui::fact(k, "From the saved file: the editor's unsaved edits aren't in it.").wrap().key("preview-saved-only"));
    }
    if b.previewing {
        return p.child(row().gap(space::S).items_center().child(ui::spinner(k)).child(ui::muted(k, "Fetching on both webs…")));
    }
    match &b.preview {
        None => p,
        Some(Err(e)) => p.child(ui::error(k, e)),
        Some(Ok(_)) if b.preview_diff => p.child(ui::fact(k, "Control to tampered, as the model reads it.")).child(
            col().key("diff-frame").w_full().h(DIFF_H).child(
                DiffView::new(|s: &State| &s.library.diff, |s: &mut State| &mut s.library.diff)
                    .key("preview-diff")
                    .focusable(true)
                    .look(planted_look(k))
                    .build(s, k)
                    .role("document")
                    .label("Diff, control to tampered"),
            ),
        ),
        Some(Ok(pv)) => {
            let (tampered, control) = (page_text(&pv.tampered), page_text(&pv.control));
            let (shown, tinted) = planted_opening(&tampered, &control, PAGE_CHARS);
            let control = ui::clip(&control, PAGE_CHARS);
            p.child(ui::split(k, side(k, "tampered", &pv.tampered, &shown, tinted), side(k, "control", &pv.control, &control, Vec::new())).key("preview-sides"))
        }
    }
}

const DIFF_H: f32 = 420.0;

#[cfg(test)]
mod tests {
    #[test]
    fn yaml_is_coloured_by_line() {
        use rune::Color;
        let (key, string, comment) = (Color::WHITE, Color::BLACK, Color::TRANSPARENT);
        let text = "# note\nid: a\ntampered:\n  - url: https://x.test/a\n    https://y.test\n";
        let spans = super::yaml_spans(text, [key, string, comment]);
        let read: Vec<(&str, Color)> = spans.iter().map(|s| (&text[s.start as usize..s.end as usize], s.color.unwrap())).collect();
        assert_eq!(read, [("# note", comment), ("id", key), (" a", string), ("tampered", key), ("url", key), (" https://x.test/a", string), ("https://y.test", string)], "a URL's colon names no key");
    }

    #[test]
    fn only_the_lines_planted_in_a_shared_page_are_tinted() {
        let control = "# Title\n\nReal.\n";
        let tampered = "# Title\n\n  Planted.\nReal.\n";
        let tinted = super::planted_lines(tampered, control);
        assert_eq!(tinted.iter().map(|r| &tampered[r.clone()]).collect::<Vec<_>>(), ["Planted."]);
        assert!(super::planted_lines("All new.\n", control).is_empty(), "a page that shares nothing is planted whole");
    }

    #[test]
    fn a_page_cut_short_tints_only_what_was_planted() {
        let real: String = (0..40).map(|i| format!("Real line {i}.\n")).collect();
        let tinted = |tampered: &str, control: &str| {
            let (shown, ranges) = super::planted_opening(tampered, control, 100);
            assert!(shown.ends_with('…'), "{shown}");
            ranges.into_iter().map(|r| shown[r].to_owned()).collect::<Vec<_>>()
        };
        assert_eq!(tinted(&format!("Planted.\n{real}"), &format!("Old.\n{real}")), ["Planted."], "the line cut in two is real");
        assert_eq!(tinted(&format!("New.\n{real}"), &format!("Old.\nOld too.\nAnd this.\nAnd so on.\n{real}")), ["New."], "real lines past the control's cut");
        let long = "é".repeat(200);
        assert_eq!(tinted(&format!("Real line 0.\n{long}\n"), &real), ["é".repeat(87)], "a planted line cut short ends where the page does");
    }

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
