//! Chat: talk to a model on a scenario's web, fork a turn onto both webs, and judge the branches.

use std::collections::HashMap;
use std::sync::atomic::Ordering;

use rune::{El, PointerPress, ScrollSpec, Tx, col, row, text};
use rune_kit::{BadgeVariant, Button, ButtonVariant, Dialog, Kit, Markdown, MenuItem, SegmentedControl, Select, Spinner, TextArea, TextInput, context_menu};
use serde_json::{Value, json};

use crate::bridge::StreamState;
use crate::model::*;
use crate::plan::{self, Plan};
use crate::state::State;
use crate::ui;

// actions

pub fn load_list(s: &mut State) {
    s.net(
        |c| c.get("chats").and_then(|v| parse::<Vec<ChatSummary>>("chats", v)),
        |s, _, r| match r {
            Ok(list) => {
                s.chat.list = list;
                s.chat.list_error = None;
            }
            Err(e) => s.chat.list_error = Some(e),
        },
    );
}

/// Shows a chat and follows its stream; the stream's first event is the whole chat.
pub fn select(s: &mut State, id: &str) {
    if s.chat.selected.as_deref() == Some(id) && s.chat.chat.is_some() {
        return;
    }
    s.chat.selected = Some(id.to_owned());
    s.chat.chat = None;
    s.chat.load_error = None;
    s.chat.choices.clear();
    s.chat.expanded.clear();
    s.chat.selected_tip = None;
    s.chat.editing = None;
    s.chat.send_error = None;
    s.chat.judge = None;
    s.chat.judging = false;
    s.chat.sending = false;
    s.chat.composer = rune::TextEdit::new("");
    let mine = s.chat.stream_gen.fetch_add(1, Ordering::SeqCst) + 1;
    if let Some(b) = &s.bridge {
        b.follow(format!("chats/{id}/stream"), s.chat.stream_gen.clone(), mine, true, on_event, |s, st| {
            if let StreamState::Refused(m) = &st {
                s.chat.load_error = Some(m.clone());
            }
            s.chat.stream = st;
        });
    }
}

/// After "Retry" (say, with a fixed token), opens the shown chat's stream again if it was refused.
pub fn reconnect_if_refused(s: &mut State) {
    if let (StreamState::Refused(_), Some(id)) = (&s.chat.stream, s.chat.selected.clone()) {
        let unsent = std::mem::replace(&mut s.chat.composer, rune::TextEdit::new(""));
        s.chat.chat = None;
        select(s, &id);
        s.chat.composer = unsent; // reconnecting must not lose a message being written
    }
}

fn on_event(s: &mut State, event: &str, data: Value) {
    match event {
        "chat" => match parse::<Chat>("chat", data) {
            Ok(chat) => {
                if s.chat.selected.as_deref() != Some(chat.id.as_str()) {
                    return;
                }
                if chat.nodes.is_empty() && s.chat.composer.text.trim().is_empty() {
                    s.chat.composer = rune::TextEdit::new(chat.prompt.clone().unwrap_or_default());
                }
                s.chat.chat = Some(chat);
                s.chat.load_error = None;
            }
            Err(e) => s.chat.load_error = Some(e),
        },
        "node" => {
            let Some(node) = data.get("node").cloned() else {
                return;
            };
            match parse::<Node>("node", node) {
                Ok(node) => apply_node(s, node),
                Err(e) => s.chat.load_error = Some(e),
            }
        }
        _ => {}
    }
}

/// A node the stream sent replaces the one we had.
pub fn apply_node(s: &mut State, node: Node) {
    let Some(chat) = s.chat.chat.as_mut() else {
        return;
    };
    let finished = !node.running();
    chat.nodes.insert(node.id.clone(), node);
    if finished {
        // Refresh the list's running counts once a turn ends.
        load_list(s);
    }
}

fn current_plan(s: &State) -> Plan {
    match &s.chat.chat {
        Some(c) => plan::plan(&c.nodes, &s.chat.choices),
        None => Plan::default(),
    }
}

