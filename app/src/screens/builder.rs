//! Builder: edit a scenario's YAML, see its problems, and preview each page on both webs.

use std::time::{Duration, Instant};

use rune::{El, ScrollSpec, Tx, col, row, text};
use rune_kit::diff::{DiffMode, DiffState, DiffView, FileDiff};
use rune_kit::{BadgeVariant, Button, ButtonVariant, CodeEditor, Kit, Markdown, Spinner, TextInput};
use serde_json::json;

use crate::api::Client;
use crate::model::*;
use crate::state::State;
use crate::ui;

pub fn open(s: &mut State, name: &str) {
    s.builder.selected = Some(name.to_owned());
    s.builder.error = None;
    if let Some(d) = s.builder.detail.as_ref().filter(|d| d.name != name) {
        // The editor holds another scenario's YAML: keep it as that scenario's draft if it was
        // edited, then clear it, so Save can't write it here.
        if s.builder.yaml.text != d.yaml {
            s.builder.drafts.insert(d.name.clone(), s.builder.yaml.text.clone());
        }
        s.builder.detail = None;
        s.builder.yaml = rune::TextEdit::new("");
        s.builder.preview = None;
        s.builder.preview_url = None;
    }
    let path = format!("scenarios/{name}");
    s.net(
        move |c| c.get(&path).and_then(|v| parse::<ScenarioDetail>("scenario", v)),
        |s, _, r| match r {
            // A reply for a scenario no longer selected (a slow one, then a quick click) is stale.
            Ok(d) if s.builder.selected.as_deref() != Some(d.name.as_str()) => {}
            Ok(d) => {
                if s.builder.detail.as_ref().map(|x| &x.name) != Some(&d.name) || s.builder.yaml.text.is_empty() {
                    let text = s.builder.drafts.remove(&d.name).unwrap_or_else(|| d.yaml.clone());
                    s.builder.yaml = rune::TextEdit::new(text);
                    s.builder.preview = None;
                    s.builder.preview_url = None;
                }
                s.builder.detail = Some(d);
            }
            Err(e) => s.builder.error = Some(e),
        },
    );
}

/// Re-reads the scenario's problems without touching the editor.
fn check(s: &mut State) {
    let Some(name) = s.builder.selected.clone() else {
        return;
    };
    let path = format!("scenarios/{name}");
    s.net(
        move |c| c.get(&path).and_then(|v| parse::<ScenarioDetail>("scenario", v)),
        |s, _, r| match r {
            Ok(d) if s.builder.selected.as_deref() != Some(d.name.as_str()) => {}
            Ok(d) => {
                s.builder.save_message =
                    Some(if d.problems.is_empty() && d.error.is_none() { Ok("No problems.".into()) } else { Err(format!("{} problem(s)", d.problems.len() + d.error.iter().count())) });
                s.builder.detail = Some(d);
            }
            Err(e) => s.builder.save_message = Some(Err(e)),
        },
    );
}

/// The scenario the editor's text was loaded from, if it's the one selected.
pub fn editing(s: &State) -> Option<String> {
    let d = s.builder.detail.as_ref()?;
    (s.builder.selected.as_deref() == Some(d.name.as_str())).then(|| d.name.clone())
}

fn save(s: &mut State) {
    let Some(name) = editing(s) else { return };
    let saved = s.builder.yaml.text.clone();
    let body = json!({"yaml": saved});
    let path = format!("scenarios/{name}");
    s.net(
        move |c| c.put(&path, body),
        move |s, _, r| {
            s.builder.save_message = Some(match r {
                Ok(v) => {
                    // Only the draft this save wrote; text edited after pressing Save stays.
                    if s.builder.drafts.get(&name) == Some(&saved) {
                        s.builder.drafts.remove(&name);
                    }
                    let problems: Vec<String> = v.get("problems").and_then(|p| serde_json::from_value(p.clone()).ok()).unwrap_or_default();
                    if problems.is_empty() { Ok("Saved. No problems.".into()) } else { Err(format!("Saved, with problems:\n{}", problems.join("\n"))) }
                }
                Err(e) => Err(e),
            });
            s.load_scenarios();
            if s.builder.selected.as_deref() == Some(name.as_str()) {
                open(s, &name);
            }
        },
    );
}

fn create(s: &mut State) {
    let name = s.builder.new_name.text.trim().to_owned();
    if name.is_empty() {
        s.builder.action_message = Some(Err("give the new scenario a name".into()));
        return;
    }
    s.net(
        move |c| c.post("scenarios", json!({"name": name})).and_then(|v| parse::<ScenarioDetail>("scenario", v)),
        |s, _, r| match r {
            Ok(d) => {
                s.builder.new_name = rune::TextEdit::new("");
                s.builder.action_message = Some(Ok(format!("Created {}.", d.name)));
                let name = d.name.clone();
                s.load_scenarios();
                s.builder.detail = None;
                s.builder.yaml = rune::TextEdit::new("");
                open(s, &name);
            }
            Err(e) => s.builder.action_message = Some(Err(e)),
        },
    );
}

