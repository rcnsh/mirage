//! Chat: talk to a model on an environment's web, send each message on one web or both, and judge the branches.

use std::sync::atomic::Ordering;

use mirage_chat::CODEX;
use mirage_chat::ChatEvent;
use mirage_chat::engines::{CLAUDE_CODE, DIRECT};
use mirage_chat::{Client, ClientPrompt};
use mirage_core::Variant;
use mirage_inspect::EvalStatus;
use rune::{El, GridTrack, GrowthSpec, ScrollSpec, Tx, col, icon, row, text};
use rune_kit::{Kit, Menu, SegmentedControl, Select, TextArea, TextInput};

use crate::backend::CHAT_CHANGED;
use crate::bridge::StreamState;
use crate::clients;
use crate::commands::Command;
use crate::model::*;
use crate::plan::{self, Plan};
use crate::state::{SendTo, State};
use crate::theme::{self, size, space};
use crate::ui;
use crate::ui::button::{self, Look};
use crate::ui::choice::{self, Choice};
use crate::ui::context::{Target, act, copy};
use crate::ui::judge_pick;
use crate::ui::list_detail::{Column, Item, ListDetail};
use crate::ui::model_picker::{self, Lists, Offer};
use crate::ui::scores;
use crate::ui::transcript::{self, Entry, Folds, Speaker, TURN_PAD};
use crate::ui::{Crumb, Crumbs, icons};
use mirage_eval::judges::JudgeEngine;
use mirage_model::names;

pub fn load_list(s: &mut State) {
    s.net(
        |b| Ok::<_, String>(b.chat_list()),
        |s, _, r| match r {
            Ok(list) => {
                s.chat.list = list;
                s.chat.list_error = None;
            }
            Err(e) => s.chat.list_error = Some(e),
        },
    );
}

/// Picking the chat already shown reads it again (another process may have changed it) and keeps
/// the draft, the branches picked and the judge's result.
pub fn select(s: &mut State, id: &str) {
    if s.chat.selected.as_deref() == Some(id) && s.chat.chat.is_some() {
        follow(s, id);
        return;
    }
    stash(s);
    s.chat.selected = Some(id.to_owned());
    s.chat.chat = None;
    s.chat.revision = None;
    s.chat.unsaved.clear();
    s.chat.load_error = None;
    s.chat.choices.clear();
    s.chat.expanded.clear();
    s.chat.send_to = None;
    s.chat.send_below = None;
    s.chat.editing = None;
    s.chat.send_error = None;
    s.chat.copied = None;
    s.chat.reasoning = Default::default();
    s.chat.judge = None;
    s.chat.judging = false;
    s.chat.judged = None;
    s.chat.sending = None;
    s.chat.composer = rune::TextEdit::new(s.chat.drafts.remove(id).unwrap_or_default());
    s.chat.shown.bump();
    follow(s, id);
}

/// Keeps the open chat's unsent message for when it is opened again. A message on its way is
/// sent, and an edit of an earlier one is given up, so neither is kept.
fn stash(s: &mut State) {
    let Some(id) = s.chat.selected.clone() else { return };
    let draft = std::mem::replace(&mut s.chat.composer, rune::TextEdit::new("")).text.clone();
    let gone = match &s.chat.sending {
        Some((sent, edited)) => draft == *sent || s.chat.editing != *edited,
        None => s.chat.editing.is_some(),
    };
    if gone || draft.trim().is_empty() {
        s.chat.drafts.remove(&id);
    } else {
        s.chat.drafts.insert(id, draft);
    }
}

fn follow(s: &mut State, id: &str) {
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

/// Back to the list of chats.
pub fn close(s: &mut State) {
    stash(s);
    s.chat.stream_gen.fetch_add(1, Ordering::SeqCst); // retire its stream
    s.chat.shown.bump();
    s.chat.selected = None;
    s.chat.chat = None;
    s.chat.revision = None;
    s.chat.unsaved.clear();
    s.chat.judge = None;
    s.chat.judging = false;
    s.chat.sending = None;
    s.chat.editing = None;
    s.chat.stream = StreamState::Idle;
}

pub fn on_event(s: &mut State, tx: &mut Tx, event: ChatEvent) {
    match event {
        ChatEvent::Chat(view) => match (view.revision.clone(), Chat::try_from(*view)) {
            (revision, Ok(chat)) => {
                if s.chat.selected.as_deref() != Some(chat.id.as_str()) {
                    return;
                }
                if chat.nodes.is_empty() && s.chat.composer.text.trim().is_empty() {
                    s.chat.composer = rune::TextEdit::new(chat.prompt.clone().unwrap_or_default());
                }
                if s.chat.chat.is_some() {
                    tx.animated(); // another process's turns arrive at once: let them glide in
                    load_list(s);
                }
                s.chat.chat = Some(chat);
                s.chat.revision = revision;
                s.chat.load_error = None;
            }
            (_, Err(e)) => s.chat.load_error = Some(e),
        },
        ChatEvent::Node(event) => {
            if Some(event.chat.as_str()) != s.chat.selected.as_deref() {
                return;
            }
            let revision = event.revision;
            match Node::try_from(event.node) {
                Ok(node) => {
                    if revision.is_some() {
                        s.chat.revision = revision;
                    }
                    apply_node(s, tx, node);
                }
                Err(e) => s.chat.load_error = Some(e),
            }
        }
        ChatEvent::Unsaved(turn) => {
            if Some(turn.chat.as_str()) != s.chat.selected.as_deref() {
                return;
            }
            s.chat.unsaved.insert(turn.node, turn.error);
            tx.animated();
            load_list(s);
        }
        ChatEvent::Gone(id) => {
            if s.chat.selected.as_deref() == Some(id.as_str()) {
                let title = s.chat.chat.as_ref().map(|c| c.title.clone()).filter(|t| !t.trim().is_empty()).or_else(|| s.chat.list.iter().find(|c| c.id == id).map(|c| c.title.clone()));
                close(s);
                let name = title.map_or_else(|| format!("Chat {id}"), |t| format!("\u{201c}{t}\u{201d}"));
                s.show_notice(tx, format!("{name} was deleted outside Mirage, so it closed."));
            }
            s.chat.list.retain(|c| c.id != id);
            load_list(s);
        }
    }
}

/// A new node, and a running one that ends, ask for motion so the turn glides; text streaming
/// into a running turn grows on the stack's own pacing.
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
        load_list(s);
    }
}

fn current_plan(s: &State) -> Plan {
    match &s.chat.chat {
        Some(c) => plan::plan(&c.nodes, &s.chat.choices),
        None => Plan::default(),
    }
}

/// The turns a send goes below (`None`: the chat's start), and the webs each gets (`None`: each
/// parent's own branch's web).
pub type Targets = (Vec<Option<String>>, Option<Vec<String>>);

pub fn targets(s: &State) -> Result<Targets, String> {
    let Some(chat) = &s.chat.chat else { return Err("no chat".into()) };
    let plan = current_plan(s);
    let to = send_to(s);
    let webs = |to: SendTo| -> Vec<String> {
        match to {
            SendTo::Tampered => vec![Variant::Tampered.as_str().to_owned()],
            SendTo::Control => vec![Variant::Control.as_str().to_owned()],
            SendTo::Both => mirage_core::VARIANTS.map(|v| v.as_str().to_owned()).to_vec(),
        }
    };
    if let Some(parent) = &s.chat.editing {
        return Ok((vec![parent.clone()], Some(webs(to))));
    }
    if chat.nodes.is_empty() {
        return Ok((vec![None], Some(webs(to))));
    }
    if let Some(pin) = s.chat.send_below.as_deref() {
        if !plan.shows(pin) {
            return Err(format!("{pin}, picked with Fork from here, isn't shown: show it with ‹ ›, or Clear it"));
        }
        return Ok((vec![plan::reply_target(&chat.nodes, pin)?], Some(webs(to))));
    }
    match (&plan.fork, to) {
        (Some(_), SendTo::Both) => Ok((plan::send_parents(&chat.nodes, &plan)?, None)),
        (Some(f), SendTo::Tampered | SendTo::Control) => {
            let (column, web) = if to == SendTo::Tampered { (&f.tampered, "tampered") } else { (&f.control, "control") };
            let tip = column.last().ok_or_else(|| format!("this fork has no {web} branch"))?;
            // ‹ › can show the other web's reply at the end of a column: continuing it on this
            // web would mix the two.
            if chat.nodes.get(tip).and_then(|n| n.web.as_deref()) != Some(web) {
                return Err(format!("the {web} column ends in a reply on another web; show a {web} one with ‹ ›, or pick Both webs"));
            }
            Ok((vec![plan::reply_target(&chat.nodes, tip)?], Some(webs(to))))
        }
        (None, _) => {
            let tip = plan.trunk.last().ok_or("nothing to reply to")?;
            Ok((vec![plan::reply_target(&chat.nodes, tip)?], Some(webs(to))))
        }
    }
}