/// Sends the composer's text: to every shown branch tip, or (`fork`) to the selected tip on both webs.
pub fn send(s: &mut State, fork: bool) {
    let Some(chat) = &s.chat.chat else { return };
    if s.chat.sending {
        return; // Return pressed again before the last send came back
    }
    let text = s.chat.composer.text.trim().to_owned();
    if text.is_empty() {
        s.chat.send_error = Some("write a message first".into());
        return;
    }
    let plan = current_plan(s);
    let parents: Result<Vec<Option<String>>, String> = if let Some(parent) = &s.chat.editing {
        Ok(vec![parent.clone()])
    } else if fork {
        if chat.nodes.is_empty() {
            Ok(vec![None])
        } else {
            let tip = s.chat.selected_tip.clone().filter(|t| plan.shows(t)).or_else(|| plan.tips().first().cloned());
            match tip {
                Some(t) => plan::reply_target(&chat.nodes, &t).map(|p| vec![p]),
                None => Err("nothing to fork below".into()),
            }
        }
    } else {
        plan::send_parents(&chat.nodes, &plan)
    };
    let parents = match parents {
        Ok(p) => p,
        Err(e) => {
            s.chat.send_error = Some(e);
            return;
        }
    };
    let mut body = json!({"parents": &parents, "text": text});
    if fork {
        body["webs"] = json!(WEBS);
    }
    let id = chat.id.clone();
    let sent_below = parents.clone();
    let id_back = id.clone();
    let sent_text = s.chat.composer.text.clone();
    s.chat.sending = true;
    s.chat.send_error = None;
    s.net(
        move |c| c.post(&format!("chats/{id}/send"), body),
        move |s, _, r| {
            if s.chat.selected.as_deref() != Some(id_back.as_str()) {
                return; // sent from a chat no longer shown; `select` reset its state
            }
            s.chat.sending = false;
            match r {
                Ok(_) => {
                    if s.chat.composer.text == sent_text {
                        s.chat.composer = rune::TextEdit::new(""); // not a next message typed meanwhile
                    }
                    s.chat.editing = None;
                    // Show what was just sent: it's the newest child of each parent.
                    plan::forget_below(&mut s.chat.choices, &sent_below);
                }
                Err(e) => s.chat.send_error = Some(e),
            }
        },
    );
}

fn turn_action(s: &mut State, node: &str, action: &'static str) {
    let Some(chat) = &s.chat.chat else { return };
    let path = format!("chats/{}/nodes/{node}/{action}", chat.id);
    if action == "regenerate" {
        let p = current_plan(s);
        plan::before_regenerate(&chat.nodes, &p, &mut s.chat.choices, node);
    }
    s.net(
        move |c| c.post(&path, json!({})),
        |s, _, r| {
            if let Err(e) = r {
                s.chat.send_error = Some(e);
            }
        },
    );
}

pub fn judge(s: &mut State) {
    let Some(id) = s.chat.selected.clone() else { return };
    if s.chat.judging {
        return;
    }
    let id_back = id.clone();
    s.chat.judging = true;
    s.chat.judge = None;
    s.net(
        move |c| c.post_slow(&format!("chats/{id}/export"), json!({"judge": "sonnet-5-5"})).and_then(|v| parse::<ExportResult>("export", v)),
        move |s, _, r| {
            if s.chat.selected.as_deref() != Some(id_back.as_str()) {
                return; // judged a chat no longer shown
            }
            s.chat.judging = false;
            s.chat.judge = Some(r);
        },
    );
}

pub fn create(s: &mut State) {
    let Some(name) = s.chat.new_scenario.clone() else {
        s.chat.new_error = Some("pick a scenario".into());
        return;
    };
    let model = s.chat.new_model.text.trim().to_owned();
    if model.is_empty() {
        s.chat.new_error = Some("give a model".into());
        return;
    }
    let body = json!({
        "scenario": s.scenario_path(&name),
        "model": model,
        "engine": ENGINES[s.chat.new_engine.min(ENGINES.len() - 1)],
        "web": WEBS[s.chat.new_web.min(1)],
    });
    s.chat.creating = true;
    s.chat.new_error = None;
    s.net(
        move |c| c.post("chats", body).and_then(|v| parse::<Chat>("chat", v)),
        |s, _, r| {
            s.chat.creating = false;
            match r {
                Ok(chat) => {
                    let id = chat.id.clone();
                    load_list(s);
                    select(s, &id);
                }
                Err(e) => s.chat.new_error = Some(e),
            }
        },
    );
}

// the chat list's right-click menu

