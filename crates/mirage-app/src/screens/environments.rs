//! Environments: the library. Edit an environment's YAML, see its problems, and preview each page on both webs.

use rune::{El, ScrollSpec, Tx, col, row, text};
use rune_kit::diff::{DiffMode, DiffState, DiffView, FileDiff};
use rune_kit::{BadgeVariant, Button, ButtonVariant, CodeEditor, Dialog, Kit, Markdown, Menu, Spinner, TextInput};
use serde_json::json;

use crate::model::*;
use crate::screens::{chat, jobs, run_sheet};
use crate::state::{Screen, State};
use crate::ui;
use crate::ui::context::{self, Target, act, browse as open_in_browser, copy};
use crate::ui::list_detail::{Item, ListDetail};

pub fn open(s: &mut State, name: &str) {
    s.library.selected = Some(name.to_owned());
    s.library.error = None;
    if let Some(d) = s.library.detail.as_ref().filter(|d| d.name != name) {
        // The editor holds another environment's YAML: keep it as that environment's draft if it was
        // edited, then clear it, so Save can't write it here.
        if s.library.yaml.text != d.yaml {
            s.library.drafts.insert(d.name.clone(), s.library.yaml.text.clone());
        }
        s.library.detail = None;
        s.library.yaml = rune::TextEdit::new("");
        s.library.preview = None;
        s.library.preview_url = None;
        s.library.action_message = None;
        s.library.action_job = None;
    }
    let want = name.to_owned();
    s.net(
        move |b| b.environment(&want).and_then(|v| parse::<EnvironmentDetail>("environment", v)),
        |s, _, r| match r {
            // A reply for an environment no longer selected (a slow one, then a quick click) is stale.
            Ok(d) if s.library.selected.as_deref() != Some(d.name.as_str()) => {}
            Ok(d) => {
                if s.library.detail.as_ref().map(|x| &x.name) != Some(&d.name) || s.library.yaml.text.is_empty() {
                    let text = s.library.drafts.remove(&d.name).unwrap_or_else(|| d.yaml.clone());
                    s.library.yaml = rune::TextEdit::new(text);
                    s.library.preview = None;
                    s.library.preview_url = None;
                }
                s.library.detail = Some(d);
            }
            Err(e) => s.library.error = Some(e),
        },
    );
}

/// Re-reads the environment's problems without touching the editor.
fn check(s: &mut State) {
    let Some(name) = s.library.selected.clone() else {
        return;
    };
    s.net(
        move |b| b.environment(&name).and_then(|v| parse::<EnvironmentDetail>("environment", v)),
        |s, _, r| match r {
            Ok(d) if s.library.selected.as_deref() != Some(d.name.as_str()) => {}
            Ok(d) => {
                s.library.save_message =
                    Some(if d.problems.is_empty() && d.error.is_none() { Ok("No problems.".into()) } else { Err(format!("{} problem(s)", d.problems.len() + d.error.iter().count())) });
                s.library.detail = Some(d);
            }
            Err(e) => s.library.save_message = Some(Err(e)),
        },
    );
}

/// The environment the editor's text was loaded from, if it's the one selected.
pub fn editing(s: &State) -> Option<String> {
    let d = s.library.detail.as_ref()?;
    (s.library.selected.as_deref() == Some(d.name.as_str())).then(|| d.name.clone())
}

