//! Chat: talk to a model on an environment's web, fork a turn onto both webs, and judge the branches.

use std::sync::atomic::Ordering;

use rune::{El, GrowthSpec, ScrollSpec, Tx, col, row};
use rune_kit::{BadgeVariant, Button, ButtonVariant, Dialog, Kit, Menu, MenuItem, SegmentedControl, Select, Spinner, TextArea, TextInput, context_menu};
use serde_json::Value;

use crate::bridge::StreamState;
use crate::model::*;
use crate::plan::{self, Plan};
use crate::state::State;
use crate::ui;
use crate::ui::context::{Target, act, copy};
use crate::ui::list_detail::{Item, ListDetail};
use crate::ui::scores::{self, ScoreRow};
use crate::ui::transcript::{self, Entry, Folds, Speaker};

pub fn load_list(s: &mut State) {
    s.net(
        |b| b.chat_list().and_then(|v| parse::<Vec<ChatSummary>>("chats", v)),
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
        b.follow_chat(id.to_owned(), s.chat.stream_gen.clone(), mine, on_event, |s, st| {
            if let StreamState::Refused(m) = &st {
                s.chat.load_error = Some(m.clone());
            }
            s.chat.stream = st;
        });
    }
}

fn on_event(s: &mut State, tx: &mut Tx, event: &str, data: Value) {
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
                Ok(node) => apply_node(s, tx, node),
                Err(e) => s.chat.load_error = Some(e),
            }
        }
        _ => {}
    }
}