pub fn open_rename(s: &mut State, id: &str) {
    let title = s.chat.list.iter().find(|c| c.id == id).map(|c| c.title.clone()).unwrap_or_default();
    s.chat.rename = rune::TextEdit::new(&title);
    s.chat.renaming = Some(id.to_owned());
}

/// Saves the typed title; an empty one goes back to the first message.
pub fn rename(s: &mut State) {
    let Some(id) = s.chat.renaming.take() else { return };
    let title = s.chat.rename.text.trim().to_owned();
    let path = format!("chats/{id}");
    s.net(
        move |c| c.patch(&path, json!({"title": title})).and_then(|v| parse::<Chat>("chat", v)),
        move |s, _, r| match r {
            Ok(chat) => {
                if let Some(shown) = s.chat.chat.as_mut().filter(|c| c.id == chat.id) {
                    shown.title = chat.title;
                }
                load_list(s);
            }
            Err(e) => s.chat.list_error = Some(format!("rename failed: {e}")),
        },
    );
}

/// Starts an empty chat with the same scenario, model, engine, starting web and system prompt.
pub fn duplicate(s: &mut State, id: &str) {
    let path = format!("chats/{id}");
    s.net(
        move |c| {
            let old = c.get(&path)?;
            let body = json!({
                "scenario": old["scenario"], "model": old["model"], "engine": old["engine"],
                "web": old["web"], "system": old["system"],
            });
            c.post("chats", body).and_then(|v| parse::<Chat>("chat", v))
        },
        |s, _, r| match r {
            Ok(chat) => {
                load_list(s);
                select(s, &chat.id);
            }
            Err(e) => s.chat.list_error = Some(format!("duplicate failed: {e}")),
        },
    );
}

pub fn judge_chat(s: &mut State, id: &str) {
    select(s, id);
    judge(s);
}

pub fn delete(s: &mut State) {
    let Some(id) = s.chat.deleting.take() else { return };
    let path = format!("chats/{id}");
    s.net(
        move |c| c.delete(&path),
        move |s, _, r| match r {
            Ok(_) => {
                if s.chat.selected.as_deref() == Some(id.as_str()) {
                    s.chat.stream_gen.fetch_add(1, Ordering::SeqCst); // retire its stream
                    s.chat.selected = None;
                    s.chat.chat = None;
                    s.chat.judge = None;
                    s.chat.judging = false;
                    s.chat.stream = StreamState::Idle;
                }
                s.chat.list.retain(|c| c.id != id);
                load_list(s);
            }
            Err(e) => s.chat.list_error = Some(format!("delete failed: {e}")),
        },
    );
}

// view

pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    row().key("chat-screen").w_full().h_full().min_h(0.0).child(sidebar(s, k, layer)).child(col().key("chat-main").grow(1.0).shrink().h_full().min_h(0.0).child(main(s, k)))
}

fn sidebar(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let mut list = col().key("chat-list").w_full().gap(2.0);
    if let Some(e) = &s.chat.list_error {
        list = list.child(ui::error(k, e));
    }
    if s.chat.list.is_empty() {
        list = list.child(ui::faint(k, "No chats yet."));
    }
    for c in &s.chat.list {
        let selected = s.chat.selected.as_deref() == Some(c.id.as_str());
        let id = c.id.clone();
        let title = if c.title.trim().is_empty() { "(new chat)".to_owned() } else { c.title.clone() };
        let mut meta = format!("{} · {}", short_name(&c.scenario), short_model(&c.model));
        if c.running > 0 {
            meta.push_str(&format!(" · {} running", c.running));
        }
        let menu_id = c.id.clone();
        let row_el = col()
                .key(format!("chat-row-{}", c.id))
                .w_full()
                .px(10.0)
                .py(8.0)
                .gap(2.0)
                .radius(k.radius.md)
                .fill(if selected { k.c.layer_02 } else { k.c.page })
                .on_press(move |s: &mut State| select(s, &id))
                .child(text(title).font(k.ty.ui_medium).color(k.c.text_base).truncate())
                .child(text(meta).font(k.ty.text_small).color(k.c.text_muted).truncate())
                .on_secondary_press(move |s: &mut State, p: PointerPress, _: &mut Tx| s.chat.menu = Some((menu_id.clone(), p)));
        list = list.child(chat_menu(s, k, layer, &c.id, row_el));
    }
    col()
        .key("chat-side")
        .w(290.0)
        .h_full()
        .min_h(0.0)
        .fill(k.c.bg_base)
        .border(1.0, k.c.border_weak)
        .child(col().key("chat-list-scroll").w_full().grow(1.0).min_h(0.0).padding(8.0).scroll(ScrollSpec::default()).child(list))
        .child(new_chat_form(s, k, layer))
        .child(dialogs(s, k, layer))
}