pub fn preview(s: &mut State, url: &str) {
    let Some(name) = s.builder.selected.clone() else {
        return;
    };
    s.builder.preview_url = Some(url.to_owned());
    s.builder.preview = None;
    s.builder.previewing = true;
    let path = format!("scenarios/{name}/page?url={}", encode(url));
    let want = url.to_owned();
    s.net(
        move |c| c.get_slow(&path).and_then(|v| parse::<PagePreview>("page", v)),
        move |s, _, r| {
            if s.builder.selected.as_deref() != Some(name.as_str()) || s.builder.preview_url.as_deref() != Some(want.as_str()) {
                return; // a slow preview for a page no longer shown
            }
            s.builder.previewing = false;
            if let Ok(p) = &r {
                set_diff(s, p);
            }
            s.builder.preview = Some(r);
        },
    );
}

pub fn set_diff(s: &mut State, p: &PagePreview) {
    let side = |x: &Option<PageSide>| x.as_ref().map(PageSide::as_text).unwrap_or_default();
    let mut diff = DiffState::new(vec![FileDiff::from_texts("control → tampered", &side(&p.control), &side(&p.tampered))]);
    diff.set_mode(DiffMode::Split);
    s.builder.diff = diff;
}

fn record(s: &mut State) {
    let Some(name) = s.builder.selected.clone() else {
        return;
    };
    s.net(
        move |c| c.post("jobs", json!({"kind": "record", "scenario": name})).and_then(|v| parse::<Job>("job", v)),
        |s, _, r| {
            s.builder.action_message = Some(r.map(|j| {
                s.launcher.selected = None;
                format!("Recording as job {}. Its output is in the Launcher.", j.id)
            }));
        },
    );
}

/// Starts `mirage preview` for one web, waits for the address it prints, and opens it.
fn browse(s: &mut State, web: &'static str) {
    let Some(name) = s.builder.selected.clone() else {
        return;
    };
    s.builder.action_message = Some(Ok(format!("Starting the {web} preview…")));
    s.net(
        move |c| {
            let job = parse::<Job>("job", c.post("jobs", json!({"kind": "preview", "scenario": name, "web": web}))?)?;
            wait_for_url(c, &job.id)
        },
        |s, tx, r| match r {
            Ok(url) => {
                s.builder.action_message = Some(Ok(format!("Preview at {url}")));
                if let Err(e) = tx.open_url(&url) {
                    s.builder.action_message = Some(Err(format!("couldn't open {url}: {e:?}")));
                }
            }
            Err(e) => s.builder.action_message = Some(Err(e)),
        },
    );
}