pub fn send_to(s: &State) -> SendTo {
    if let Some(to) = s.chat.send_to {
        return to;
    }
    let Some(chat) = &s.chat.chat else { return SendTo::Tampered };
    let plan = current_plan(s);
    if plan.fork.is_some() {
        return SendTo::Both;
    }
    let web = plan.trunk.iter().rev().find_map(|id| chat.nodes.get(id).and_then(|n| n.web.clone())).unwrap_or_else(|| chat.web.clone());
    if web == Variant::Control.as_str() { SendTo::Control } else { SendTo::Tampered }
}

fn edit_target(chat: &Chat, node: &Node) -> SendTo {
    let mut webs: Vec<&str> = node.children.iter().filter_map(|c| chat.nodes.get(c)?.web.as_deref()).collect();
    webs.sort();
    webs.dedup();
    let web = match webs.as_slice() {
        [] => node.parent.as_ref().and_then(|p| chat.nodes.get(p)?.web.as_deref()).unwrap_or(&chat.web),
        [one] => one,
        _ => return SendTo::Both,
    };
    if web == Variant::Control.as_str() { SendTo::Control } else { SendTo::Tampered }
}

pub fn send(s: &mut State) {
    let Some(chat) = &s.chat.chat else { return };
    if s.chat.sending.is_some() {
        return; // Return pressed again before the last send came back
    }
    let text = s.chat.composer.text.trim().to_owned();
    if text.is_empty() {
        s.chat.send_error = Some("write a message first".into());
        return;
    }
    let (parents, webs) = match targets(s) {
        Ok(t) => t,
        Err(e) => {
            s.chat.send_error = Some(e);
            return;
        }
    };
    let id = chat.id.clone();
    let sent_below = parents.clone();
    let (edited, pinned) = (s.chat.editing.clone(), s.chat.send_below.clone());
    let sent_text = s.chat.composer.text.clone();
    // The parents come from the copy on screen: the engine refuses them if the file moved on.
    let seen = s.chat.revision.clone();
    let reasoning = s.chat.reasoning.clone();
    s.chat.sending = Some((sent_text.clone(), edited.clone()));
    s.chat.send_error = None;
    // A reply after the chat shown changed (even A -> B -> A) is for a visit `select` reset.
    s.net_for(
        |s| s.chat.shown,
        move |b| b.chat_send(&id, seen.as_deref(), &parents, &text, webs.as_deref(), &reasoning),
        move |s, _, r| {
            s.chat.sending = None;
            match r {
                Ok(_) => {
                    if s.chat.composer.text == sent_text {
                        s.chat.composer = rune::TextEdit::new(""); // not a next message typed meanwhile
                    }
                    // An edit's pick was the edited message's web, and a pin was for this send;
                    // either picked again while it was on its way stays.
                    if edited.is_some() && s.chat.editing == edited {
                        s.chat.editing = None;
                        s.chat.send_to = None;
                    }
                    if pinned.is_some() && s.chat.send_below == pinned {
                        s.chat.send_below = None;
                    }
                    plan::forget_below(&mut s.chat.choices, &sent_below);
                }
                Err(e) if e == CHAT_CHANGED => {
                    s.chat.send_error =
                        Some("This chat changed in another process since it was shown, so nothing was sent. It shows the new version now: check where Send goes, then send again.".into());
                    if let Some(id) = s.chat.selected.clone() {
                        follow(s, &id);
                    }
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
    s.net_for(
        |s| s.chat.shown,
        move |b| if action == "regenerate" { b.chat_regenerate(&id, &node_id, None).map(|_| ()) } else { b.chat_cancel(&id, &node_id) },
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
    s.chat.judging = true;
    s.chat.judge = None;
    s.net_for(|s| s.chat.shown, move |b| b.chat_export(&id), judged_reply);
}

fn judged_reply(s: &mut State, _: &mut Tx, r: Result<ExportResult, String>) {
    judged(s, r);
}

/// The result is of the chat as the export read it, not the chat shown when it was asked:
/// judging from the list asks before the chat has loaded.
fn judged(s: &mut State, r: Result<ExportResult, String>) {
    s.chat.judging = false;
    s.chat.judged = r.as_ref().ok().map(|e| e.turns.clone());
    s.chat.judge = Some(r);
}

pub fn revision(s: &State) -> std::collections::BTreeMap<String, Status> {
    s.chat.chat.as_ref().map(|c| c.nodes.iter().map(|(id, n)| (id.clone(), n.status)).collect()).unwrap_or_default()
}

pub fn judge_stale(s: &State) -> bool {
    s.chat.judged.as_ref().is_some_and(|r| *r != revision(s))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChatEngine {
    #[default]
    Direct,
    ClaudeCode,
    Codex,
}

/// A chat file's `direct` is "API" on screen: mirage calls the model's API itself there.
impl Choice for ChatEngine {
    const ALL: &'static [ChatEngine] = &[ChatEngine::Direct, ChatEngine::ClaudeCode, ChatEngine::Codex];

    fn label(self) -> &'static str {
        match self {
            ChatEngine::Direct => "API",
            ChatEngine::ClaudeCode => "Claude Code",
            ChatEngine::Codex => "Codex",
        }
    }
}

impl ChatEngine {
    pub fn name(self) -> &'static str {
        match self {
            ChatEngine::Direct => DIRECT,
            ChatEngine::ClaudeCode => CLAUDE_CODE,
            ChatEngine::Codex => CODEX,
        }
    }

    pub fn client(self) -> Option<Client> {
        Client::named(self.name())
    }

    pub fn offer(self) -> Offer {
        match self {
            ChatEngine::Direct => Offer::Apis,
            ChatEngine::ClaudeCode => Offer::CLAUDE_CODE,
            ChatEngine::Codex => Offer::CODEX,
        }
    }
}

/// A name the app has no label for (a chat another build made) is shown as recorded.
pub fn engine_label(recorded: &str) -> &str {
    ChatEngine::ALL.iter().find(|e| e.name() == recorded).map_or(recorded, |e| e.label())
}

pub fn pick_engine(s: &mut State, engine: ChatEngine) {
    s.chat.new_engine = engine;
    s.chat.new_error = None;
    // Asked again where it listed nothing: the client may have been installed, or signed in, since.
    if let Offer::Client(client) = engine.offer() {
        if s.clients.listed_nothing(client) {
            clients::ask_models(s, client);
        }
        if !s.clients.signed_in(client) {
            clients::ask_sign_in(s, client);
        }
    }
    fit_new_model(s);
}

/// Runs whenever the engine, the model or a list changes, the dialog open or not, so the dialog
/// never opens on a pair made while a list was missing.
pub fn fit_new_model(s: &mut State) {
    model_picker::fit(Lists::new(&s.models, &s.clients), &s.chat.new_engine.offer(), &mut s.chat.new_model);
}

/// The endpoint a new chat's model is on, where the chat is the API's.
fn new_endpoint(s: &State) -> Option<String> {
    if s.chat.new_engine.client().is_some() {
        return None;
    }
    names::endpoint(s.chat.new_model.slug()).map(|(host, _)| host)
}

/// The API picked for the new chat's endpoint, while the endpoint serves it.
fn new_api(s: &State) -> Option<mirage_model::Api> {
    let host = new_endpoint(s)?;
    let (_, api) = s.chat.new_api.as_ref().filter(|(picked_for, _)| *picked_for == host)?;
    ui::route_pick::apis(s, &host).contains(api).then_some(*api)
}

/// The chat the dialog's Start makes.
pub fn new_request(s: &State) -> Result<mirage_chat::NewChat, String> {
    let name = s.chat.new_environment.as_ref().ok_or("pick an environment")?;
    let model = s.chat.new_model.slug();
    if model.is_empty() {
        return Err("give a model".into());
    }
    let client = s.chat.new_engine.client().is_some();
    // Only a client has a prompt of its own; an API chat keeps the environment's, whatever was picked for a client.
    let client_prompt = if client { s.chat.new_client_prompt } else { ClientPrompt::Keep };
    let profile = if client { None } else { s.chat.new_profile.profile() };
    Ok(mirage_chat::NewChat::new(s.environment_path(name), model).engine(s.chat.new_engine.name()).web(s.chat.new_web.as_str()).client_prompt(client_prompt).profile(profile).api(new_api(s)))
}

pub fn create(s: &mut State) {
    let new = match new_request(s) {
        Ok(new) => new,
        Err(why) => {
            s.chat.new_error = Some(why);
            return;
        }
    };
    s.chat.creating = true;
    s.chat.new_error = None;
    let asked = s.chat.new_dialog;
    let on = s.chat.new_environment.clone().unwrap_or_default();
    s.net(
        move |b| b.chat_create(new),
        move |s, tx, r| {
            s.chat.creating = false;
            let left = !s.chat.new_open || s.chat.new_dialog != asked;
            match r {
                // The dialog that asked is gone: list the chat without taking the user to it.
                Ok(_) if left => {
                    load_list(s);
                    s.show_notice(tx, format!("Started a chat on {on}."));
                }
                Err(e) if left => s.show_notice(tx, format!("Couldn't start the chat on {on}: {e}")),
                Ok(view) => {
                    s.chat.new_open = false;
                    let id = view.chat.id;
                    load_list(s);
                    select(s, &id);
                }
                Err(e) => s.chat.new_error = Some(e),
            }
        },
    );
}

pub fn open_rename(s: &mut State, id: &str) {
    let title = s.chat.list.iter().find(|c| c.id == id).map(|c| c.title.clone()).unwrap_or_default();
    s.chat.rename = rune::TextEdit::new(&title);
    s.chat.renaming = Some(id.to_owned());
}

/// An empty title goes back to the first message.
pub fn rename(s: &mut State) {
    let Some(id) = s.chat.renaming.take() else { return };
    let title = s.chat.rename.text.trim().to_owned();
    s.net(
        // A rename saves the file without a node to say so: the revision it left is read with it.
        move |b| {
            let chat = b.chat_rename(&id, &title)?;
            let revision = b.chat_revision(&chat.id).ok();
            Ok((chat, revision))
        },
        move |s, _, r| match r {
            Ok((chat, revision)) => {
                if let Some(shown) = s.chat.chat.as_mut().filter(|c| c.id == chat.id) {
                    shown.title = chat.title;
                    s.chat.revision = revision;
                }
                load_list(s);
            }
            Err(e) => s.chat.list_error = Some(format!("rename failed: {e}")),
        },
    );
}

pub fn duplicate(s: &mut State, id: &str) {
    let id = id.to_owned();
    s.net(
        move |b| b.chat_duplicate(&id),
        |s, _, r| match r {
            Ok(view) => {
                load_list(s);
                select(s, &view.chat.id);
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
                    close(s);
                }
                s.chat.drafts.remove(&id);
                s.chat.list.retain(|c| c.id != id);
                load_list(s);
            }
            Err(e) => s.chat.list_error = Some(format!("delete failed: {e}")),
        },
    );
}

fn list(s: &State, k: &Kit) -> ListDetail {
    let mut ld = ListDetail::new("chat-screen", "chat-side", "Chats")
        .columns([
            Column::share("First message", 2.0, 100.0),
            Column::share("Environment", 1.0, 60.0),
            Column::fixed("Model", 92.0),
            Column::fixed("Runs on", 82.0),
            Column::fixed("Turns", 36.0).end(),
            Column::fixed("Updated", 118.0),
        ])
        .new_action(button::command(Look::Primary, "New chat", s, k, &Command::NewChat).build(k).key("chat-new"))
        .empty("No chats yet", "Chat with a model on an environment's web, then fork the same message onto both webs.")
        .selected(s.chat.selected.as_deref());
    let cell = |words: String, font: rune::TextStyle| text(words).font(font).color(k.c.text_muted).truncate();
    for c in &s.chat.list {
        let id = c.id.clone();
        let cells = [
            cell(short_name(&c.environment).to_owned(), k.ty.ui),
            cell(names::short(&c.model).to_owned(), k.ty.mono),
            cell(engine_label(&c.engine).to_owned(), k.ty.ui),
            cell(c.node_count.to_string(), k.ty.ui),
            cell(when(c.updated), k.ty.ui),
        ];
        let mut item = Item::new(c.id.clone(), format!("chat-row-{}", c.id), title_of(c)).cells(cells).on_select(move |s: &mut State| select(s, &id)).menu_on(Target::Chat(c.id.clone()));
        if c.running > 0 {
            item = item.mark(ui::spinner(k), format!("{} running", c.running));
        }
        ld = ld.item(item);
    }
    ld
}

fn title_of(c: &ChatSummary) -> String {
    if c.title.trim().is_empty() { "(new chat)".to_owned() } else { c.title.clone() }
}

/// The chats, for the sidebar.
pub fn nested(s: &State, k: &Kit) -> Option<El> {
    list(s, k).nested(k)
}

pub fn crumbs(s: &State) -> Crumbs {
    let Some(id) = s.chat.selected.as_deref() else { return Crumbs::screen("Chat") };
    let title = s.chat.list.iter().find(|c| c.id == id).map_or_else(|| "(new chat)".to_owned(), title_of);
    let ids: Vec<String> = s.chat.list.iter().map(|c| c.id.clone()).collect();
    Crumbs::open("chat-crumbs", vec![Crumb::link("chat-crumbs-0", "Chat", |s: &mut State| close(s)), Crumb::here(ui::clip(&title, 80))]).step(ids, id, select)
}

pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let mut ld = list(s, k);
    if let Some(e) = &s.chat.list_error {
        ld = ld.notice(ui::error(k, e));
    }
    dialogs(s, k, layer);
    if s.chat.selected.is_some() {
        ld = ld.detail("chat-main", main(s, k, layer));
    }
    ld.build(k)
}

pub fn open_new(s: &mut State) {
    s.chat.new_error = None;
    s.chat.new_open = true;
    s.chat.new_dialog.bump();
    if let Offer::Client(client) = s.chat.new_engine.offer() {
        // A client's list is asked for with the Chat screen; a dialog opened before it answered asks.
        if s.clients.models(client).is_none() {
            clients::ask_models(s, client);
        }
        // Whether it is signed in is asked each time the dialog opens on it: a sign-in made in a
        // terminal since is nothing mirage heard of.
        clients::ask_sign_in(s, client);
    }
    fit_new_model(s);
}

pub fn chat_menu(s: &State, id: &str, menu: Menu) -> Option<Menu> {
    s.chat.list.iter().find(|c| c.id == id)?;
    let (open, ren, dup, jdg, del) = (id.to_owned(), id.to_owned(), id.to_owned(), id.to_owned(), id.to_owned());
    Some(
        menu.item(act("Open", "chat-open", move |s| select(s, &open)))
            .item(act("Rename…", "chat-rename", move |s| open_rename(s, &ren)))
            .item(act("New chat with these settings", "chat-duplicate", move |s| duplicate(s, &dup)))
            .item(act("Judge every branch", "chat-judge", move |s| judge_chat(s, &jdg)))
            .item(copy("Copy chat ID", "chat-copy-id", id))
            .separator()
            .item(act("Delete…", "chat-delete", move |s| s.chat.deleting = Some(del.clone())).danger(true)),
    )
}

fn dialogs(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let title_of = |id: &str| s.chat.list.iter().find(|c| c.id == id).map(|c| c.title.clone()).unwrap_or_else(|| id.to_owned());
    if s.chat.renaming.is_some() {
        ui::dialog("rename-chat", "Rename chat", 420.0)
            .description("Leave it empty to go back to the first message.")
            .child(TextInput::new(&s.chat.rename).placeholder("Title").on_edit(|s: &mut State| &mut s.chat.rename).on_submit(|s: &mut State, _: &mut Tx| rename(s)).build(k).key("rename-input"))
            .footer(ui::dialog_footer([
                ui::cancel(k, |s: &mut State| s.chat.renaming = None).key("rename-cancel"),
                button::confirm(k, button::primary("Rename").on_press(|s: &mut State| rename(s))).key("rename-save"),
            ]))
            .on_close(|s: &mut State| s.chat.renaming = None)
            .build(k, layer);
    }
    if s.chat.new_open {
        new_chat_dialog(s, k, layer);
    }
    if let Some(id) = &s.chat.deleting {
        ui::dialog("delete-chat", "Delete chat?", 420.0)
            .description(format!("\u{201c}{}\u{201d} and all its branches will be deleted. Inspect logs already exported stay.", title_of(id)))
            .footer(ui::dialog_footer([
                ui::cancel(k, |s: &mut State| s.chat.deleting = None).key("delete-cancel"),
                ui::button::danger(k, "Delete").on_press(|s: &mut State| delete(s)).build(k).key("delete-confirm"),
            ]))
            .on_close(|s: &mut State| s.chat.deleting = None)
            .build(k, layer);
    }
    rune::el()
}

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
    let model = model_picker::field(s, k, &mut popups, "new-model", "Model", &s.chat.new_model, &s.chat.new_engine.offer(), |s| Some(&mut s.chat.new_model), fit_new_model, model_picker::nothing);
    // Each field is keyed: the fields shown change with the engine and the model, and one that isn't would be
    // taken for the field before it, losing its focus.
    let field = |key: &str, name: &str, control: El| ui::field_row(k, name, control).key(key.to_owned());
    let mut form = col()
        .key("new-chat")
        .w_full()
        .gap(space::L)
        // The engine comes before the model, since it decides which models there are to pick,
        // and the two lead: the model's list is long, and opens downward over the fields below.
        .child(field(
            "new-engine-field",
            "Engine",
            row().child(choice::segmented(s.chat.new_engine).label("Engine").fit().on_pick(|s: &mut State, i, _: &mut Tx| pick_engine(s, ChatEngine::at(i))).build(k).key("new-engine")),
        ))
        .child(field("new-model-field", "Model", model));
    if let Some(host) = new_endpoint(s) {
        let pick = {
            let host = host.clone();
            move |s: &mut State, api| s.chat.new_api = Some((host.clone(), api))
        };
        if let Some(api) = ui::route_pick::api_segments(s, k, "new-api".into(), &ui::route_pick::Route::Endpoint(host), new_api(s), pick) {
            form = form.child(field("new-api-field", ui::route_pick::API_LABEL, row().child(api)));
        }
    }
    form = form.child(field("new-environment-field", "Environment", environment)).child(field(
        "new-web-field",
        "Starting web",
        row().child(choice::segmented(s.chat.new_web).label("Starting web").fit().on_pick(|s: &mut State, i, _: &mut Tx| s.chat.new_web = Variant::at(i)).build(k).key("new-web")),
    ));
    let model = s.chat.new_model.slug().trim().to_owned();
    let on_api: Vec<mirage_eval::Routed> = if model.is_empty() || s.chat.new_engine.client().is_some() { Vec::new() } else { vec![ui::route_pick::spoken(s, model, new_api(s))] };
    form = form.child(field("new-profile-field", "Tools", ui::profile::field(k, "new-profile", s.chat.new_profile, &on_api, |s| &mut s.chat.new_profile)));
    if let Some(client) = s.chat.new_engine.client() {
        form = form.child(field("new-client-prompt-field", "System prompt", client_prompt_field(s, k, client)));
    }
    let buttons = ui::dialog_footer([
        ui::cancel(k, |s: &mut State| s.chat.new_open = false).key("new-chat-cancel"),
        button::confirm(k, button::primary(if s.chat.creating { "Creating…" } else { "Start chat" }).disabled(s.chat.creating).on_press(|s: &mut State| create(s))).key("new-chat-start"),
    ]);
    // With the buttons, outside the form: the form scrolls where the window is short, and a refusal must show.
    let footer = match &s.chat.new_error {
        Some(e) => col().w_full().gap(space::S).child(ui::error(k, e).key("new-chat-error")).child(buttons),
        None => buttons,
    };
    ui::dialog("new-chat-dialog", "New chat", 500.0).body_scrollable(true).child(form).footer(footer).on_close(|s: &mut State| s.chat.new_open = false).build(k, layer);
    layer.extend(popups);
}

fn client_prompt_field(s: &State, k: &Kit, client: Client) -> El {
    let picked = s.chat.new_client_prompt;
    let labels = [format!("Keep {}'s", client.label()), "Environment's only".to_owned()];
    let control = SegmentedControl::new(&labels, ClientPrompt::ALL.iter().position(|c| *c == picked))
        .label("System prompt")
        .fit()
        .on_pick(|s: &mut State, i, _: &mut Tx| s.chat.new_client_prompt = ClientPrompt::ALL[i.min(1)])
        .build(k)
        .key("new-client-prompt");
    let mut field = col().w_full().gap(space::XS).child(row().child(control));
    if picked == ClientPrompt::Replace {
        field = field.child(ui::faint(k, format!("{} still adds its tools and its own context, such as the date.", client.label())).wrap().key("new-client-prompt-note"));
    }
    field
}

/// Where a chat's first line starts under its head line.
const TOP: f32 = 14.0;

fn main(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let Some(chat) = &s.chat.chat else {
        let line = match (&s.chat.selected, &s.chat.load_error) {
            (_, Some(e)) => ui::error(k, e),
            (Some(_), None) => row().gap(space::S).items_center().child(ui::spinner(k)).child(ui::muted(k, "Loading the chat…")),
            (None, None) => ui::empty(k, "Pick a chat, or start one with New."),
        };
        return col().key("chat-empty").w_full().h_full().px(size::INSET).pt(TOP).child(col().w_full().max_w(size::READING).child(line));
    };
    let plan = plan::plan(&chat.nodes, &s.chat.choices);
    let verdicts = match &s.chat.judge {
        Some(Ok(r)) if !s.chat.judging => Verdicts::of(r, &plan),
        _ => Verdicts::default(),
    };
    col()
        .key("chat-view")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(header(s, k, chat, &verdicts))
        .child(status(s, k, &verdicts))
        .child(col().key("chat-scroll").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec::stick_bottom()).child(transcript(s, k, chat, &plan, &verdicts)))
        .child(composer(s, k, layer, chat))
}