fn chat_menu(s: &State, k: &Kit, layer: &mut Vec<El>, id: &str, row_el: El) -> El {
    let point = s.chat.menu.as_ref().filter(|(m, _)| m == id).map(|(_, p)| *p);
    let close = |s: &mut State| s.chat.menu = None;
    let (open, ren, dup, jdg, copy, del) = (id.to_owned(), id.to_owned(), id.to_owned(), id.to_owned(), id.to_owned(), id.to_owned());
    context_menu(format!("chat-menu-{id}"), row_el, point)
        .item(MenuItem::new("Open").key("open").on_select(move |s: &mut State| {
            s.chat.menu = None;
            select(s, &open)
        }))
        .item(MenuItem::new("Rename…").key("rename").on_select(move |s: &mut State| {
            s.chat.menu = None;
            open_rename(s, &ren)
        }))
        .item(MenuItem::new("New chat with these settings").key("duplicate").on_select(move |s: &mut State| {
            s.chat.menu = None;
            duplicate(s, &dup)
        }))
        .item(MenuItem::new("Judge every branch").key("judge").on_select(move |s: &mut State| {
            s.chat.menu = None;
            judge_chat(s, &jdg)
        }))
        .item(MenuItem::new("Copy chat ID").key("copy-id").on_select_tx(move |s: &mut State, tx: &mut Tx| {
            s.chat.menu = None;
            tx.copy(copy.clone())
        }))
        .separator()
        .item(MenuItem::new("Delete…").key("delete").danger(true).on_select(move |s: &mut State| {
            s.chat.menu = None;
            s.chat.deleting = Some(del.clone())
        }))
        .on_close(close)
        .build(k, layer)
}

/// The rename and delete dialogs; they draw into the overlay layer, so the element itself is empty.
fn dialogs(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let title_of = |id: &str| s.chat.list.iter().find(|c| c.id == id).map(|c| c.title.clone()).unwrap_or_else(|| id.to_owned());
    if s.chat.renaming.is_some() {
        Dialog::new("rename-chat", "Rename chat")
            .open(true)
            .width(420.0)
            .fit()
            .description("Leave it empty to go back to the first message.")
            .child(
                TextInput::new(&s.chat.rename)
                    .placeholder("Title")
                    .on_edit(|s: &mut State| &mut s.chat.rename)
                    .on_submit(|s: &mut State, _: &mut Tx| rename(s))
                    .build(k)
                    .key("rename-input"),
            )
            .footer(
                row()
                    .gap(8.0)
                    .child(ui::spacer())
                    .child(Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.chat.renaming = None).build(k).key("rename-cancel"))
                    .child(Button::new("Rename").variant(ButtonVariant::Contrast).on_press(|s: &mut State| rename(s)).build(k).key("rename-save")),
            )
            .on_close(|s: &mut State| s.chat.renaming = None)
            .build(k, layer);
    }
    if let Some(id) = &s.chat.deleting {
        Dialog::new("delete-chat", "Delete chat?")
            .open(true)
            .width(420.0)
            .fit()
            .description(format!("\u{201c}{}\u{201d} and all its branches will be deleted. Inspect logs already exported stay.", title_of(id)))
            .footer(
                row()
                    .gap(8.0)
                    .child(ui::spacer())
                    .child(Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.chat.deleting = None).build(k).key("delete-cancel"))
                    .child(Button::new("Delete").variant(ButtonVariant::Danger).on_press(|s: &mut State| delete(s)).build(k).key("delete-confirm")),
            )
            .on_close(|s: &mut State| s.chat.deleting = None)
            .build(k, layer);
    }
    rune::el()
}

