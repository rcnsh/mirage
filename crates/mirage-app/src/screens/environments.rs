//! Environments: the library. Edit an environment's YAML, see its problems, and preview each page on both webs.

use rune::{El, ScrollSpec, Tx, col, row, text};
use rune_kit::diff::{DiffMode, DiffState, DiffView, FileDiff};
use rune_kit::{BadgeVariant, Button, ButtonVariant, CodeEditor, Kit, Markdown, Menu, Spinner, TextInput};

use crate::backend::jobs::JobRequest;

use crate::model::*;
use crate::screens::jobs::Viewer;
use crate::screens::{chat, jobs, run_sheet};
use crate::state::{Screen, State};
use crate::theme::space;
use crate::ui;
use crate::ui::choice::{self, Choice};
use crate::ui::context::{Target, act, browse as open_in_browser, copy};
use crate::ui::list_detail::{Item, ListDetail, Rows};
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

fn folder_of(d: &EnvironmentDetail) -> String {
    d.path.clone()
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
    let Some(d) = s.library.detail.clone() else { return };
    let base = base(s).to_owned();
    if s.library.yaml.text != base {
        let key = folder_of(&d);
        s.library.drafts.insert(key, Draft { text: s.library.yaml.text.clone(), base });
    }
}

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

pub fn library_changed(s: &mut State) {
    leave_detail(s);
    s.library.selected = None;
    s.library.error = None;
    s.load_environments();
}

pub fn web_changed(s: &mut State) {
    s.library.shown.bump();
    s.library.preview = None;
    s.library.preview_url = None;
    s.library.previewing = false;
}

/// A later load follows the file while the editor is clean and leaves unsaved text alone, which
/// shows the conflict when the file changed under it.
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

/// A reply after the user moved to another environment reports in the app's notice.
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

/// On another environment than the one open, it waits until that one has opened and its kept
/// draft (whose unsaved edits the action wouldn't see) is back in the editor.
pub fn on_menu(s: &mut State, name: &str, action: DiskAction) {
    if editing(s).as_deref() == Some(name) {
        on_saved(s, action);
    } else {
        open(s, name);
        s.library.after_load = Some((s.library.shown, action));
    }
}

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

fn list(s: &State, k: &Kit) -> ListDetail {
    let mut ld = ListDetail::new("environments", "environment-list", "Environments")
        .heads("Name", "Kind")
        .new_action("environment-new", "New environment", |s: &mut State| {
            s.library.new_error = None;
            s.library.new_open = true;
        })
        .empty("No environments yet", "An environment is a recorded web and the pages planted on it.")
        .selected(s.library.selected.as_deref());
    for r in &s.environments {
        let name = r.name.clone();
        let kind = if r.is_eval() { "eval" } else { "web" };
        let mut item =
            Item::new(r.name.clone(), format!("environment-{}", r.name), r.name.clone()).secondary(k, kind).on_select(move |s: &mut State| open(s, &name)).menu_on(Target::Environment(r.name.clone()));
        // Said in words as well as red, so it reads without its colour.
        if r.error.is_some() {
            item = item.trailing(ui::status_mark(k, k.c.danger.icon, "doesn't load")).mark(ui::dot(k.c.danger.icon), "doesn't load");
        } else if let Some(problems) = r.problems.as_ref().filter(|p| !p.is_empty()) {
            let word = if problems.len() == 1 { "1 problem" } else { "problems" };
            item = item.trailing(ui::status_mark(k, k.c.danger.icon, word)).mark(ui::dot(k.c.danger.icon), word);
        } else if let Some(word) = busy(s, &r.path) {
            item = item.trailing(ui::status_mark(k, ui::running(k), word)).mark(ui::spinner(k), word);
        }
        ld = ld.item(item);
    }
    ld
}

/// The environments, for the sidebar.
pub fn nested(s: &State, k: &Kit) -> Option<El> {
    list(s, k).nested(k)
}

/// Back to the list of environments. What was typed stays, as it does on opening another.
pub fn close(s: &mut State) {
    leave_detail(s);
    s.library.selected = None;
    s.library.error = None;
}