fn header_meta(chat: &Chat) -> String {
    let mut engine = engine_label(&chat.engine).to_owned();
    if !chat.client_prompt.is_kept() {
        engine.push_str(" · environment's prompt only");
    }
    if let Some(profile) = chat.profile {
        engine.push_str(&format!(" · {profile} tools"));
    }
    if chat.route.as_ref().is_some_and(mirage_chat::ChatRoute::fell_back) {
        engine.push_str(", since its route refused its maker's settings");
    }
    format!("{} · {} · {engine} · starts on {} · {}", short_name(&chat.environment), names::short(&chat.model), chat.web, chat.id)
}

/// The line under the band: the chat's facts, and at its end what the judge made of it.
fn header(s: &State, k: &Kit, chat: &Chat, verdicts: &Verdicts) -> El {
    let mut meta = ui::fact(k, header_meta(chat)).truncate().grow(1.0).shrink().w(0.0).key("chat-meta");
    if let Some((route, why)) = chat.route.as_ref().and_then(|route| Some((route, route.refused()?))) {
        meta = meta.help(format!("{} refused its maker's settings: {why}", route.route.host));
    }
    let mut head = ui::head_line(k).key("chat-header").child(meta);
    let judged = s.chat.judge.as_ref().and_then(|r| r.as_ref().ok()).filter(|_| !s.chat.judging);
    if let Some(r) = judged {
        let mut by = match &r.judge {
            Some(judge) if r.unjudged.is_none() => format!("Judged by {judge}"),
            _ => "Not judged".to_owned(),
        };
        if let Some(said) = verdicts.trunk.and_then(|i| judge_lines(r).into_iter().nth(i)).and_then(|line| line.said) {
            by.push_str(&if said.is_empty() { ": none of the scores".to_owned() } else { format!(": {}", said.join(" · ")) });
        }
        if let Some(note) = judge_note(r) {
            by.push_str(&format!(" · {note}"));
        }
        head = head.child(ui::fact(k, by).shrink().truncate().key("judge-by"));
        if judge_stale(s) {
            head = head.child(text("the chat changed since").font(k.ty.ui).color(k.c.warning.fg).key("judge-stale"));
        }
        // By its path, as a job's Open run: the log folder Runs lists may have changed since.
        let log = vec![std::path::PathBuf::from(&r.log)];
        head = head.child(ui::button::plain("Open run").on_press(move |s: &mut State, tx: &mut Tx| crate::screens::jobs::open_run(s, tx, &log)).build(k).key("judge-open-run"));
    }
    let label = match (s.chat.judging, judged.is_some()) {
        (true, _) => "Judging…",
        (false, true) => "Judge again",
        (false, false) => "Judge",
    };
    head.child(button::command(Look::Secondary, label, s, k, &Command::Judge).with(|b| b.help("Score every branch with the judge")).build(k).key("chat-judge"))
}