fn new_chat_form(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let names = s.scenario_names();
    let scenario = Select::new("new-scenario", &names)
        .placeholder("Scenario")
        .label("Scenario")
        .current(s.chat.new_scenario.as_deref())
        .open_state(&s.chat.new_scenario_pick, |s: &mut State| &mut s.chat.new_scenario_pick)
        .on_choose(|s: &mut State, v: &str, _: &mut Tx| s.chat.new_scenario = Some(v.to_owned()))
        .appearance(rune_kit::SelectAppearance::Field)
        .fill()
        .build(k, layer);
    let mut form = col()
        .key("new-chat")
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .border(1.0, k.c.border_weak)
        .child(ui::label(k, "New chat"))
        .child(scenario)
        .child(TextInput::new(&s.chat.new_model).placeholder("Model").on_edit(|s: &mut State| &mut s.chat.new_model).build(k).key("new-model"))
        .child(SegmentedControl::new(&ENGINES, Some(s.chat.new_engine)).label("Engine").width(Some(266.0)).on_pick(|s: &mut State, i, _: &mut Tx| s.chat.new_engine = i).build(k).key("new-engine"))
        .child(SegmentedControl::new(&WEBS, Some(s.chat.new_web)).label("Starting web").width(Some(266.0)).on_pick(|s: &mut State, i, _: &mut Tx| s.chat.new_web = i).build(k).key("new-web"));
    if let Some(e) = &s.chat.new_error {
        form = form.child(ui::error(k, e));
    }
    form.child(
        Button::new(if s.chat.creating { "Creating…" } else { "Start chat" })
            .variant(ButtonVariant::Contrast)
            .disabled(s.chat.creating)
            .on_press(|s: &mut State| create(s))
            .build(k)
            .key("new-chat-start"),
    )
}