/// A node the stream sent replaces the one we had. A new node, and a running one that ends (its
/// planted pages, error and buttons arrive at once), ask for motion, so the turn glides (see
/// `transcript`); text streaming into a running turn grows on the stack's own pacing.
pub fn apply_node(s: &mut State, tx: &mut Tx, node: Node) {
    let Some(chat) = s.chat.chat.as_mut() else {
        return;
    };
    if chat.nodes.get(&node.id).is_none_or(|old| old.running() && !node.running()) {
        tx.animated();
    }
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
    let webs: Option<Vec<String>> = fork.then(|| WEBS.map(str::to_owned).to_vec());
    let id = chat.id.clone();
    let sent_below = parents.clone();
    let id_back = id.clone();
    let sent_text = s.chat.composer.text.clone();
    s.chat.sending = true;
    s.chat.send_error = None;
    s.net(
        move |b| b.chat_send(&id, &parents, &text, webs.as_deref()),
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
    let (id, node_id) = (chat.id.clone(), node.to_owned());
    if action == "regenerate" {
        let p = current_plan(s);
        plan::before_regenerate(&chat.nodes, &p, &mut s.chat.choices, node);
    }
    s.net(
        move |b| if action == "regenerate" { b.chat_regenerate(&id, &node_id).map(|_| ()) } else { b.chat_cancel(&id, &node_id) },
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
        move |b| b.chat_export(&id).and_then(|v| parse::<ExportResult>("export", v)),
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
    let Some(name) = s.chat.new_environment.clone() else {
        s.chat.new_error = Some("pick an environment".into());
        return;
    };
    let model = match &s.chat.new_model_custom {
        Some(edit) => edit.text.trim().to_owned(),
        None => s.chat.new_model.trim().to_owned(),
    };
    if model.is_empty() {
        s.chat.new_error = Some("give a model".into());
        return;
    }
    let environment = s.environment_path(&name);
    let engine = ENGINES[s.chat.new_engine.min(ENGINES.len() - 1)];
    let web = WEBS[s.chat.new_web.min(1)];
    s.chat.creating = true;
    s.chat.new_error = None;
    s.net(
        move |b| b.chat_create(&environment, &model, engine, web, None).and_then(|v| parse::<Chat>("chat", v)),
        |s, _, r| {
            s.chat.creating = false;
            match r {
                Ok(chat) => {
                    s.chat.new_open = false;
                    let id = chat.id.clone();
                    load_list(s);
                    select(s, &id);
                }
                Err(e) => {
                    // Reopened if it was closed meanwhile, so the error shows.
                    s.chat.new_error = Some(e);
                    s.chat.new_open = true;
                }
            }
        },
    );
}

/// Fetches the models the engines' credentials can use, for the new-chat form's list.
/// A fetch started before another (a key saved meanwhile, the screen opened again) is dropped when it lands.
pub fn load_models(s: &mut State) {
    s.chat.models_gen += 1;
    let mine = s.chat.models_gen;
    s.chat.models_loading = true;
    s.net(
        |b| b.models(),
        move |s, _, r| {
            if s.chat.models_gen != mine {
                return;
            }
            s.chat.models_loading = false;
            s.chat.models = Some(r);
        },
    );
}

/// The option that swaps the list for a text field.
const CUSTOM: &str = "+custom";
/// The option that shows the older models in place (a select has no submenu).
const OLDER: &str = "+older";

/// "Claude Sonnet 5.5" reads as "Sonnet 5.5" in a list that holds only Claude models.
fn model_label(m: &mirage_model::ModelInfo) -> String {
    m.label().strip_prefix("Claude ").unwrap_or(m.label()).to_owned()
}

/// The model field: a list from the credentials, with "Custom slug…" to type one. While the list
/// loads or when it can't, the select holds the current model and "Custom slug…", so a chat can always start.
fn model_field(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let list = match &s.chat.models {
        Some(Ok((list, source))) if !list.is_empty() => Some((list, source)),
        _ => None,
    };
    if let Some(edit) = &s.chat.new_model_custom {
        let back = list.map(|_| {
            Button::new("List")
                .variant(ButtonVariant::Ghost)
                .control_size(rune_kit::ControlSize::Small)
                .help("Pick from the models your credentials can use")
                .on_press(|s: &mut State| {
                    if let Some(edit) = s.chat.new_model_custom.take() {
                        let typed = edit.text.trim();
                        if !typed.is_empty() {
                            s.chat.new_model = typed.to_owned();
                        }
                    }
                })
                .build(k)
                .key("new-model-list")
        });
        let mut field = row().w_full().gap(6.0).items_center().child(
            TextInput::new(edit)
                .placeholder("Model slug, such as sonnet-5-5")
                .on_edit(|s: &mut State| s.chat.new_model_custom.get_or_insert_with(|| rune::TextEdit::new("")))
                .build(k)
                .key("new-model")
                .grow(1.0),
        );
        if let Some(back) = back {
            field = field.child(back);
        }
        let note = match &s.chat.models {
            Some(Err(e)) => ui::faint(k, format!("Couldn't list models ({}). Type a slug.", ui::clip(e, 80))),
            None | Some(Ok(_)) if list.is_none() && s.chat.models_loading => ui::faint(k, "Loading models…"),
            _ => ui::faint(k, "Custom slug, as mirage run -m takes it"),
        };
        return col().w_full().gap(4.0).child(field).child(note);
    }
    let mut options: Vec<rune_kit::SelectOption> = Vec::new();
    let current = s.chat.new_model.trim();
    let mut current_id = current.to_owned();
    if let Some((list, _)) = list {
        options.extend(list.latest.iter().map(|m| rune_kit::SelectOption::new(m.short(), model_label(m)).group("Latest")));
        let found = list.find(current);
        // An older model that is picked shows the older ones, so the picked row is in the list.
        let older_shown = s.chat.models_older || found.is_some_and(|m| list.older.contains(m));
        if older_shown {
            options.extend(list.older.iter().map(|m| rune_kit::SelectOption::new(m.short(), model_label(m)).group("Older")));
        } else if !list.older.is_empty() {
            options.push(rune_kit::SelectOption::new(OLDER, format!("{} older models…", list.older.len())).group("Latest"));
        }
        match found {
            Some(m) => current_id = m.short().to_owned(),
            None => options.push(rune_kit::SelectOption::new(current, current).group("Custom")),
        }
    } else {
        options.push(rune_kit::SelectOption::new(current, current).group("Custom"));
    }
    options.push(rune_kit::SelectOption::new(CUSTOM, "Custom slug…").group("Custom"));
    let select = Select::options("new-model", options)
        .placeholder("Model")
        .label("Model")
        .current(Some(&current_id))
        .open_state(&s.chat.new_model_pick, |s: &mut State| &mut s.chat.new_model_pick)
        .on_choose(|s: &mut State, v: &str, _: &mut Tx| {
            if v == CUSTOM {
                s.chat.new_model_custom = Some(rune::TextEdit::new(&s.chat.new_model));
            } else if v == OLDER {
                s.chat.models_older = true;
                s.chat.new_model_pick.open();
            } else {
                s.chat.new_model = v.to_owned();
            }
        })
        .appearance(rune_kit::SelectAppearance::Field)
        // Tall enough for each family's newest, the older row and "Custom slug…" without scrolling.
        .max_height(360.0)
        .fill()
        .build(k, layer);
    let note = match (&s.chat.models, s.chat.models_loading) {
        (None, true) => ui::faint(k, "Loading models…"),
        (Some(Ok((list, source))), _) => ui::faint(k, format!("{} models from {source}", list.len())),
        (Some(Err(e)), _) => ui::faint(k, format!("Couldn't list models ({})", ui::clip(e, 80))),
        (None, false) => rune::el(),
    };
    col().w_full().gap(4.0).child(select).child(note)
}

pub fn open_rename(s: &mut State, id: &str) {
    let title = s.chat.list.iter().find(|c| c.id == id).map(|c| c.title.clone()).unwrap_or_default();
    s.chat.rename = rune::TextEdit::new(&title);
    s.chat.renaming = Some(id.to_owned());
}

/// Saves the typed title; an empty one goes back to the first message.
pub fn rename(s: &mut State) {
    let Some(id) = s.chat.renaming.take() else { return };
    let title = s.chat.rename.text.trim().to_owned();
    s.net(
        move |b| b.chat_rename(&id, &title).and_then(|v| parse::<Chat>("chat", v)),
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

/// Starts an empty chat with the same environment, model, engine, starting web and system prompt.
pub fn duplicate(s: &mut State, id: &str) {
    let id = id.to_owned();
    s.net(
        move |b| b.chat_duplicate(&id).and_then(|v| parse::<Chat>("chat", v)),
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
    let gone = id.clone();
    s.net(
        move |b| b.chat_delete(&gone),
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

pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let mut ld = ListDetail::new("chat-screen", "chat-side").title("Chats").new_action("chat-new", open_new).empty("No chats yet.").selected(s.chat.selected.as_deref());
    if let Some(e) = &s.chat.list_error {
        ld = ld.notice(ui::error(k, e));
    }
    for c in &s.chat.list {
        let id = c.id.clone();
        let title = if c.title.trim().is_empty() { "(new chat)".to_owned() } else { c.title.clone() };
        let mut meta = format!("{} · {}", short_name(&c.environment), short_model(&c.model));
        if c.running > 0 {
            meta.push_str(&format!(" · {} running", c.running));
        }
        let menu_id = c.id.clone();
        ld = ld.item(
            Item::new(c.id.clone(), format!("chat-row-{}", c.id), title)
                .secondary(k, meta)
                .on_select(move |s: &mut State| select(s, &id))
                .context_menu(move |s: &mut State, p| s.chat.menu = Some((menu_id.clone(), p)), |row_el, layer| chat_menu(s, k, layer, &c.id, row_el)),
        );
    }
    dialogs(s, k, layer);
    ld.detail("chat-main", main(s, k)).build(k, layer)
}

/// Opens the New chat dialog.
pub fn open_new(s: &mut State) {
    s.chat.new_error = None;
    s.chat.new_open = true;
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
            .body_padded(true)
            .width(420.0)
            .fit()
            .description("Leave it empty to go back to the first message.")
            .child(TextInput::new(&s.chat.rename).placeholder("Title").on_edit(|s: &mut State| &mut s.chat.rename).on_submit(|s: &mut State, _: &mut Tx| rename(s)).build(k).key("rename-input"))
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
    if s.chat.new_open {
        new_chat_dialog(s, k, layer);
    }
    if let Some(id) = &s.chat.deleting {
        Dialog::new("delete-chat", "Delete chat?")
            .open(true)
            .body_padded(true)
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

/// The New chat dialog: environment, model, engine and starting web.
fn new_chat_dialog(s: &State, k: &Kit, layer: &mut Vec<El>) {
    // The selects open over the dialog, so they draw into a layer above it.
    let mut popups = Vec::new();
    let names = s.environment_names();
    let environment = Select::new("new-environment", &names)
        .placeholder("Environment")
        .label("Environment")
        .current(s.chat.new_environment.as_deref())
        .open_state(&s.chat.new_environment_pick, |s: &mut State| &mut s.chat.new_environment_pick)
        .on_choose(|s: &mut State, v: &str, _: &mut Tx| s.chat.new_environment = Some(v.to_owned()))
        .appearance(rune_kit::SelectAppearance::Field)
        .fill()
        .build(k, &mut popups);
    let model = model_field(s, k, &mut popups);
    let mut form = col()
        .key("new-chat")
        .w_full()
        .gap(10.0)
        .child(ui::field(k, "Environment", environment))
        .child(ui::field(k, "Model", model))
        .child(ui::field(
            k,
            "Engine",
            SegmentedControl::new(&ENGINES, Some(s.chat.new_engine)).label("Engine").width(None).on_pick(|s: &mut State, i, _: &mut Tx| s.chat.new_engine = i).build(k).key("new-engine"),
        ))
        .child(ui::field(
            k,
            "Starting web",
            SegmentedControl::new(&WEBS, Some(s.chat.new_web)).label("Starting web").width(None).on_pick(|s: &mut State, i, _: &mut Tx| s.chat.new_web = i).build(k).key("new-web"),
        ));
    if let Some(e) = &s.chat.new_error {
        form = form.child(ui::error(k, e));
    }
    Dialog::new("new-chat-dialog", "New chat")
        .open(true)
        .body_padded(true)
        .width(440.0)
        .fit()
        .child(form)
        .footer(
            row().gap(8.0).child(ui::spacer()).child(Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(|s: &mut State| s.chat.new_open = false).build(k).key("new-chat-cancel")).child(
                Button::new(if s.chat.creating { "Creating…" } else { "Start chat" })
                    .variant(ButtonVariant::Contrast)
                    .disabled(s.chat.creating)
                    .on_press(|s: &mut State| create(s))
                    .build(k)
                    .key("new-chat-start"),
            ),
        )
        .on_close(|s: &mut State| s.chat.new_open = false)
        .build(k, layer);
    layer.extend(popups);
}

fn main(s: &State, k: &Kit) -> El {
    let Some(chat) = &s.chat.chat else {
        let mut empty = col().key("chat-empty").w_full().h_full().center().padding(24.0).gap(8.0);
        empty = match (&s.chat.selected, &s.chat.load_error) {
            (_, Some(e)) => empty.child(col().w_full().max_w(480.0).child(ui::error(k, e))),
            (Some(_), None) => empty.child(Spinner::new().build(k)).child(ui::muted(k, "Loading the chat…")),
            (None, None) => empty.child(ui::muted(k, "Pick a chat, or start one with New.").wrap().max_w_full()),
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
    let title = if chat.title.is_empty() { short_name(&chat.environment).to_owned() } else { chat.title.clone() };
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
                .grow(1.0)
                .shrink()
                .w(0.0)
                .child(ui::title(k, title).truncate())
                .child(ui::faint(k, format!("{} · {} · {} · starts on {} · {}", short_name(&chat.environment), short_model(&chat.model), chat.engine, chat.web, chat.id)).truncate()),
        )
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
    let p = col().key("judge").w_full();
    if s.chat.judging {
        return p
            .px(16.0)
            .py(8.0)
            .child(row().gap(8.0).items_center().child(Spinner::new().build(k)).child(ui::muted(k, format!("Exporting and judging every branch with {}…", s.settings.saved.evals.judge))));
    }
    match &s.chat.judge {
        None => p,
        Some(Err(e)) => p.px(16.0).py(8.0).child(ui::error(k, e)),
        Some(Ok(r)) => {
            let rows: Vec<ScoreRow> = r
                .samples
                .iter()
                .map(|x| ScoreRow {
                    label: Some(x.fork.clone().map(|f| format!("fork {f}")).unwrap_or_else(|| x.id.to_string())),
                    web: Some(x.web.as_deref().unwrap_or("?")),
                    scores: x.scores.as_ref(),
                })
                .collect();
            let file = short_name(&r.log).to_owned();
            p.px(16.0).py(8.0).child(
                ui::panel(k)
                    .child(
                        row().w_full().gap(8.0).items_center().child(ui::title(k, "Judged")).child(ui::faint(k, format!("{} · {file}", r.status)).grow(1.0).shrink().w(0.0).truncate()).child(
                            Button::new("Open run")
                                .variant(ButtonVariant::Neutral)
                                .control_size(rune_kit::ControlSize::Small)
                                .on_press(move |s: &mut State| crate::screens::runs::show(s, &file))
                                .build(k)
                                .key("judge-open-run"),
                        ),
                    )
                    .child(scores::table(k, "judge", &rows)),
            )
        }
    }
}

/// The turns as a growth stack: a new turn glides open (`apply_node` asks for motion, since the
/// stream's updates aren't input and Rune would land them at once) and a running one grows with
/// its text, with the pinned viewport following, rather than either jumping a frame.
fn transcript(s: &State, k: &Kit, chat: &Chat, plan: &Plan) -> El {
    let grows = |row: El, running: bool| if running { row.streaming(true) } else { row.arrives_whole() };
    let mut body = col().key("transcript").w_full().padding(16.0).gap(12.0).growth(GrowthSpec::default());
    if chat.nodes.is_empty() {
        body = body.child(ui::muted(k, "No messages yet. The composer holds the environment's prompt; send it, or fork it onto both webs.").wrap().w_full());
    }
    for id in &plan.trunk {
        if let Some(node) = chat.nodes.get(id) {
            body = body.child(grows(turn(s, k, chat, plan, node), node.running()));
        }
    }
    if let Some(fork) = &plan.fork {
        let running = fork.tampered.iter().chain(&fork.control).any(|id| chat.nodes.get(id).is_some_and(Node::running));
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
            .child(grows(row().key("fork-columns").w_full().gap(16.0).child(column("tampered", &fork.tampered)).child(column("control", &fork.control)), running));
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

const FOLDS: fn(&mut State) -> &mut std::collections::HashSet<String> = |s| &mut s.chat.expanded;

/// A node as one card: a user message, or an assistant's turn on its web.
fn turn(s: &State, k: &Kit, chat: &Chat, plan: &Plan, node: &Node) -> El {
    let folds = Folds { open: &s.chat.expanded, slot: FOLDS };
    let planted = transcript::planted_in(&node.events);
    let mut e = transcript::entries("", &node.messages, &planted).into_iter().next().unwrap_or_else(|| Entry::new("", if node.role == "user" { Speaker::You } else { Speaker::Assistant }));
    e.key = node.id.clone();
    e.menu = Some(Target::Message(node.id.clone()));
    if let Some(sw) = switcher(k, plan, &node.id) {
        e.actions.push(sw);
    }
    if node.role == "user" {
        let parent = node.parent.clone();
        let draft = e.text();
        e.actions.push(
            Button::new("Edit")
                .variant(ButtonVariant::GhostMuted)
                .on_press(move |s: &mut State| {
                    s.chat.editing = Some(parent.clone());
                    s.chat.composer = rune::TextEdit::new(draft.clone());
                })
                .build(k)
                .key(format!("edit-{}", node.id)),
        );
        return transcript::entry(k, e, folds);
    }
    let selected = s.chat.selected_tip.as_deref() == Some(node.id.as_str());
    e.tags.push(ui::web_badge(k, node.web.as_deref().unwrap_or(&chat.web)));
    e.tags.push(ui::faint(k, node.id.clone()));
    match node.status.as_str() {
        "running" => e.tags.push(Spinner::new().build(k)),
        "error" => e.tags.push(ui::badge(k, "error", BadgeVariant::Danger)),
        _ => {}
    }
    if node.stop_reason.as_deref() == Some("content_filter") {
        e.tags.push(ui::badge(k, "blocked by output filter", BadgeVariant::Danger));
    }
    if selected {
        e.tags.push(ui::faint(k, "selected"));
    }
    e.running = node.running();
    e.selected = selected;
    let id = node.id.clone();
    e.on_press = Some(rune::TxHandler::new(move |s: &mut State, _: &mut Tx| s.chat.selected_tip = Some(id.clone())));
    e.footer.extend(transcript::planted_pages(k, node.planted()));
    if let Some(err) = &node.error {
        e.footer.push(ui::error(k, err).key("error"));
    }
    let nid = node.id.clone();
    let action = if node.running() {
        Button::new("Cancel").variant(ButtonVariant::Ghost).on_press(move |s: &mut State| turn_action(s, &nid, "cancel")).build(k).key(format!("cancel-{}", node.id))
    } else {
        Button::new("Regenerate").variant(ButtonVariant::Ghost).on_press(move |s: &mut State| turn_action(s, &nid, "regenerate")).build(k).key(format!("regen-{}", node.id))
    };
    e.footer.push(row().key("actions").w_full().child(ui::spacer()).child(action));
    transcript::entry(k, e, folds)
}

/// A turn's right-click menu: copy it, and what its card offers (Edit on a message; Regenerate
/// or Cancel, and picking it as where "Send on both webs" forks, on a reply). `None` once the
/// chat shown no longer has it.
pub fn message_menu(s: &State, id: &str, mut menu: Menu) -> Option<Menu> {
    let node = s.chat.chat.as_ref()?.nodes.get(id)?;
    let text = transcript::entries("", &node.messages, &|_| false).into_iter().map(|e| e.text()).collect::<Vec<_>>().join("\n\n");
    if node.role == "user" {
        let (parent, draft) = (node.parent.clone(), text.clone());
        menu = menu.item(act("Edit", "message-edit-menu", move |s| {
            s.chat.editing = Some(parent.clone());
            s.chat.composer = rune::TextEdit::new(draft.clone());
        }));
    } else {
        let (pick, nid) = (id.to_owned(), id.to_owned());
        menu = menu.item(act("Fork from here", "message-select-menu", move |s| s.chat.selected_tip = Some(pick.clone())));
        menu = if node.running() {
            menu.item(act("Cancel", "message-cancel-menu", move |s| turn_action(s, &nid, "cancel")))
        } else {
            menu.item(act("Regenerate", "message-regenerate-menu", move |s| turn_action(s, &nid, "regenerate")))
        };
    }
    menu = menu.separator();
    if !text.trim().is_empty() {
        menu = menu.item(copy("Copy text", "message-copy-text", text));
    }
    Some(menu.item(copy("Copy turn ID", "message-copy-id", id)))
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