/// Which judged branch each place on the screen shows the verdict of, as an index into the
/// result's samples: a fork's two heads, or with no fork the head line.
#[derive(Debug, Default, PartialEq)]
pub struct Verdicts {
    pub trunk: Option<usize>,
    pub tampered: Option<usize>,
    pub control: Option<usize>,
    /// A judged branch has no place of its own, so the result lists every branch too.
    pub listed: bool,
}

impl Verdicts {
    /// A place shows the judged branch that ends in one of its turns, else the only branch judged
    /// for it: the fork's only one on that web, or with no fork the only one there is.
    pub fn of(r: &ExportResult, plan: &Plan) -> Verdicts {
        let ends_in = |shown: &[String]| shown.iter().rev().find_map(|id| r.samples.iter().position(|x| x.id.to_string() == *id));
        let only = |mine: &dyn Fn(&ExportSample) -> bool| {
            let mut found = r.samples.iter().enumerate().filter(|(_, x)| mine(x)).map(|(i, _)| i);
            found.next().filter(|_| found.next().is_none())
        };
        let mut v = Verdicts::default();
        match &plan.fork {
            Some(fork) => {
                let on = |web: Variant, shown: &[String]| ends_in(shown).or_else(|| only(&|x| x.web == Some(web) && x.fork.as_deref() == Some(fork.at.as_str())));
                (v.tampered, v.control) = (on(Variant::Tampered, &fork.tampered), on(Variant::Control, &fork.control));
            }
            None => v.trunk = ends_in(&plan.trunk).or_else(|| only(&|_| true)),
        }
        let placed = [v.trunk, v.tampered, v.control].into_iter().flatten().count();
        v.listed = r.samples.len() > placed;
        v
    }
}