pub fn crumbs(s: &State) -> Crumbs {
    let Some(name) = s.library.selected.as_deref() else { return Crumbs::screen("Environments") };
    let [previous, next] = crate::shell::steps(&s.environment_names(), name, open);
    Crumbs::open("environment-crumbs", vec![Crumb::link("environment-crumbs-0", "Environments", |s: &mut State| close(s)), Crumb::here(name)]).step(previous, next)
}

pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let mut ld = list(s, k);
    if s.library.new_open {
        new_dialog(s, k, layer);
    }
    if s.library.selected.is_some() {
        ld = ld.detail_scrolls("environments-scroll", detail(s, k, layer));
    } else if let Some(e) = &s.library.error {
        ld = ld.notice(ui::error(k, e).key("detail-error"));
    }
    ld.build(k)
}

fn busy(s: &State, path: &str) -> Option<&'static str> {
    let on = |j: &&JobInfo| j.running() && j.spec.environments().iter().any(|e| std::path::Path::new(path) == e);
    let going: Vec<&JobInfo> = s.jobs.jobs.iter().filter(on).collect();
    [("record", "recording"), ("run", "running"), ("preview", "browser open")].into_iter().find(|(kind, _)| going.iter().any(|j| j.spec.kind() == *kind)).map(|(_, word)| word)
}

fn work(s: &State, k: &Kit, path: &str) -> Vec<El> {
    let here = |j: &&JobInfo| j.spec.environments().iter().any(|e| std::path::Path::new(path) == e);
    let mut out = Vec::new();
    if let Some(j) = s.jobs.jobs.iter().filter(here).find(|j| matches!(j.spec, crate::backend::jobs::JobSpec::Record { .. })) {
        let open = s.library.output.job.as_deref() == Some(j.id.as_str());
        let (id, cancel) = (j.id.clone(), j.id.clone());
        let title = if j.running() { "Recording the web" } else { "Recorded the web" };
        let mut rec = Output::new("environment-recording", title, |s: &State| &s.library.output.log).open(open).toggle(move |s: &mut State| {
            if s.library.output.job.as_deref() == Some(id.as_str()) {
                jobs::unfollow(s, Viewer::Recording);
            } else {
                jobs::follow(s, Viewer::Recording, &id);
            }
        });
        // An ended recording says how it ended in a word (done, partial, cancelled), so its dot's
        // colour is never the only sign; the summary says what it recorded.
        if !j.running() {
            rec = rec.status(jobs::status_badge(k, j.status));
        }
        rec = match &j.summary {
            Some(summary) => rec.status(ui::status_note(k, jobs::summary_tone(k, j.status), ui::sentence(summary))),
            None if j.running() => rec.status(ui::status_mark(k, ui::running(k), "running")),
            None => rec,
        };
        if j.running() {
            rec = rec.action(ui::stop(k, "Cancel", move |s: &mut State| jobs::cancel(s, cancel.clone())).key("environment-recording-cancel"));
        }
        out.push(rec.build(s, k));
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
        line = line.child(ui::stop(k, "Close", move |s: &mut State| jobs::cancel(s, id.clone())).key(format!("environment-browser-{web}-close")));
        out.push(line);
    }
    out
}

fn strip(k: &Kit, tone: rune::Color) -> El {
    ui::frame_row(k).gap(space::S).items_center().px(space::M).py(space::S).fill(k.c.layer_01).child(ui::dot(tone).a11y_hidden())
}

fn runs_line(s: &State, k: &Kit, d: &EnvironmentDetail) -> Option<El> {
    let id = d.loaded.as_ref().map_or(d.name.as_str(), |l| l.id.as_str());
    // A run going is on Runs as its own row: the log it is writing isn't a run of this eval yet.
    let mine: Vec<&RunSummary> = crate::screens::runs::finished(s).into_iter().filter_map(RunRow::summary).filter(|r| r.environment == id && r.chat.is_none()).collect();
    let latest = mine.first()?;
    let n = mine.len();
    let file = latest.file.clone();
    let result = crate::screens::runs::delta_view(latest).text;
    Some(
        ui::frame_row(k)
            .key("environment-runs")
            .gap(space::S)
            .items_center()
            .px(space::M)
            .py(space::S)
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
            ui::button::primary("Create").on_press(|s: &mut State| create(s)).build(k).key("new-environment"),
        ]))
        .on_close(|s: &mut State| s.library.new_open = false)
        .build(k, layer);
}