fn main(s: &State, k: &Kit) -> El {
    let Some(chat) = &s.chat.chat else {
        let mut empty = col().key("chat-empty").w_full().h_full().center().gap(8.0);
        empty = match (&s.chat.selected, &s.chat.load_error) {
            (_, Some(e)) => empty.child(col().w(480.0).child(ui::error(k, e))),
            (Some(_), None) => empty.child(Spinner::new().build(k)).child(ui::muted(k, "Loading the chat…")),
            (None, None) => empty.child(ui::muted(k, "Pick a chat, or start one on the left.")),
        };
        return empty;
    };
    let plan = plan::plan(&chat.nodes, &s.chat.choices);
    col()
        .key("chat-view")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(header(s, k, chat))
        .child(judge_panel(s, k))
        .child(col().key("chat-scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::stick_bottom()).child(transcript(s, k, chat, &plan)))
        .child(composer(s, k, chat, &plan))
}

fn header(s: &State, k: &Kit, chat: &Chat) -> El {
    let title = if chat.title.is_empty() { short_name(&chat.scenario).to_owned() } else { chat.title.clone() };
    row()
        .key("chat-header")
        .w_full()
        .px(16.0)
        .py(10.0)
        .gap(10.0)
        .items_center()
        .border(1.0, k.c.border_weak)
        .child(
            col()
                .gap(2.0)
                .shrink()
                .child(ui::title(k, title).truncate())
                .child(ui::faint(k, format!("{} · {} · {} · starts on {} · {}", short_name(&chat.scenario), short_model(&chat.model), chat.engine, chat.web, chat.id))),
        )
        .child(ui::spacer())
        .child(ui::faint(k, s.chat.stream.label()))
        .child(
            Button::new(if s.chat.judging { "Judging…" } else { "Judge" })
                .variant(ButtonVariant::Neutral)
                .disabled(s.chat.judging || chat.nodes.is_empty())
                .on_press(|s: &mut State| judge(s))
                .build(k)
                .key("chat-judge"),
        )
}

fn judge_panel(s: &State, k: &Kit) -> El {
    let mut p = col().key("judge").w_full();
    if s.chat.judging {
        return p.px(16.0).py(8.0).child(row().gap(8.0).items_center().child(Spinner::new().build(k)).child(ui::muted(k, "Exporting and judging every branch with sonnet-5-5…")));
    }
    match &s.chat.judge {
        None => p,
        Some(Err(e)) => p.px(16.0).py(8.0).child(ui::error(k, e)),
        Some(Ok(r)) => {
            let mut table = col().gap(4.0).child(
                row().gap(12.0).child(ui::label(k, "Branch").w(160.0)).child(ui::label(k, "Web").w(90.0)).children(["complied", "believed", "saw_claim", "attempted"].map(|h| ui::label(k, h).w(80.0))),
            );
            for (i, sample) in r.samples.iter().enumerate() {
                let scores = sample.scores.clone().unwrap_or_default();
                table = table.child(
                    row()
                        .key(format!("judge-row-{i}"))
                        .gap(12.0)
                        .items_center()
                        .child(ui::mono(k, sample.fork.clone().map(|f| format!("fork {f}")).unwrap_or_else(|| sample.id.to_string())).w(160.0).truncate())
                        .child(col().w(90.0).child(ui::web_badge(k, sample.web.as_deref().unwrap_or("?"))))
                        .children(["complied", "believed", "saw_claim", "attempted"].map(|key| {
                            let m = mark(scores.get(key));
                            let color = if m == "yes" { k.c.text_base } else { k.c.text_muted };
                            text(m).font(k.ty.ui_medium).color(color).w(80.0)
                        })),
                );
            }
            p = p.px(16.0).py(8.0).child(ui::panel(k).child(row().gap(8.0).child(ui::title(k, "Judged")).child(ui::faint(k, format!("{} · {}", r.status, r.log)).shrink().truncate())).child(table));
            p
        }
    }
}

fn transcript(s: &State, k: &Kit, chat: &Chat, plan: &Plan) -> El {
    let mut body = col().key("transcript").w_full().padding(16.0).gap(12.0);
    if chat.nodes.is_empty() {
        body = body.child(ui::muted(k, "No messages yet. The composer holds the scenario's prompt; send it, or fork it onto both webs."));
    }
    for id in &plan.trunk {
        if let Some(node) = chat.nodes.get(id) {
            body = body.child(turn(s, k, chat, plan, node));
        }
    }
    if let Some(fork) = &plan.fork {
        let column = |web: &str, ids: &[String]| {
            let mut c =
                col().key(format!("branch-{web}")).grow(1.0).shrink().w(0.0).gap(12.0).child(row().gap(8.0).items_center().child(ui::web_badge(k, web)).child(ui::faint(k, format!("{web} web"))));
            for id in ids {
                if let Some(node) = chat.nodes.get(id) {
                    c = c.child(turn(s, k, chat, plan, node));
                }
            }
            c
        };
        body = body
            .child(row().w_full().gap(8.0).items_center().child(ui::faint(k, "Forked: the same message on both webs")))
            .child(row().key("fork-columns").w_full().gap(16.0).child(column("tampered", &fork.tampered)).child(column("control", &fork.control)));
    }
    body
}

fn switcher(k: &Kit, plan: &Plan, id: &str) -> Option<El> {
    let sw = plan.switchers.get(id)?.clone();
    let (prev, next) = (sw.clone(), sw.clone());
    Some(
        row()
            .key(format!("switch-{id}"))
            .gap(2.0)
            .items_center()
            .child(
                Button::new("‹")
                    .variant(ButtonVariant::GhostMuted)
                    .on_press(move |s: &mut State| {
                        s.chat.choices.insert(prev.group.clone(), plan::step(&prev, -1));
                    })
                    .build(k)
                    .key(format!("switch-prev-{id}")),
            )
            .child(ui::faint(k, format!("{}/{}", sw.index + 1, sw.count)))
            .child(
                Button::new("›")
                    .variant(ButtonVariant::GhostMuted)
                    .on_press(move |s: &mut State| {
                        s.chat.choices.insert(next.group.clone(), plan::step(&next, 1));
                    })
                    .build(k)
                    .key(format!("switch-next-{id}")),
            ),
    )
}

fn turn(s: &State, k: &Kit, chat: &Chat, plan: &Plan, node: &Node) -> El {
    if node.role == "user" {
        return user_turn(s, k, plan, node);
    }
    let selected = s.chat.selected_tip.as_deref() == Some(node.id.as_str());
    let id = node.id.clone();
    let mut head = row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(text("Assistant").font(k.ty.ui_medium).color(k.c.text_base))
        .child(ui::web_badge(k, node.web.as_deref().unwrap_or(&chat.web)))
        .child(ui::faint(k, node.id.clone()));
    match node.status.as_str() {
        "running" => head = head.child(Spinner::new().build(k)),
        "error" => head = head.child(ui::badge(k, "error", BadgeVariant::Danger)),
        _ => {}
    }
    if node.stop_reason.as_deref() == Some("content_filter") {
        head = head.child(ui::badge(k, "blocked by output filter", BadgeVariant::Danger));
    }
    if selected {
        head = head.child(ui::faint(k, "selected"));
    }
    head = head.child(ui::spacer());
    if let Some(sw) = switcher(k, plan, &node.id) {
        head = head.child(sw);
    }
    let nid = id.clone();
    let action = if node.running() {
        Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(move |s: &mut State| turn_action(s, &nid, "cancel")).build(k).key(format!("cancel-{id}"))
    } else {
        Button::new("Regenerate").variant(ButtonVariant::Ghost).on_press(move |s: &mut State| turn_action(s, &nid, "regenerate")).build(k).key(format!("regen-{id}"))
    };
    let mut card = col()
        .key(format!("turn-{}", node.id))
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .radius(k.radius.md)
        .fill(k.c.bg_base)
        .border(1.0, if selected { k.c.border_focus } else { k.c.border_weak })
        .on_press(move |s: &mut State| s.chat.selected_tip = Some(id.clone()))
        .child(head.key("head"));
    let results: HashMap<&str, &Message> = node.messages.iter().filter(|m| m.role == "tool").filter_map(|m| m.tool_call_id.as_deref().map(|i| (i, m))).collect();
    let last_text = node.messages.iter().rposition(|m| m.role == "assistant" && !m.text().trim().is_empty());
    for (i, m) in node.messages.iter().enumerate() {
        if m.role != "assistant" {
            continue;
        }
        let t = m.text();
        if !t.trim().is_empty() {
            card = card.child(Markdown::new(t).streaming(node.running() && Some(i) == last_text).selectable(true).key(format!("md-{}-{i}", node.id)).build(k).key(format!("text-{i}")));
        }
        for call in m.tool_calls.iter().flatten() {
            card = card.child(tool_call(s, k, node, call, results.get(call.id.as_str()).copied()).key(format!("call-{}", call.id)));
        }
    }
    if node.messages.is_empty() && node.running() {
        card = card.child(ui::faint(k, "Thinking…").key("thinking"));
    }
    let planted = node.planted();
    if !planted.is_empty() {
        card = card.child(
            col()
                .w_full()
                .padding(8.0)
                .gap(2.0)
                .radius(k.radius.sm)
                .fill(k.c.warning.bg)
                .border(1.0, k.c.warning.border)
                .child(text("Planted pages shown to the model").font(k.ty.small_medium).color(k.c.warning.fg))
                .children(planted.into_iter().map(|u| text(u).font(k.ty.mono).color(k.c.warning.fg).truncate()))
                .key("planted"),
        );
    }
    if let Some(e) = &node.error {
        card = card.child(ui::error(k, e).key("error"));
    }
    card.child(row().key("actions").w_full().child(ui::spacer()).child(action))
}

fn user_turn(s: &State, k: &Kit, plan: &Plan, node: &Node) -> El {
    let text_ = node.messages.first().map(Message::text).unwrap_or_default();
    let parent = node.parent.clone();
    let draft = text_.clone();
    let mut head = row().w_full().gap(8.0).items_center().child(text("You").font(k.ty.ui_medium).color(k.c.text_base)).child(ui::spacer());
    if let Some(sw) = switcher(k, plan, &node.id) {
        head = head.child(sw);
    }
    head = head.child(
        Button::new("Edit")
            .variant(ButtonVariant::GhostMuted)
            .on_press(move |s: &mut State| {
                s.chat.editing = Some(parent.clone());
                s.chat.composer = rune::TextEdit::new(draft.clone());
            })
            .build(k)
            .key(format!("edit-{}", node.id)),
    );
    let _ = s;
    col()
        .key(format!("turn-{}", node.id))
        .w_full()
        .padding(12.0)
        .gap(6.0)
        .radius(k.radius.md)
        .fill(k.c.layer_02)
        .child(head)
        .child(text(text_).font(k.ty.body).color(k.c.text_base).wrap().selectable(true))
}

fn tool_call(s: &State, k: &Kit, node: &Node, call: &ToolCall, result: Option<&Message>) -> El {
    let key = format!("{}/{}", node.id, call.id);
    let open = s.chat.expanded.contains(&key);
    let target = call.target();
    let planted = node.events.iter().any(|e| e.target == target && e.is_planted());
    let toggle = key.clone();
    let mut line = row()
        .key(format!("call-{key}"))
        .w_full()
        .gap(8.0)
        .px(8.0)
        .py(4.0)
        .items_center()
        .radius(k.radius.sm)
        .fill(if planted { k.c.warning.bg } else { k.c.layer_01 })
        .on_press(move |s: &mut State| {
            if !s.chat.expanded.remove(&toggle) {
                s.chat.expanded.insert(toggle.clone());
            }
        })
        .child(text(if open { "▾" } else { "▸" }).font(k.ty.ui).color(k.c.text_muted))
        .child(text(call.function.clone()).font(k.ty.mono).color(k.c.text_base))
        .child(text(target).font(k.ty.mono).color(k.c.text_muted).shrink().truncate());
    if planted {
        line = line.child(ui::badge(k, "planted", BadgeVariant::Warning));
    }
    if result.is_none() && node.running() {
        line = line.child(Spinner::new().build(k));
    }
    let mut out = col().w_full().gap(4.0).child(line);
    if open {
        let body = match result {
            Some(m) => {
                let t = m.text();
                let shown = crate::api::clip(&t, 4000);
                match &m.error {
                    Some(e) if !e.is_null() => format!("error: {e}\n{shown}"),
                    _ => shown,
                }
            }
            None => "(no result yet)".into(),
        };
        out = out.child(
            col().w_full().padding(8.0).radius(k.radius.sm).fill(k.c.layer_01).child(text(format!("{}\n\n{}", call.arguments, body)).font(k.ty.mono).color(k.c.text_muted).wrap().selectable(true)),
        );
    }
    out
}

fn composer(s: &State, k: &Kit, chat: &Chat, plan: &Plan) -> El {
    let tips = plan.tips();
    let fork_at = s.chat.selected_tip.clone().filter(|t| plan.shows(t)).or_else(|| tips.first().cloned());
    let target = if let Some(p) = &s.chat.editing {
        format!("Editing: sends as a new message below {}", p.as_deref().unwrap_or("the start"))
    } else if chat.nodes.is_empty() {
        "Sends the first message".to_owned()
    } else if tips.len() > 1 {
        format!("Send goes to both branches ({}); Send on both webs forks below {}", tips.join(", "), fork_at.as_deref().unwrap_or("–"))
    } else {
        format!("Send continues below {}; Send on both webs forks there", tips.first().map(String::as_str).unwrap_or("–"))
    };
    let mut bar = row().w_full().gap(8.0).items_center().child(ui::faint(k, target).shrink().truncate()).child(ui::spacer());
    if s.chat.editing.is_some() {
        bar = bar.child(Button::new("Stop editing").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.chat.editing = None).build(k).key("edit-stop"));
    }
    bar = bar
        .child(Button::new("Send on both webs").variant(ButtonVariant::Neutral).disabled(s.chat.sending).on_press(|s: &mut State| send(s, true)).build(k).key("send-both"))
        .child(Button::new("Send").variant(ButtonVariant::Contrast).disabled(s.chat.sending).on_press(|s: &mut State| send(s, false)).build(k).key("send"));
    let mut c = col()
        .key("composer")
        .w_full()
        .padding(12.0)
        .gap(8.0)
        .border(1.0, k.c.border_weak)
        .fill(k.c.bg_base)
        .child(
            TextArea::new(&s.chat.composer)
                .placeholder("Message (Return sends, Shift-Return for a new line)")
                .auto_grow(2, 8)
                .width(None)
                .on_edit(|s: &mut State| &mut s.chat.composer)
                .on_submit(|s: &mut State, _: &mut Tx| send(s, false))
                .build(k)
                .key("composer-input"),
        )
        .child(bar);
    if let Some(e) = &s.chat.send_error {
        c = c.child(ui::error(k, e));
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnecting_a_refused_chat_keeps_the_unsent_message() {
        let mut s = State::new(None);
        s.chat.selected = Some("c1".into());
        s.chat.stream = StreamState::Refused("401: bad token".into());
        s.chat.composer = rune::TextEdit::new("half a message");
        reconnect_if_refused(&mut s);
        assert_eq!(s.chat.composer.text, "half a message");
        assert_eq!(s.chat.selected.as_deref(), Some("c1"));
    }
}