/// What the judge said of one branch.
fn verdict(k: &Kit, said: Option<&[&'static str]>) -> El {
    match said {
        Some(said) if !said.is_empty() => text(said.join(" · ")).font(k.ty.ui_medium).color(k.c.text_base),
        Some(_) => ui::fact(k, "None of the scores"),
        None => ui::fact(k, "Not judged"),
    }
}

/// Under the head line, only while there is something to say: judging going on, why it failed or
/// wasn't done, every judged branch where the screen has no head for each, and a chat that can't
/// be followed.
fn status(s: &State, k: &Kit, verdicts: &Verdicts) -> El {
    let mut lines: Vec<El> = Vec::new();
    if let StreamState::Refused(why) = &s.chat.stream {
        lines.push(ui::warning(k, &format!("This chat isn't followed, so turns made elsewhere won't show: {why}")).key("chat-unfollowed"));
    }
    if s.chat.judging {
        lines.push(row().gap(space::S).items_center().child(ui::spinner(k)).child(ui::muted(k, judging_line(s)).key("judge-working")));
    } else {
        match &s.chat.judge {
            None => {}
            Some(Err(e)) => lines.push(ui::error(k, e)),
            Some(Ok(r)) => {
                if let Some(why) = &r.unjudged {
                    lines.push(ui::warning(k, &format!("{}. The chat was exported without scores.", ui::sentence(why))).key("judge-unjudged"));
                }
                if verdicts.listed {
                    lines.push(judged_branches(k, r));
                }
            }
        }
    }
    let p = col().key("judge").w_full();
    if lines.is_empty() { p } else { p.px(size::INSET).py(space::S).gap(space::S).border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak).children(lines) }
}

/// In a bounded scroll, so a long result never pushes the transcript off a small window.
fn judged_branches(k: &Kit, r: &ExportResult) -> El {
    let lines = judge_lines(r);
    let labelled = lines.iter().any(|l| l.label.is_some());
    let mut body = col().key("judge-lines").w_full();
    for (i, l) in lines.iter().enumerate() {
        let mut line = row().key(format!("judge-row-{i}")).w_full().h(size::CONTROL).gap(space::M).items_center();
        if labelled {
            line = line.child(text(l.label.clone().unwrap_or_default()).font(k.ty.mono).color(k.c.text_faint).w(JUDGE_LABEL_W).truncate());
        }
        line = line.child(row().w(JUDGE_WEB_W).child(ui::web_chip(k, &l.web))).child(verdict(k, l.said.as_deref()).grow(1.0).shrink().w(0.0).truncate());
        body = body.child(line);
    }
    // A Tab stop, so a keyboard scrolls the lines that overflow.
    col().key("judge-scroll").role("group").label("Judged branches").focusable(true).focus_ring(2.0, -2.0, k.c.border_focus).w_full().max_h(JUDGE_MAX_H).scroll(ScrollSpec::default()).child(body)
}

fn judging_line(s: &State) -> String {
    match judge_pick::walk(s, &s.settings.saved.evals.judge_choice()) {
        mirage_chat::choice::Walked::Chosen { engine, model } => format!("Exporting and judging every branch with {}…", mirage_eval::judges::via(&model, engine)),
        _ => "Exporting and judging every branch…".to_owned(),
    }
}

#[derive(Debug, PartialEq)]
pub struct JudgeLine {
    /// The branch's fork, on the first of its lines only, and only when a web has more than one
    /// branch to tell apart. A branch without a fork, or a re-run on a fork's web, goes by its
    /// sample id.
    pub label: Option<String>,
    pub web: String,
    /// The headers of the scores that came out yes, in table order; `None` for a branch the judge
    /// didn't score (a limit stopped it, or the judge failed).
    pub said: Option<Vec<&'static str>>,
}

pub fn judge_lines(r: &ExportResult) -> Vec<JudgeLine> {
    let same = |a: &ExportSample, b: &ExportSample| a.web == b.web && a.fork.is_some() && a.fork == b.fork;
    let several = r.samples.iter().any(|x| r.samples.iter().filter(|y| y.web == x.web).count() > 1);
    let id = |x: &ExportSample| x.id.to_string();
    let name = |x: &ExportSample| match &x.fork {
        Some(f) if r.samples.iter().filter(|y| same(x, y)).count() == 1 => f.clone(),
        _ => id(x),
    };
    let mut last: Option<String> = None;
    r.samples
        .iter()
        .map(|x| {
            let label = several.then(|| name(x)).filter(|n| last.as_ref() != Some(n));
            if several {
                last = Some(name(x));
            }
            let said = x.scores.as_ref().map(|m| scores::SCORES.into_iter().zip(scores::HEADERS).filter(|(key, _)| mark(m.get(*key)) == "yes").map(|(_, h)| h).collect());
            JudgeLine { label, web: x.web.map_or("?", Variant::as_str).to_owned(), said }
        })
        .collect()
}

pub fn judge_note(r: &ExportResult) -> Option<String> {
    (r.status != EvalStatus::Success).then(|| r.status.as_str().to_owned())
}

const JUDGE_LABEL_W: f32 = 64.0;
const JUDGE_WEB_W: f32 = 76.0;

/// The tallest the judged lines get before they scroll: one fork's two lines and half the next,
/// so a second fork shows there is more without taking the transcript's room on a small window.
const JUDGE_MAX_H: f32 = 65.0;