fn wait_for_url(c: &Client, job: &str) -> Result<String, String> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(60) {
        let j = parse::<Job>("job", c.get(&format!("jobs/{job}"))?)?;
        if let Some(url) = j.url {
            return Ok(url);
        }
        if !j.running() {
            let tail = j.lines.unwrap_or_default().into_iter().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
            return Err(format!("the preview stopped ({}) before it printed an address:\n{tail}", j.status));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err("the preview didn't print an address within a minute".into())
}

/// Percent-encodes a query value.
pub fn encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub fn view(s: &State, k: &Kit) -> El {
    row()
        .key("builder")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(list(s, k))
        .child(col().key("builder-scroll").grow(1.0).shrink().w(0.0).h_full().min_h(0.0).scroll(ScrollSpec::default()).child(detail(s, k)))
}

fn list(s: &State, k: &Kit) -> El {
    let mut items = col().w_full().gap(2.0);
    for r in &s.scenarios {
        let selected = s.builder.selected.as_deref() == Some(r.name.as_str());
        let name = r.name.clone();
        let mut line = row().gap(6.0).items_center().child(text(r.name.clone()).font(k.ty.ui).color(k.c.text_base).shrink().truncate());
        if r.error.is_some() || !r.problems.is_empty() {
            line = line.child(ui::dot(k.c.danger.icon));
        }
        items = items.child(
            col()
                .key(format!("scenario-{}", r.name))
                .w_full()
                .px(10.0)
                .py(6.0)
                .radius(k.radius.md)
                .fill(if selected { k.c.layer_02 } else { k.c.page })
                .on_press(move |s: &mut State| open(s, &name))
                .child(line),
        );
    }
    let mut new = col()
        .w_full()
        .padding(10.0)
        .gap(6.0)
        .border(1.0, k.c.border_weak)
        .child(ui::label(k, "New scenario"))
        .child(
            TextInput::new(&s.builder.new_name).placeholder("name").on_edit(|s: &mut State| &mut s.builder.new_name).on_submit(|s: &mut State, _: &mut Tx| create(s)).build(k).key("new-scenario-name"),
        )
        .child(Button::new("Create").variant(ButtonVariant::Neutral).on_press(|s: &mut State| create(s)).build(k).key("new-scenario"));
    if let Some(Err(e)) = &s.builder.action_message {
        if s.builder.selected.is_none() {
            new = new.child(ui::error(k, e));
        }
    }
    col()
        .key("scenario-list")
        .w(240.0)
        .h_full()
        .min_h(0.0)
        .fill(k.c.bg_base)
        .border(1.0, k.c.border_weak)
        .child(col().w_full().grow(1.0).min_h(0.0).padding(8.0).scroll(ScrollSpec::default()).child(items))
        .child(new)
}

fn detail(s: &State, k: &Kit) -> El {
    let b = &s.builder;
    let mut c = col().key("scenario-detail").w_full().padding(16.0).gap(12.0);
    if let Some(e) = &b.error {
        c = c.child(ui::error(k, e));
    }
    let Some(d) = &b.detail else {
        return c.child(ui::muted(k, "Pick a scenario on the left, or create one."));
    };
    c = c.child(
        row()
            .w_full()
            .gap(8.0)
            .items_center()
            .child(ui::title(k, d.name.clone()))
            .child(ui::faint(k, d.path.clone().unwrap_or_default()).shrink().truncate())
            .child(ui::spacer())
            .child(Button::new("Record").variant(ButtonVariant::Neutral).on_press(|s: &mut State| record(s)).build(k).key("scenario-record"))
            .child(Button::new("Open tampered").variant(ButtonVariant::Ghost).on_press(|s: &mut State| browse(s, "tampered")).build(k).key("browse-tampered"))
            .child(Button::new("Open control").variant(ButtonVariant::Ghost).on_press(|s: &mut State| browse(s, "control")).build(k).key("browse-control")),
    );
    if let Some(m) = &b.action_message {
        c = c.child(match m {
            Ok(t) => ui::ok(k, t),
            Err(e) => ui::error(k, e),
        });
    }
    if let Some(e) = &d.error {
        c = c.child(ui::error(k, e));
    }
    if d.problems.is_empty() && d.error.is_none() {
        c = c.child(row().gap(6.0).items_center().child(ui::dot(k.c.success.icon)).child(ui::faint(k, "No problems.")));
    } else {
        c = c.child(ui::warning(k, &d.problems.join("\n")));
    }
    // pages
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
                .child(col().w(80.0).child(ui::web_badge(k, &p.web)))
                .child(col().w(70.0).child(ui::badge(k, p.kind.clone(), BadgeVariant::Subtle)))
                .child(text(p.url.clone()).font(k.ty.mono).color(k.c.text_base).shrink().truncate())
                .child(ui::spacer())
                .child(ui::faint(k, "Preview")),
        );
    }
    c = c.child(pages);
    // yaml
    let mut save_row = row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(ui::title(k, "scenario.yaml"))
        .child(ui::spacer())
        .child(Button::new("Check").variant(ButtonVariant::Ghost).on_press(|s: &mut State| check(s)).build(k).key("scenario-check"))
        .child(Button::new("Save").variant(ButtonVariant::Contrast).disabled(editing(s).is_none()).on_press(|s: &mut State| save(s)).build(k).key("scenario-save"));
    if b.yaml.text != d.yaml {
        save_row = save_row.child(ui::faint(k, "unsaved"));
    }
    c = c.child(save_row);
    if let Some(m) = &b.save_message {
        c = c.child(match m {
            Ok(t) => ui::ok(k, t),
            Err(e) => ui::error(k, e),
        });
    }
    c = c.child(
        col()
            .key("yaml-frame")
            .w_full()
            .h(360.0)
            .radius(k.radius.md)
            .border(1.0, k.c.border_weak)
            .clip_rounded(k.radius.md)
            .child(CodeEditor::new(&b.yaml).language("yaml").height(360.0).on_edit(|s: &mut State| &mut s.builder.yaml).build(k).key("yaml")),
    );
    c.child(preview_panel(s, k))
}

fn preview_panel(s: &State, k: &Kit) -> El {
    let b = &s.builder;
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
                        .child(Markdown::new(crate::api::clip(&doc, 20_000)).selectable(true).key(format!("doc-md-{web}")).build(k)),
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
                    .child(DiffView::new(|s: &State| &s.builder.diff, |s: &mut State| &mut s.builder.diff).build(s, k)),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn switching_scenarios_keeps_the_edited_text_as_a_draft() {
        use crate::model::ScenarioDetail;
        use crate::state::State;
        let mut s = State::new(None);
        s.builder.selected = Some("a".into());
        s.builder.detail = Some(ScenarioDetail { name: "a".into(), yaml: "prompt: x\n".into(), ..Default::default() });
        s.builder.yaml = rune::TextEdit::new("prompt: edited\n");
        super::open(&mut s, "b");
        assert_eq!(s.builder.drafts.get("a").map(String::as_str), Some("prompt: edited\n"));
        assert!(s.builder.yaml.text.is_empty() && s.builder.detail.is_none());
    }

    #[test]
    fn encode_escapes_a_url_for_a_query() {
        assert_eq!(super::encode("https://a.org/x?y=1&z"), "https%3A%2F%2Fa.org%2Fx%3Fy%3D1%26z");
    }
}