fn detail(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let b = &s.library;
    let mut c = col().key("environment-detail").w_full().px(crate::theme::size::INSET).pb(space::XXL).gap(space::SECTION);
    if let Some(e) = &b.error {
        c = c.child(ui::error(k, e).key("detail-error"));
    }
    let Some(d) = &b.detail else { return c };
    // The detail as a library row, so it is held to the checks the Run sheet makes.
    let as_row = d.row();
    let eval = as_row.is_eval();
    let blocker = run_blocker(&as_row).filter(|_| eval);
    let mut actions = row().key("detail-actions").w_full().gap(8.0).items_center().flex_wrap();
    if eval {
        actions = actions.child(ui::button::primary("Run…").disabled(blocker.is_some()).on_press(|s: &mut State| on_saved(s, DiskAction::Run)).build(k).key("environment-run"));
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
        c = c.child(ui::status_mark(k, k.c.success.icon, format!("{whose}No problems.")).key("detail-problems"));
    } else {
        c = c.child(ui::warning(k, &format!("{whose}{}", d.problems().join("\n"))).key("detail-problems"));
    }
    let mut pages = ui::panel(k).child(ui::title(k, "Pages"));
    if d.pages().is_empty() {
        pages = pages.child(ui::empty(k, "No planted pages."));
    }
    let mut rows = Rows::new("page-rows", "Pages").selected(b.preview_url.as_deref());
    for (i, p) in d.pages().iter().enumerate() {
        let url = p.url.clone();
        let current = b.preview_url.as_deref() == Some(p.url.as_str());
        let state = if current && b.previewing {
            row().gap(space::S).items_center().child(Spinner::new().build(k)).child(ui::faint(k, "Fetching…"))
        } else if current && matches!(b.preview, Some(Err(_))) {
            ui::badge(k, "preview failed", BadgeVariant::Danger)
        } else if current && b.tab == DetailTab::Preview {
            ui::faint(k, "Shown below")
        } else {
            ui::faint(k, "Preview")
        };
        let line = row()
            .w_full()
            .gap(space::M)
            .items_center()
            .child(row().w(80.0).child(ui::web_chip(k, p.web.as_str())))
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
        .child(ui::button::primary(if b.saving { "Saving…" } else { "Save" }).disabled(editing(s).is_none() || b.saving).on_press(|s: &mut State| save(s, None)).build(k).key("environment-save"));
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
        ui::well(k).key("yaml-frame").h(360.0).child(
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

fn conflict_panel(s: &State, k: &Kit) -> El {
    ui::panel(k)
        .key("yaml-conflict")
        .child(ui::warning(k, "environment.yaml changed on disk since you opened it. Save would overwrite that change with your edits, so it waits for you to pick."))
        .child(
            ui::well(k).key("conflict-frame").h(200.0).child(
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
                .child(ui::button::primary("Keep my edits").on_press(|s: &mut State| resolve(s, true)).build(k).key("conflict-mine")),
        )
}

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
            ui::button::primary("Save and continue")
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
    let mut p = col().w_full().gap(space::M).child(row().gap(space::S).items_center().child(ui::title(k, "Preview")).child(ui::faint(k, url.clone()).shrink().truncate()));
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
                let mut tags = row().gap(space::S).child(ui::faint(k, x.source.map(|s| s.as_str()).unwrap_or_default()));
                if x.planted {
                    tags = tags.child(ui::planted_chip(k));
                }
                let mut c = ui::panel(k).child(row().gap(8.0).items_center().child(ui::web_chip(k, web)).child(tags));
                let doc = page_text(x);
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
            p = p.child(
                row().key("preview-sides").w_full().gap(space::COLUMNS).child(side("tampered", &pv.tampered).grow(1.0).shrink().w(0.0)).child(side("control", &pv.control).grow(1.0).shrink().w(0.0)),
            );
            p.child(ui::title(k, "Diff (control → tampered)")).child(ui::well(k).key("diff-frame").h(360.0).child(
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