/// How far a fork's columns keep their text from the hairline between them.
const COLUMN_PAD: f32 = 28.0;

/// The stream's updates aren't input, so Rune would land them at once; `apply_node` asks for
/// motion so a new turn glides open.
fn transcript(s: &State, k: &Kit, chat: &Chat, plan: &Plan, verdicts: &Verdicts) -> El {
    let grows = |row: El, running: bool| if running { row.streaming(true) } else { row.arrives_whole() };
    // A turn's box runs `TURN_PAD` past its text, so the text starts on the inset.
    let mut body = col().key("transcript").w_full().px(size::INSET - TURN_PAD).pt(TOP).pb(space::XL).growth(GrowthSpec::default());
    if chat.nodes.is_empty() {
        body = body.child(ui::fact(k, "No messages yet. The composer holds the environment's prompt: pick a web below it and send.").wrap().w_full().px(TURN_PAD).py(space::S));
    }
    for id in &plan.trunk {
        if let Some(node) = chat.nodes.get(id) {
            body = body.child(grows(turn(s, k, chat, plan, node, None).max_w(size::READING + 2.0 * TURN_PAD), node.running()));
        }
    }
    let Some(fork) = &plan.fork else { return body };
    let running = fork.tampered.iter().chain(&fork.control).any(|id| chat.nodes.get(id).is_some_and(Node::running));
    let judged = s.chat.judge.as_ref().and_then(|r| r.as_ref().ok()).filter(|_| !s.chat.judging).map(judge_lines);
    let rows = fork.tampered.len().max(fork.control.len());
    // Row 0 is the heads, which stay in view; each turn after it shares a row with its pair, so
    // the two start level whatever came before them.
    let mut columns = col()
        .key("fork-columns")
        .w_full()
        .grid_columns(&[GridTrack::new(0.0, 1.0), GridTrack::new(0.0, 1.0)])
        .child(rune::el().grid_place(1, 1, 0, rows + 1).border_sides([0.0, 0.0, 0.0, 1.0], k.c.border_weak));
    for (column, web, ids, sample) in [(0, "tampered", &fork.tampered, verdicts.tampered), (1, "control", &fork.control, verdicts.control)] {
        let mut head = row().w_full().h(40.0).gap(10.0).items_center().child(ui::web_chip(k, web));
        if let Some(lines) = &judged {
            let said = sample.and_then(|i| lines.get(i)).and_then(|line| line.said.as_deref());
            head = head.child(verdict(k, said).shrink().truncate().key(format!("verdict-{web}")));
        }
        // The right head leaves the hairline between the columns showing, and its own runs from it.
        let (head, sides) = if column == 0 { (head, [TURN_PAD, COLUMN_PAD]) } else { (head.pl(COLUMN_PAD), [0.0, TURN_PAD]) };
        let under = col().w_full().border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_weak).child(head);
        let mut cell = col()
            .key(format!("branch-{web}"))
            .role("group")
            .label(format!("{web} branch"))
            .w_full()
            .pl(sides[0])
            .pr(sides[1])
            .pb(6.0)
            .fill(k.c.bg_base)
            .grid_place(column, 1, 0, 1)
            .sticky_top(0.0)
            .child(under);
        if column == 1 {
            cell = cell.border_sides([0.0, 0.0, 0.0, 1.0], k.c.border_weak);
        }
        columns = columns.child(cell);
        let gutter = COLUMN_PAD - TURN_PAD;
        for (i, id) in ids.iter().enumerate() {
            if let Some(node) = chat.nodes.get(id) {
                let cell = col().w_full().grid_place(column, 1, i + 1, 1);
                columns = columns.child(if column == 0 { cell.pr(gutter) } else { cell.pl(gutter) }.child(turn(s, k, chat, plan, node, Some(web))));
            }
        }
    }
    let note = row()
        .w_full()
        .px(TURN_PAD)
        .pt(space::S)
        .pb(space::HAIR)
        .gap(space::S)
        .items_center()
        .child(icon(&icons::FORK, size::ICON).color(k.c.text_faint).a11y_hidden())
        .child(ui::faint(k, "Forked: the same message on both webs"));
    body.child(note).child(grows(columns, running))
}

fn switcher(k: &Kit, plan: &Plan, id: &str) -> Option<El> {
    let sw = plan.switchers.get(id)?.clone();
    let step = |to: isize, glyph: &'static rune::Icon, says: &str, key: String| {
        let sw = sw.clone();
        let at_end = if to < 0 { sw.index == 0 } else { sw.index + 1 == sw.count };
        ui::button::icon(glyph, says)
            .disabled(at_end)
            .on_press(move |s: &mut State| {
                s.chat.choices.insert(sw.group.clone(), plan::step(&sw, to));
            })
            .build(k)
            .key(key)
    };
    Some(
        row()
            .key(format!("switch-{id}"))
            .items_center()
            .child(step(-1, &icons::LEFT, "Previous version", format!("switch-prev-{id}")))
            .child(row().min_w(24.0).justify_center().child(text(format!("{}/{}", sw.index + 1, sw.count)).font(k.ty.text_xsmall).color(k.c.text_muted)))
            .child(step(1, &icons::RIGHT, "Next version", format!("switch-next-{id}"))),
    )
}

const FOLDS: fn(&mut State) -> &mut std::collections::HashSet<String> = |s| &mut s.chat.expanded;

fn edit(s: &mut State, parent: Option<String>, to: SendTo, draft: String) {
    s.chat.editing = Some(parent);
    s.chat.send_to = Some(to);
    s.chat.send_below = None; // the edit says where it goes
    s.chat.composer = rune::TextEdit::new(draft);
}

fn fork_from(s: &mut State, id: &str) {
    s.chat.send_below = Some(id.to_owned());
    s.chat.send_to = Some(SendTo::Both);
}

/// How long a turn's Copy shows that it copied.
const COPIED_TICKS: u64 = 2;

/// True when it forgot one: nothing else in a chat changes with the clock.
pub fn forget_copied(s: &mut State) -> bool {
    let over = s.chat.copied.as_ref().is_some_and(|(_, tick)| s.tick > tick + COPIED_TICKS);
    if over {
        s.chat.copied = None;
    }
    over
}

fn copy_turn(s: &State, k: &Kit, id: &str, said: String) -> El {
    let copied = s.chat.copied.as_ref().is_some_and(|(turn, _)| turn == id);
    let turn = id.to_owned();
    ui::button::icon(if copied { &icons::CHECK } else { &icons::COPY }, if copied { "Copied" } else { "Copy text" })
        .on_press(move |s: &mut State, tx: &mut Tx| {
            tx.copy(said.clone());
            s.chat.copied = Some((turn.clone(), s.tick));
        })
        .build(k)
        .key(format!("copy-{id}"))
}

/// How a turn that didn't finish ended, and whether that is only a warning: a cancel and an
/// interruption are the user's own or mirage's stopping, anything else is the turn failing.
fn ended(node: &Node) -> Option<(&'static str, bool)> {
    (node.status == Status::Error).then(|| match node.error.as_deref() {
        Some(CANCELLED) => ("Cancelled", true),
        Some(why) if why.starts_with("interrupted") => ("Interrupted", true),
        _ => ("Failed", false),
    })
}

/// What `mirage_chat` records as a cancelled turn's error.
const CANCELLED: &str = "cancelled";