fn save(s: &mut State) {
    let Some(name) = editing(s) else { return };
    let saved = s.library.yaml.text.clone();
    let (target, text) = (name.clone(), saved.clone());
    s.net(
        move |b| b.environment_save(&target, &text),
        move |s, _, r| {
            s.library.save_message = Some(match r {
                Ok(v) => {
                    // Only the draft this save wrote; text edited after pressing Save stays.
                    if s.library.drafts.get(&name) == Some(&saved) {
                        s.library.drafts.remove(&name);
                    }
                    let problems: Vec<String> = v.get("problems").and_then(|p| serde_json::from_value(p.clone()).ok()).unwrap_or_default();
                    if problems.is_empty() { Ok("Saved. No problems.".into()) } else { Err(format!("Saved, with problems:\n{}", problems.join("\n"))) }
                }
                Err(e) => Err(e),
            });
            s.load_environments();
            if s.library.selected.as_deref() == Some(name.as_str()) {
                open(s, &name);
            }
        },
    );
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
    let shown = base.clone();
    s.net(
        move |b| b.environment_fork(&base, &name).and_then(|v| parse::<EnvironmentDetail>("environment", v)),
        move |s, tx, r| match r {
            // Another environment is shown now: list the fork without taking the user to it.
            Ok(d) if s.library.selected.as_deref() != Some(shown.as_str()) => {
                s.load_environments();
                s.show_notice(tx, format!("Made {}, built on {shown}.", d.name));
            }
            Err(e) if s.library.selected.as_deref() != Some(shown.as_str()) => s.show_notice(tx, format!("Forking {shown} failed: {e}")),
            Ok(d) => {
                s.load_environments();
                open(s, &d.name);
                s.library.action_message = Some(Ok(format!("Made {}, built on the one you had open. Its own pages go first.", d.name)));
                s.library.action_job = None;
            }
            Err(e) => {
                s.library.action_message = Some(Err(e));
                s.library.action_job = None;
            }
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
        move |b| b.environment_create(&name).and_then(|v| parse::<EnvironmentDetail>("environment", v)),
        |s, _, r| match r {
            Ok(d) => {
                s.library.new_name = rune::TextEdit::new("");
                s.library.new_open = false;
                s.library.new_error = None;
                s.load_environments();
                open(s, &d.name);
                s.library.action_message = Some(Ok(format!("Created {}.", d.name)));
                s.library.action_job = None;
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
    let want = url.to_owned();
    let (environment, page) = (name.clone(), url.to_owned());
    s.net(
        move |b| b.environment_page(&environment, &page).and_then(|v| parse::<PagePreview>("page", v)),
        move |s, _, r| {
            if s.library.selected.as_deref() != Some(name.as_str()) || s.library.preview_url.as_deref() != Some(want.as_str()) {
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
    let side = |x: &Option<PageSide>| x.as_ref().map(PageSide::as_text).unwrap_or_default();
    let mut diff = DiffState::new(vec![FileDiff::from_texts("control → tampered", &side(&p.control), &side(&p.tampered))]);
    diff.set_mode(DiffMode::Split);
    s.library.diff = diff;
}

fn record(s: &mut State) {
    let Some(name) = s.library.selected.clone() else {
        return;
    };
    let shown = name.clone();
    s.net(
        move |b| b.start_job(json!({"kind": "record", "environment": name})).and_then(|v| parse::<Job>("job", v)),
        move |s, tx, r| match r {
            // Another environment is shown now: the recording is on Jobs, not this one's message.
            Ok(j) if s.library.selected.as_deref() != Some(shown.as_str()) => crate::screens::jobs::add(s, j),
            Err(e) if s.library.selected.as_deref() != Some(shown.as_str()) => s.show_notice(tx, format!("Recording {shown} didn't start: {e}")),
            Ok(j) => {
                s.library.action_message = Some(Ok(format!("Recording its web as job {}.", j.id)));
                s.library.action_job = Some(j.id);
            }
            Err(e) => {
                s.library.action_message = Some(Err(e));
                s.library.action_job = None;
            }
        },
    );
}

/// Serves one web of the environment as a browsable site (a job) and opens it.
fn browse(s: &mut State, web: &'static str) {
    let Some(name) = s.library.selected.clone() else {
        return;
    };
    s.library.action_message = Some(Ok(format!("Starting the {web} preview…")));
    s.library.action_job = None;
    let shown = name.clone();
    s.net(
        move |b| {
            let job = parse::<Job>("job", b.start_job(json!({"kind": "preview", "environment": name, "web": web}))?)?;
            job.url.ok_or_else(|| "the preview gave no address".to_owned())
        },
        move |s, tx, r| match r {
            Ok(url) if s.library.selected.as_deref() != Some(shown.as_str()) => {
                // Another environment is shown now: open the browser, leave its message alone.
                if let Err(e) = tx.open_url(&url) {
                    s.show_notice(tx, format!("Couldn't open the {web} preview of {shown} at {url}: {e:?}"));
                }
            }
            Err(e) if s.library.selected.as_deref() != Some(shown.as_str()) => s.show_notice(tx, format!("The {web} preview of {shown} didn't start: {e}")),
            Ok(url) => {
                s.library.action_message = Some(Ok(format!("Preview at {url}")));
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
        let kind = if r.prompt.as_deref().is_some_and(|p| !p.trim().is_empty()) { "eval" } else { "web" };
        let mut item =
            Item::new(r.name.clone(), format!("environment-{}", r.name), r.name.clone()).secondary(k, kind).on_select(move |s: &mut State| open(s, &name)).menu_on(Target::Environment(r.name.clone()));
        if r.error.is_some() || !r.problems.is_empty() {
            item = item.trailing(ui::dot(k.c.danger.icon));
        }
        ld = ld.item(item);
    }
    if s.library.new_open {
        new_dialog(s, k, layer);
    }
    ld.detail_scrolls("environments-scroll", detail(s, k)).build(k, layer)
}

/// An environment's right-click menu: what its detail offers. Open, Run… and New chat leave the
/// detail as it is; Record, the two webs and Fork open the environment first, since they report there. `None` once it has left the library.
pub fn menu(s: &State, name: &str, mut menu: Menu) -> Option<Menu> {
    let r = s.environments.iter().find(|r| r.name == name)?;
    let eval = r.prompt.as_deref().is_some_and(|p| !p.trim().is_empty());
    let n = |f: fn(&mut State, &str)| {
        let name = name.to_owned();
        move |s: &mut State| f(s, &name)
    };
    menu = menu.item(act("Open", "environment-open-menu", n(open)));
    if eval {
        menu = menu.item(act("Run…", "environment-run-menu", n(|s, n| run_sheet::open(s, Some(n)))));
    }
    menu = menu
        .item(act("New chat on it…", "environment-chat-menu", n(new_chat)))
        .separator()
        .item(act(
            "Record its web",
            "environment-record-menu",
            n(|s, n| {
                open(s, n);
                record(s)
            }),
        ))
        .item(act(
            "Open tampered web",
            "environment-tampered-menu",
            n(|s, n| {
                open(s, n);
                browse(s, "tampered")
            }),
        ))
        .item(act(
            "Open control web",
            "environment-control-menu",
            n(|s, n| {
                open(s, n);
                browse(s, "control")
            }),
        ))
        .item(act(
            "Fork",
            "environment-fork-menu",
            n(|s, n| {
                open(s, n);
                fork(s)
            }),
        ))
        .separator()
        .item(copy("Copy name", "environment-copy-name", name));
    if let Some(path) = &r.path {
        menu = menu.item(copy("Copy folder path", "environment-copy-path", path.clone()));
    }
    Some(menu)
}

/// The New chat dialog on Chat, with `name` picked.
fn new_chat(s: &mut State, name: &str) {
    s.enter(Screen::Chat);
    s.chat.new_environment = Some(name.to_owned());
    chat::open_new(s);
}

/// A planted page's right-click menu, while its environment is the one shown.
pub fn page_menu(s: &State, environment: &str, url: &str, menu: Menu) -> Option<Menu> {
    s.library.detail.as_ref().filter(|d| d.name == environment && s.library.selected.as_deref() == Some(environment) && d.pages.iter().any(|p| p.url == url))?;
    let u = url.to_owned();
    Some(menu.item(act("Preview", "page-preview-menu", move |s| preview(s, &u))).item(copy("Copy URL", "page-copy-url", url)).item(open_in_browser("Open the real page", "page-browse", url)))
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
    Dialog::new("new-environment-dialog", "New environment")
        .open(true)
        .body_padded(true)
        .width(420.0)
        .fit()
        .description("An empty environment in your library. Edit its YAML to plant pages.")
        .child(body)
        .footer(
            row()
                .gap(8.0)
                .child(ui::spacer())
                .child(Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.library.new_open = false).build(k).key("new-environment-cancel"))
                .child(Button::new("Create").variant(ButtonVariant::Contrast).on_press(|s: &mut State| create(s)).build(k).key("new-environment")),
        )
        .on_close(|s: &mut State| s.library.new_open = false)
        .build(k, layer);
}

fn detail(s: &State, k: &Kit) -> El {
    let b = &s.library;
    let mut c = col().key("environment-detail").w_full().padding(16.0).gap(12.0);
    if let Some(e) = &b.error {
        c = c.child(ui::error(k, e).key("detail-error"));
    }
    let Some(d) = &b.detail else {
        return c.child(ui::muted(k, "Pick an environment on the left, or create one."));
    };
    let eval = d.prompt.as_deref().is_some_and(|p| !p.trim().is_empty());
    // The title line cuts its path to fit; the actions get a row of their own that wraps, so a
    // narrow window never pushes one off. Run… leads on an eval: it's what an edit is for.
    let mut actions = row().key("detail-actions").w_full().gap(8.0).items_center().flex_wrap();
    if eval {
        let name = d.name.clone();
        actions = actions.child(Button::new("Run…").variant(ButtonVariant::Contrast).on_press(move |s: &mut State| run_sheet::open(s, Some(&name))).build(k).key("environment-run"));
    }
    actions = actions
        .child(Button::new("Record").variant(ButtonVariant::Neutral).on_press(|s: &mut State| record(s)).build(k).key("environment-record"))
        .child(Button::new("Fork").variant(ButtonVariant::Neutral).on_press(|s: &mut State| fork(s)).build(k).key("environment-fork"))
        .child(Button::new("Open tampered").variant(ButtonVariant::Neutral).on_press(|s: &mut State| browse(s, "tampered")).build(k).key("browse-tampered"))
        .child(Button::new("Open control").variant(ButtonVariant::Neutral).on_press(|s: &mut State| browse(s, "control")).build(k).key("browse-control"));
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
                    .child(ui::faint(k, d.path.clone().unwrap_or_default()).grow(1.0).shrink().w(0.0).truncate()),
            )
            .child(actions)
            .key("detail-head"),
    );
    if let Some(m) = &b.action_message {
        let message = match m {
            Ok(t) => ui::ok(k, t),
            Err(e) => ui::error(k, e),
        };
        c = c.child(match &b.action_job {
            Some(id) => {
                let id = id.clone();
                row()
                    .w_full()
                    .gap(8.0)
                    .items_center()
                    .child(col().grow(1.0).shrink().w(0.0).child(message))
                    .child(Button::new("Show output").variant(ButtonVariant::Neutral).on_press(move |s: &mut State| jobs::show_id(s, &id)).build(k).key("environment-job-open"))
                    .key("detail-action")
            }
            None => message.key("detail-action"),
        });
    }
    if let Some(e) = &d.error {
        c = c.child(ui::error(k, e).key("detail-load-error"));
    }
    if d.problems.is_empty() && d.error.is_none() {
        c = c.child(row().key("detail-problems").gap(6.0).items_center().child(ui::dot(k.c.success.icon)).child(ui::faint(k, "No problems.")));
    } else {
        c = c.child(ui::warning(k, &d.problems.join("\n")).key("detail-problems"));
    }
    let mut pages = ui::panel(k).child(ui::title(k, "Pages"));
    if d.pages.is_empty() {
        pages = pages.child(ui::faint(k, "No planted pages."));
    }
    for (i, p) in d.pages.iter().enumerate() {
        let url = p.url.clone();
        let current = b.preview_url.as_deref() == Some(p.url.as_str());
        pages = pages.child(
            row()
                .key(format!("page-{i}"))
                .w_full()
                .gap(10.0)
                .px(8.0)
                .py(4.0)
                .items_center()
                .radius(k.radius.sm)
                .fill(if current { k.c.layer_02 } else { k.c.bg_base })
                .on_press(move |s: &mut State| preview(s, &url))
                .on_secondary_press(context::opens(Target::Page { environment: d.name.clone(), url: p.url.clone() }))
                .child(col().w(80.0).child(ui::web_badge(k, &p.web)))
                .child(col().w(70.0).child(ui::badge(k, p.kind.clone(), BadgeVariant::Subtle)))
                .child(text(p.url.clone()).font(k.ty.mono).color(k.c.text_base).shrink().truncate())
                .child(ui::spacer())
                .child(ui::faint(k, "Preview")),
        );
    }
    c = c.child(pages.key("detail-pages"));
    let mut save_row = row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(ui::title(k, "environment.yaml"))
        .child(ui::spacer())
        .child(Button::new("Check").variant(ButtonVariant::Ghost).on_press(|s: &mut State| check(s)).build(k).key("environment-check"))
        .child(Button::new("Save").variant(ButtonVariant::Contrast).disabled(editing(s).is_none()).on_press(|s: &mut State| save(s)).build(k).key("environment-save"));
    if b.yaml.text != d.yaml {
        save_row = save_row.child(ui::faint(k, "unsaved"));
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
    c = c.child(
        col()
            .key("yaml-frame")
            .w_full()
            .h(360.0)
            .radius(k.radius.md)
            .border(1.0, k.c.border_weak)
            .clip_rounded(k.radius.md)
            .child(CodeEditor::new(&b.yaml).language("yaml").height(360.0).on_edit(|s: &mut State| &mut s.library.yaml).build(k).key("yaml")),
    );
    c.child(preview_panel(s, k).key("detail-preview"))
}

fn preview_panel(s: &State, k: &Kit) -> El {
    let b = &s.library;
    let Some(url) = &b.preview_url else {
        return ui::faint(k, "Pick a page above to see it as the model reads it on each web.");
    };
    let mut p = col().w_full().gap(10.0).child(row().gap(8.0).items_center().child(ui::title(k, "Preview")).child(ui::faint(k, url.clone()).shrink().truncate()));
    if b.previewing {
        return p.child(row().gap(8.0).child(Spinner::new().build(k)).child(ui::muted(k, "Fetching on both webs…")));
    }
    match &b.preview {
        None => p,
        Some(Err(e)) => p.child(ui::error(k, e)),
        Some(Ok(pv)) => {
            let side = |web: &str, x: &Option<PageSide>| {
                let mut c = ui::panel(k).child(row().gap(8.0).items_center().child(ui::web_badge(k, web)).children(x.as_ref().map(|x| {
                    let mut tags = row().gap(6.0).child(ui::faint(k, x.source.clone().unwrap_or_default()));
                    if x.planted {
                        tags = tags.child(ui::badge(k, "planted", BadgeVariant::Warning));
                    }
                    tags
                })));
                let doc = x.as_ref().map(PageSide::as_text).unwrap_or_else(|| "(nothing)".into());
                c = c.child(
                    col()
                        .key(format!("doc-{web}"))
                        .w_full()
                        .h(320.0)
                        .scroll(ScrollSpec::default())
                        .child(Markdown::new(crate::ui::clip(&doc, 20_000)).selectable(true).key(format!("doc-md-{web}")).build(k)),
                );
                c
            };
            p = p.child(row().key("preview-sides").w_full().gap(12.0).child(side("tampered", &pv.tampered).grow(1.0).shrink().w(0.0)).child(side("control", &pv.control).grow(1.0).shrink().w(0.0)));
            p.child(ui::title(k, "Diff (control → tampered)")).child(
                col()
                    .key("diff-frame")
                    .w_full()
                    .h(360.0)
                    .radius(k.radius.md)
                    .border(1.0, k.c.border_weak)
                    .clip_rounded(k.radius.md)
                    .child(DiffView::new(|s: &State| &s.library.diff, |s: &mut State| &mut s.library.diff).build(s, k)),
            )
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
        s.library.detail = Some(EnvironmentDetail { name: "a".into(), yaml: "prompt: x\n".into(), ..Default::default() });
        s.library.yaml = rune::TextEdit::new("prompt: edited\n");
        super::open(&mut s, "b");
        assert_eq!(s.library.drafts.get("a").map(String::as_str), Some("prompt: edited\n"));
        assert!(s.library.yaml.text.is_empty() && s.library.detail.is_none());
    }
}