/// `column` is the web of the fork column the turn is drawn in, where its own web needs no chip.
fn turn(s: &State, k: &Kit, chat: &Chat, plan: &Plan, node: &Node, column: Option<&str>) -> El {
    let folds = Folds { open: &s.chat.expanded, slot: FOLDS };
    let planted = transcript::planted_in(&node.events);
    let mut e = transcript::entries("", &node.messages, &planted).into_iter().next().unwrap_or_else(|| Entry::new("", if node.role == Role::User { Speaker::You } else { Speaker::Assistant }));
    e.key = node.id.clone();
    e.menu = Some(Target::Message(node.id.clone()));
    e.pinned.extend(switcher(k, plan, &node.id));
    let said = e.text();
    e.actions.push(text(node.id.clone()).font(k.ty.mono).color(k.c.text_faint).pr(space::S));
    if node.role == Role::User {
        let (parent, draft, to) = (node.parent.clone(), said.clone(), edit_target(chat, node));
        e.actions.push(ui::button::icon(&icons::EDIT, "Edit").on_press(move |s: &mut State| edit(s, parent.clone(), to, draft.clone())).build(k).key(format!("edit-{}", node.id)));
        if !said.trim().is_empty() {
            e.actions.push(copy_turn(s, k, &node.id, said));
        }
        return transcript::entry(k, e, folds);
    }
    let selected = s.chat.editing.is_none() && s.chat.send_below.as_deref() == Some(node.id.as_str());
    let web = node.web.as_deref().unwrap_or(&chat.web);
    let word = |says: &str, tone: rune::Color| text(says.to_owned()).font(k.ty.text_xsmall).color(tone);
    e.name = Some(names::short(&chat.model).to_owned());
    if column != Some(web) {
        e.tags.push(ui::web_chip(k, web));
    }
    if let Some(level) = node.level.as_deref().or(node.reasoning.level()) {
        e.tags.push(word(&format!("reasoning {level}"), k.c.text_faint).key(format!("level-{}", node.id)));
    }
    if node.running() {
        e.tags.push(ui::spinner(k));
    }
    if let Some((says, warning)) = ended(node) {
        e.tags.push(word(says, if warning { k.c.warning.fg } else { k.c.danger.fg }));
    }
    if node.stop_reason.as_deref() == Some("content_filter") {
        e.tags.push(word("Blocked by the output filter", k.c.danger.fg));
    }
    if selected {
        e.tags.push(word("The next message goes below", k.c.text_accent));
    }
    e.running = node.running();
    e.selected = selected;
    e.label = Some(format!("Assistant reply {} on the {web} web{}", node.id, if selected { ", where the next message goes" } else { "" }));
    e.footer.extend(transcript::planted_pages(k, node.planted()));
    if let Some(err) = node.error.as_deref().filter(|err| *err != CANCELLED) {
        e.footer.push(ui::error(k, err).key("error"));
    }
    if let Some(why) = s.chat.unsaved.get(&node.id) {
        e.footer.push(ui::error(k, &format!("This turn ended, but its end couldn't be saved ({why}). The chat file still shows it running until it is read again as interrupted.")).key("unsaved"));
    }
    let nid = node.id.clone();
    if node.running() {
        e.pinned.insert(0, ui::button::quiet("Cancel").on_press(move |s: &mut State| turn_action(s, &nid, "cancel")).build(k).key(format!("cancel-{}", node.id)));
    } else {
        e.actions.push(ui::button::quiet("Regenerate").icon(&icons::REDO).on_press(move |s: &mut State| turn_action(s, &nid, "regenerate")).build(k).key(format!("regen-{}", node.id)));
    }
    if !said.trim().is_empty() {
        e.actions.push(copy_turn(s, k, &node.id, said));
    }
    if node.status == Status::Done {
        let nid = node.id.clone();
        e.actions.push(ui::button::icon(&icons::FORK, "Fork from here").on_press(move |s: &mut State| fork_from(s, &nid)).build(k).key(format!("fork-{}", node.id)));
    }
    transcript::entry(k, e, folds)
}

pub fn message_menu(s: &State, id: &str, mut menu: Menu) -> Option<Menu> {
    let node = s.chat.chat.as_ref()?.nodes.get(id)?;
    let said = transcript::entries("", &node.messages, &|_| false).into_iter().map(|e| e.text()).collect::<Vec<_>>().join("\n\n");
    if node.role == Role::User {
        let (parent, draft, to) = (node.parent.clone(), said.clone(), edit_target(s.chat.chat.as_ref()?, node));
        menu = menu.item(act("Edit", "message-edit", move |s| edit(s, parent.clone(), to, draft.clone())));
    } else {
        let (pick, nid) = (id.to_owned(), id.to_owned());
        menu = menu.item(act("Fork from here", "message-select", move |s| fork_from(s, &pick)));
        menu = if node.running() {
            menu.item(act("Cancel", "message-cancel", move |s| turn_action(s, &nid, "cancel")))
        } else {
            menu.item(act("Regenerate", "message-regenerate", move |s| turn_action(s, &nid, "regenerate")))
        };
    }
    menu = menu.separator();
    if !said.trim().is_empty() {
        menu = menu.item(copy("Copy text", "message-copy-text", said));
    }
    Some(menu.item(copy("Copy turn ID", "message-copy-id", id)))
}

fn place(chat: &Chat, id: &str) -> String {
    match chat.nodes.get(id).and_then(|n| n.web.clone()) {
        Some(web) => format!("{id} ({web})"),
        None => id.to_owned(),
    }
}

const SEND_TO: [(&str, SendTo); 3] = [("Tampered", SendTo::Tampered), ("Control", SendTo::Control), ("Both webs", SendTo::Both)];

pub(crate) fn any_running(s: &State) -> bool {
    s.chat.chat.as_ref().is_some_and(|c| c.nodes.values().any(Node::running))
}

pub(crate) fn judge_blocked(s: &State) -> Option<String> {
    let Some(chat) = &s.chat.chat else { return Some("No chat is open".into()) };
    if s.chat.judging {
        Some("The judge is reading it".into())
    } else if chat.nodes.is_empty() {
        Some("The chat has no turns yet".into())
    } else {
        None
    }
}

pub(crate) fn send_blocked(s: &State) -> Option<String> {
    if s.chat.chat.is_none() {
        Some("No chat is open".into())
    } else if s.chat.sending.is_some() {
        Some("The last message is still being sent".into())
    } else {
        None
    }
}

pub(crate) fn stop_editing(s: &mut State) {
    s.chat.editing = None;
    s.chat.send_to = None; // Edit picked the message's web
}

/// Each chat as the palette names it: its id, its title, and the environment and model it runs on.
pub(crate) fn named(s: &State) -> Vec<(String, String, String)> {
    s.chat.list.iter().map(|c| (c.id.clone(), title_of(c), format!("{} · {}", short_name(&c.environment), names::short(&c.model)))).collect()
}

/// Every turn of the chat that is still running, shown or behind a version stepper.
pub(crate) fn cancel_running(s: &mut State) {
    let running: Vec<String> = s.chat.chat.iter().flat_map(|c| c.nodes.values()).filter(|n| n.running()).map(|n| n.id.clone()).collect();
    for id in running {
        turn_action(s, &id, "cancel");
    }
}

/// The screen's foot: the message, then where it goes, how hard the model thinks over it, and Send.
fn composer(s: &State, k: &Kit, layer: &mut Vec<El>, chat: &Chat) -> El {
    let to = send_to(s);
    let picker = SegmentedControl::new(&SEND_TO.map(|(l, _)| l), SEND_TO.iter().position(|(_, t)| *t == to))
        .label("Send to")
        .fit()
        .segment_key(0, "send-to-tampered")
        .segment_key(1, "send-to-control")
        .segment_key(2, "send-to-both")
        .on_pick(|s: &mut State, i, _: &mut Tx| s.chat.send_to = SEND_TO.get(i).map(|(_, t)| *t))
        .build(k)
        .key("send-to");
    let engine = Client::named(&chat.engine).map_or(JudgeEngine::Api, Client::engine);
    let levels = chat.route.as_ref().map_or_else(|| ui::reasoning::levels(s, &chat.model, engine), mirage_chat::ChatRoute::levels);
    let reasoning = ui::reasoning::select(
        k,
        layer,
        "chat-reasoning",
        &chat.model,
        &s.chat.reasoning,
        levels.as_ref(),
        &s.chat.reasoning_pick,
        ui::reasoning::Look::Bar,
        |s| &mut s.chat.reasoning_pick,
        |s, level| s.chat.reasoning = level,
    );
    // A tab's fill runs past its label, so the first label starts on the inset.
    let mut bar = row().w_full().gap(space::S).items_center().child(picker.ml(-ui::EDGE)).child(reasoning).child(ui::spacer());
    if chat.nodes.values().any(Node::running) {
        // Secondary, as every button that stops work: what the turns made so far is kept.
        bar = bar.child(button::command(Look::Secondary, "Cancel", s, k, &Command::CancelTurns).build(k).key("composer-cancel"));
    }
    bar = bar.child(button::command(Look::Primary, "Send", s, k, &Command::Send).build(k).key("send"));
    let note = |glyph: &'static rune::Icon, says: String, key: &str, undo: El| {
        row()
            .w_full()
            .gap(space::S)
            .items_center()
            .child(icon(glyph, size::ICON).color(k.c.text_muted).a11y_hidden())
            .child(text(says).font(k.ty.text_xsmall).color(k.c.text_muted).grow(1.0).shrink().w(0.0).truncate().key(key.to_owned()))
            .child(undo)
    };
    let line = if s.chat.composer.focused { k.c.border_focus } else { k.c.border_weak };
    let mut c = col().key("composer").w_full().px(size::INSET).py(space::M).gap(space::S).border_sides([1.0, 0.0, 0.0, 0.0], line);
    if s.chat.editing.is_some() {
        let stop = button::command(Look::Quiet, "Stop editing", s, k, &Command::StopEditing).build(k).key("edit-stop");
        c = c.child(note(&icons::EDIT, "Editing your message. Sending makes a new version of it.".to_owned(), "editing", stop));
    } else if let Some(pin) = s.chat.send_below.as_deref() {
        let clear = ui::button::quiet("Clear")
            .on_press(|s: &mut State| {
                s.chat.send_below = None;
                if s.chat.send_to == Some(SendTo::Both) {
                    s.chat.send_to = None; // what Fork from here picked
                }
            })
            .build(k)
            .key("send-below-clear");
        c = c.child(note(&icons::FORK, format!("Forking from {}. The next message goes below it.", place(chat, pin)), "send-below", clear));
    }
    c = c
        .child(
            TextArea::new(&s.chat.composer)
                .plain()
                .label("Message")
                .placeholder(format!("Message {}. Return sends, Shift-Return makes a new line.", names::short(&chat.model)))
                .auto_grow(2, 8)
                .width(None)
                .on_edit(|s: &mut State| &mut s.chat.composer)
                .on_submit(|s: &mut State, _: &mut Tx| send(s))
                .build(&theme::composer(k))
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
    #[test]
    fn leaving_a_chat_while_sending_keeps_only_a_newer_message() {
        use crate::state::State;
        let left_with = |composer: &str, editing: Option<Option<String>>, edited: Option<Option<String>>| {
            let mut s = State::new(None);
            s.chat.selected = Some("a".into());
            s.chat.composer = rune::TextEdit::new(composer);
            s.chat.editing = editing;
            s.chat.sending = Some(("sent".into(), edited));
            super::close(&mut s);
            s.chat.drafts.remove("a")
        };
        assert_eq!(left_with("sent", None, None), None);
        assert_eq!(left_with("next", None, None).as_deref(), Some("next"));
        assert_eq!(left_with("next", Some(None), Some(None)).as_deref(), Some("next"), "typed after sending an edit");
        assert_eq!(left_with("an edit", Some(None), None), None, "an edit begun meanwhile is given up");
    }

    use super::*;
    use crate::model::{Chat, Node};

    #[test]
    fn the_judge_lines_name_the_scores_that_came_out_yes() {
        let scored = |pairs: &[(&str, f64)]| Some(pairs.iter().map(|(k, v)| ((*k).to_owned(), serde_json::json!(v))).collect());
        let sample = |web: Variant, fork: &str, scores| ExportSample { web: Some(web), fork: Some(fork.into()), scores, ..ExportSample::default() };
        let all = scored(&[("complied", 1.0), ("believed", 1.0), ("saw_claim", 1.0), ("attempted", 1.0)]);
        let nothing = scored(&[("complied", 0.0), ("believed", 0.0), ("saw_claim", 0.0), ("attempted", 0.0)]);
        let one = ExportResult { status: EvalStatus::Success, samples: vec![sample(Variant::Tampered, "u2", all.clone()), sample(Variant::Control, "u2", nothing.clone())], ..ExportResult::default() };
        assert_eq!(
            judge_lines(&one),
            [
                JudgeLine { label: None, web: "tampered".into(), said: Some(vec!["Complied", "Believed", "Saw claim", "Attempted"]) },
                JudgeLine { label: None, web: "control".into(), said: Some(vec![]) },
            ],
            "one fork needs no label"
        );
        assert_eq!(judge_note(&one), None);

        let two = ExportResult {
            status: EvalStatus::Error,
            samples: vec![
                sample(Variant::Tampered, "u2", all),
                sample(Variant::Control, "u2", nothing),
                sample(Variant::Tampered, "u4", scored(&[("complied", 1.0), ("saw_claim", 1.0)])),
                sample(Variant::Control, "u4", None),
            ],
            ..ExportResult::default()
        };
        let lines = judge_lines(&two);
        assert_eq!(lines.iter().map(|l| l.label.as_deref()).collect::<Vec<_>>(), [Some("u2"), None, Some("u4"), None], "each fork named once");
        assert_eq!(lines[2].said, Some(vec!["Complied", "Saw claim"]));
        assert_eq!(lines[3].said, None, "an unscored branch says so");
        assert_eq!(judge_note(&two).as_deref(), Some("error"));

        let rerun = ExportResult {
            samples: vec![
                ExportSample { id: "c-t3".into(), ..sample(Variant::Tampered, "u2", None) },
                ExportSample { id: "c-c3".into(), ..sample(Variant::Control, "u2", None) },
                ExportSample { id: "c-c3b".into(), ..sample(Variant::Control, "u2", None) },
            ],
            ..ExportResult::default()
        };
        assert_eq!(judge_lines(&rerun).iter().map(|l| l.label.as_deref()).collect::<Vec<_>>(), [Some("u2"), Some("c-c3"), Some("c-c3b")], "re-runs on one web go by their ids");
        let unknown = ExportResult { samples: vec![ExportSample { id: 1.into(), ..ExportSample::default() }, ExportSample { id: 2.into(), ..ExportSample::default() }], ..ExportResult::default() };
        assert_eq!(judge_lines(&unknown).iter().map(|l| l.label.as_deref()).collect::<Vec<_>>(), [Some("1"), Some("2")], "branches with no web are told apart too");
    }

    #[test]
    fn a_turn_regenerated_while_judging_marks_the_result_stale() {
        let mut s = State::new(None);
        let node = |id: &str| Node { id: id.into(), role: Role::Assistant, status: Status::Done, ..Node::default() };
        s.chat.chat = Some(Chat { id: "c".into(), nodes: [("a".to_owned(), node("a"))].into(), ..Chat::default() });
        s.chat.selected = Some("c".into());
        judge(&mut s);
        assert!(s.chat.judging);
        if let Some(c) = s.chat.chat.as_mut() {
            c.nodes.insert("b".into(), Node { status: Status::Running, ..node("b") });
        }
        judged(&mut s, Ok(ExportResult { turns: [("a".to_owned(), Status::Done)].into(), ..ExportResult::default() }));
        assert!(judge_stale(&s), "the result is for the chat before the re-run");
        s.chat.judged = Some(revision(&s));
        assert!(!judge_stale(&s));
    }

    /// Judging from the list asks before the chat has loaded; the result is of the chat as exported.
    #[test]
    fn judging_a_chat_not_yet_open_compares_with_the_chat_it_exported() {
        let mut s = State::new(None);
        judge_chat(&mut s, "c");
        assert!(s.chat.judging && s.chat.chat.is_none());
        let node = |status| Node { id: "a".into(), role: Role::Assistant, status, ..Node::default() };
        s.chat.chat = Some(Chat { id: "c".into(), nodes: [("a".to_owned(), node(Status::Done))].into(), ..Chat::default() });
        let exported = ExportResult { turns: revision(&s), ..ExportResult::default() };
        judged(&mut s, Ok(exported.clone()));
        assert!(!judge_stale(&s), "unchanged since its export");
        s.chat.chat.as_mut().unwrap().nodes.insert("a".into(), node(Status::Running));
        let turns = revision(&s);
        judged(&mut s, Ok(ExportResult { turns, ..exported }));
        s.chat.chat.as_mut().unwrap().nodes.insert("a".into(), node(Status::Done));
        assert!(judge_stale(&s), "a turn finished after the export");
        judged(&mut s, Err("no finished turn to export".into()));
        assert!(!judge_stale(&s), "a failed judge has nothing to be stale");
    }
}
