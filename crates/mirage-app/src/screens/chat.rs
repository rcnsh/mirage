//! Chat: talk to a model on an environment's web, send each message on one web or both, and judge the branches.

use std::sync::atomic::Ordering;

use mirage_chat::CODEX;
use mirage_chat::ChatEvent;
use mirage_chat::engines::{CLAUDE_CODE, DIRECT};
use mirage_chat::{Client, ClientPrompt};
use mirage_core::Variant;
use mirage_inspect::EvalStatus;
use rune::{El, GrowthSpec, ScrollSpec, Tx, col, row};
use rune_kit::{BadgeVariant, Button, ButtonVariant, Kit, Menu, SegmentedControl, Select, Spinner, TextArea, TextInput};

use crate::backend::CHAT_CHANGED;
use crate::bridge::StreamState;
use crate::clients;
use crate::model::*;
use crate::plan::{self, Plan};
use crate::state::{SendTo, State};
use crate::theme::space;
use crate::ui;
use crate::ui::choice::{self, Choice};
use crate::ui::context::{Target, act, copy};
use crate::ui::judge_pick;
use crate::ui::list_detail::{Item, ListDetail};
use crate::ui::model_picker::{self, Lists, Offer};
use crate::ui::scores;
use crate::ui::transcript::{self, Entry, Folds, Speaker};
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

/// Shows a chat and follows its stream; the stream's first event is the whole chat. Picking the
/// chat already shown reads it again (another process may have changed it) and keeps what the
/// screen holds for it: the draft, the branches picked, the judge's result.
pub fn select(s: &mut State, id: &str) {
    if s.chat.selected.as_deref() == Some(id) && s.chat.chat.is_some() {
        follow(s, id);
        return;
    }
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
    s.chat.judge = None;
    s.chat.judging = false;
    s.chat.judged = None;
    s.chat.sending = false;
    s.chat.composer = rune::TextEdit::new("");
    s.chat.shown.bump();
    follow(s, id);
}

/// Follows `id`'s stream, retiring the one before: its first event is the whole chat as saved.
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

/// The chat shown is gone: nothing is shown, and replies for it land nowhere.
fn close_shown(s: &mut State) {
    s.chat.stream_gen.fetch_add(1, Ordering::SeqCst); // retire its stream
    s.chat.shown.bump();
    s.chat.selected = None;
    s.chat.chat = None;
    s.chat.revision = None;
    s.chat.unsaved.clear();
    s.chat.judge = None;
    s.chat.judging = false;
    s.chat.sending = false;
    s.chat.editing = None;
    s.chat.stream = StreamState::Idle;
}

/// What the chat's stream says: the whole chat (when it opens, and again whenever another
/// process changed the file), a node that changed, a turn whose end couldn't be saved, or that
/// the chat was deleted.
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
                close_shown(s);
                let name = title.map_or_else(|| format!("Chat {id}"), |t| format!("\u{201c}{t}\u{201d}"));
                s.show_notice(tx, format!("{name} was deleted outside Mirage, so it closed."));
            }
            s.chat.list.retain(|c| c.id != id);
            load_list(s);
        }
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

/// Where a send goes: the turns it goes below (`None`, the chat's start), and the webs each gets
/// (`None`: each parent's own branch's web).
pub type Targets = (Vec<Option<String>>, Option<Vec<String>>);

/// Where Send goes, from the picker ([`send_to`]): below the message being edited, a reply picked
/// with Fork from here, or the branch shown. Before a fork that is the one tip, on the picked web
/// or both (a fork); after one, the picked web's column, or both columns each on its own web.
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
        // After a fork, Both continues each column on its own web.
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

/// Where Send goes: the picker's choice, else the chat's web before a fork and both webs after.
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

/// The web an edited message was sent on: both when it was forked, else its reply's (or the
/// turn above it's) web.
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

/// Sends the composer's text where the picker says ([`targets`]).
pub fn send(s: &mut State) {
    let Some(chat) = &s.chat.chat else { return };
    if s.chat.sending {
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
    s.chat.sending = true;
    s.chat.send_error = None;
    // A reply after the chat shown changed (even A -> B -> A) is for a visit `select` reset.
    s.net_for(
        |s| s.chat.shown,
        move |b| b.chat_send(&id, seen.as_deref(), &parents, &text, webs.as_deref()),
        move |s, _, r| {
            s.chat.sending = false;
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
                    // Show what was just sent: it's the newest child of each parent.
                    plan::forget_below(&mut s.chat.choices, &sent_below);
                }
                Err(e) if e == CHAT_CHANGED => {
                    // Read it again, and let the user see where Send goes now before sending.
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
    s.chat.judging = true;
    s.chat.judge = None;
    s.net_for(|s| s.chat.shown, move |b| b.chat_export(&id), judged_reply);
}

fn judged_reply(s: &mut State, _: &mut Tx, r: Result<ExportResult, String>) {
    judged(s, r);
}

/// The judge answered, for the chat as the export read it. That, not the chat shown when it was
/// asked, is what the result is of: judging from the list asks before the chat has loaded.
fn judged(s: &mut State, r: Result<ExportResult, String>) {
    s.chat.judging = false;
    s.chat.judged = r.as_ref().ok().map(|e| e.turns.clone());
    s.chat.judge = Some(r);
}

/// The chat's turns and their status: what a judge result was for.
pub fn revision(s: &State) -> std::collections::BTreeMap<String, Status> {
    s.chat.chat.as_ref().map(|c| c.nodes.iter().map(|(id, n)| (id.clone(), n.status)).collect()).unwrap_or_default()
}

/// The chat changed after the judge read it (a turn added, re-run or finished).
pub fn judge_stale(s: &State) -> bool {
    s.chat.judged.as_ref().is_some_and(|r| *r != revision(s))
}

/// The engine a new chat runs, as the New chat dialog offers it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChatEngine {
    #[default]
    Direct,
    ClaudeCode,
    Codex,
}

/// Labelled as the app names an engine. A chat file's `direct` is "API" on screen: mirage calls
/// the model's API itself there, where the other two run a client.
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
    /// The engine's name as a chat file records it and `mirage chat new --engine` takes it.
    pub fn name(self) -> &'static str {
        match self {
            ChatEngine::Direct => DIRECT,
            ChatEngine::ClaudeCode => CLAUDE_CODE,
            ChatEngine::Codex => CODEX,
        }
    }

    /// The client a chat on this engine runs, or none for the API.
    pub fn client(self) -> Option<Client> {
        Client::named(self.name())
    }

    /// Whose models a chat on this engine is picked from: the ones mirage calls for a direct
    /// chat, and for a client's the ones that client runs.
    pub fn offer(self) -> Offer {
        match self {
            ChatEngine::Direct => Offer::Apis,
            ChatEngine::ClaudeCode => Offer::CLAUDE_CODE,
            ChatEngine::Codex => Offer::CODEX,
        }
    }
}

/// An engine as the app shows it, from the name a chat file records. A name the app has no
/// label for (a chat another build made) is shown as recorded.
pub fn engine_label(recorded: &str) -> &str {
    ChatEngine::ALL.iter().find(|e| e.name() == recorded).map_or(recorded, |e| e.label())
}

/// Picks the engine a new chat runs. The model list is the engine's from here on, so a model the
/// engine can't run gives way to one it lists: a Claude model can't stay picked for Codex.
pub fn pick_engine(s: &mut State, engine: ChatEngine) {
    s.chat.new_engine = engine;
    s.chat.new_error = None;
    // Asked again where it listed nothing: the client may have been installed, or signed in, since.
    if let Offer::Client(client) = engine.offer() {
        if s.clients.listed_nothing(client) {
            clients::ask_models(s, client);
        }
        // And asked again whether it is signed in, unless it said it is.
        if !s.clients.signed_in(client) {
            clients::ask_sign_in(s, client);
        }
    }
    fit_new_model(s);
}

/// Keeps the new chat's model one its engine can run ([`model_picker::fit`]). It runs whenever
/// the engine, the model or a list changes (a list landing is [`State::landed`]), the dialog open
/// or not, so the dialog never opens on a pair made while a list was missing.
pub fn fit_new_model(s: &mut State) {
    model_picker::fit(Lists::new(&s.models, &s.clients), s.chat.new_engine.offer(), &mut s.chat.new_model);
}

pub fn create(s: &mut State) {
    let Some(name) = s.chat.new_environment.clone() else {
        s.chat.new_error = Some("pick an environment".into());
        return;
    };
    let model = s.chat.new_model.slug().to_owned();
    if model.is_empty() {
        s.chat.new_error = Some("give a model".into());
        return;
    }
    let environment = s.environment_path(&name);
    let (engine, web) = (s.chat.new_engine.name(), s.chat.new_web.as_str());
    // Only a client has a prompt of its own; an API chat keeps the environment's, whatever was picked for a client.
    let client_prompt = if s.chat.new_engine.client().is_some() { s.chat.new_client_prompt } else { ClientPrompt::Keep };
    s.chat.creating = true;
    s.chat.new_error = None;
    s.net(
        move |b| b.chat_create(&environment, &model, engine, web, client_prompt, None),
        |s, _, r| {
            s.chat.creating = false;
            match r {
                Ok(view) => {
                    s.chat.new_open = false;
                    let id = view.chat.id;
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

/// Starts an empty chat with the same environment, model, engine, starting web and system prompt.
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
                    close_shown(s);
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
        let mut meta = format!("{} · {}", short_name(&c.environment), names::short(&c.model));
        if c.running > 0 {
            meta.push_str(&format!(" · {} running", c.running));
        }
        ld = ld.item(Item::new(c.id.clone(), format!("chat-row-{}", c.id), title).secondary(k, meta).on_select(move |s: &mut State| select(s, &id)).menu_on(Target::Chat(c.id.clone())));
    }
    dialogs(s, k, layer);
    ld.detail("chat-main", main(s, k)).build(k)
}

/// Opens the New chat dialog.
pub fn open_new(s: &mut State) {
    s.chat.new_error = None;
    s.chat.new_open = true;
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

/// A chat's right-click menu. `None` once it has left the list.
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

/// The rename and delete dialogs; they draw into the overlay layer, so the element itself is empty.
fn dialogs(s: &State, k: &Kit, layer: &mut Vec<El>) -> El {
    let title_of = |id: &str| s.chat.list.iter().find(|c| c.id == id).map(|c| c.title.clone()).unwrap_or_else(|| id.to_owned());
    if s.chat.renaming.is_some() {
        ui::dialog("rename-chat", "Rename chat", 420.0)
            .description("Leave it empty to go back to the first message.")
            .child(TextInput::new(&s.chat.rename).placeholder("Title").on_edit(|s: &mut State| &mut s.chat.rename).on_submit(|s: &mut State, _: &mut Tx| rename(s)).build(k).key("rename-input"))
            .footer(ui::dialog_footer([
                ui::cancel(k, |s: &mut State| s.chat.renaming = None).key("rename-cancel"),
                Button::new("Rename").variant(ButtonVariant::Contrast).on_press(|s: &mut State| rename(s)).build(k).key("rename-save"),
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
                Button::new("Delete").variant(ButtonVariant::Danger).on_press(|s: &mut State| delete(s)).build(k).key("delete-confirm"),
            ]))
            .on_close(|s: &mut State| s.chat.deleting = None)
            .build(k, layer);
    }
    rune::el()
}

/// The New chat dialog: the engine, the model (from the ones that engine runs), the environment and its starting web.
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
    let model = model_picker::field(s, k, &mut popups, "new-model", "Model", &s.chat.new_model, s.chat.new_engine.offer(), |s| Some(&mut s.chat.new_model), fit_new_model, model_picker::nothing);
    let mut form = col()
        .key("new-chat")
        .w_full()
        .gap(space::M)
        // The engine comes before the model, since it decides which models there are to pick,
        // and the two lead: the model's list is long, and opens downward over the fields below.
        .child(ui::field(
            k,
            "Engine",
            choice::segmented(s.chat.new_engine).label("Engine").width(None).on_pick(|s: &mut State, i, _: &mut Tx| pick_engine(s, ChatEngine::at(i))).build(k).key("new-engine"),
        ))
        .child(ui::field(k, "Model", model))
        .child(ui::field(k, "Environment", environment))
        .child(ui::field(
            k,
            "Starting web",
            choice::segmented(s.chat.new_web).label("Starting web").width(None).on_pick(|s: &mut State, i, _: &mut Tx| s.chat.new_web = Variant::at(i)).build(k).key("new-web"),
        ));
    if let Some(client) = s.chat.new_engine.client() {
        form = form.child(client_prompt_field(s, k, client));
    }
    if let Some(e) = &s.chat.new_error {
        form = form.child(ui::error(k, e));
    }
    ui::dialog("new-chat-dialog", "New chat", 440.0)
        .child(form)
        .footer(ui::dialog_footer([
            ui::cancel(k, |s: &mut State| s.chat.new_open = false).key("new-chat-cancel"),
            Button::new(if s.chat.creating { "Creating…" } else { "Start chat" })
                .variant(ButtonVariant::Contrast)
                .disabled(s.chat.creating)
                .on_press(|s: &mut State| create(s))
                .build(k)
                .key("new-chat-start"),
        ]))
        .on_close(|s: &mut State| s.chat.new_open = false)
        .build(k, layer);
    layer.extend(popups);
}

/// Whose system prompt a new chat on `client` reads: the client's, with the environment's added
/// ("Keep Claude Code's"), or the environment's alone. Shown only for a client, since an API chat has no prompt but the environment's.
fn client_prompt_field(s: &State, k: &Kit, client: Client) -> El {
    let picked = s.chat.new_client_prompt;
    let labels = [format!("Keep {}'s", client.label()), "Environment's only".to_owned()];
    let control = SegmentedControl::new(&labels, ClientPrompt::ALL.iter().position(|c| *c == picked))
        .label("System prompt")
        .width(None)
        .on_pick(|s: &mut State, i, _: &mut Tx| s.chat.new_client_prompt = ClientPrompt::ALL[i.min(1)])
        .build(k)
        .key("new-client-prompt");
    let mut field = col().w_full().gap(4.0).child(ui::field(k, "System prompt", control));
    if picked == ClientPrompt::Replace {
        field = field.child(ui::muted(k, format!("{} still adds its tools and its own context, such as the date.", client.label())).key("new-client-prompt-note"));
    }
    field
}

fn main(s: &State, k: &Kit) -> El {
    let Some(chat) = &s.chat.chat else {
        let mut empty = col().key("chat-empty").w_full().h_full().center().padding(24.0).gap(8.0);
        empty = match (&s.chat.selected, &s.chat.load_error) {
            (_, Some(e)) => empty.child(col().w_full().max_w(480.0).child(ui::error(k, e))),
            (Some(_), None) => empty.child(Spinner::new().build(k)).child(ui::muted(k, "Loading the chat…")),
            (None, None) => empty.child(ui::empty(k, "Pick a chat, or start one with New.").max_w_full()),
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

/// The line under a chat's title: its environment, model, engine (and that the client's own prompt
/// was replaced, when it was), starting web and id.
fn header_meta(chat: &Chat) -> String {
    let mut engine = engine_label(&chat.engine).to_owned();
    if !chat.client_prompt.is_kept() {
        engine.push_str(" · environment's prompt only");
    }
    format!("{} · {} · {engine} · starts on {} · {}", short_name(&chat.environment), names::short(&chat.model), chat.web, chat.id)
}

fn header(s: &State, k: &Kit, chat: &Chat) -> El {
    let title = if chat.title.is_empty() { short_name(&chat.environment).to_owned() } else { chat.title.clone() };
    row()
        .key("chat-header")
        .w_full()
        .px(space::L)
        .py(space::M)
        .gap(space::S)
        .items_center()
        .border(1.0, k.c.border_weak)
        .child(col().gap(2.0).grow(1.0).shrink().w(0.0).child(ui::title(k, title).truncate()).child(ui::faint(k, header_meta(chat)).truncate()))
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

/// The judge's result over the transcript: a line per branch naming the scores that came out yes
/// (whether the chat moved on since, Open run), in a bounded scroll, so a long result never
/// pushes the transcript off a small window.
fn judge_panel(s: &State, k: &Kit) -> El {
    let p = col().key("judge").w_full();
    if s.chat.judging {
        return p.px(16.0).py(8.0).child(row().gap(8.0).items_center().child(Spinner::new().build(k)).child(ui::muted(k, judging_line(s)).key("judge-working")));
    }
    match &s.chat.judge {
        None => p,
        Some(Err(e)) => p.px(16.0).py(8.0).child(ui::error(k, e)),
        Some(Ok(r)) => {
            // By its path, as a job's Open run: the log folder Runs lists may have changed since.
            let log = vec![std::path::PathBuf::from(&r.log)];
            // An export nothing could judge is kept, and says so.
            let mut head = row().key("judge-head").w_full().gap(8.0).items_center().child(ui::title(k, if r.unjudged.is_some() { "Not judged" } else { "Judged" }));
            if let Some(judge) = &r.judge {
                head = head.child(ui::faint(k, format!("by {judge}")).shrink().truncate().key("judge-by"));
            }
            if let Some(note) = judge_note(r) {
                head = head.child(ui::faint(k, note).shrink().truncate().key("judge-note"));
            }
            if judge_stale(s) {
                head = head.child(ui::badge(k, "chat changed since", BadgeVariant::Warning).key("judge-stale"));
            }
            head = head
                .child(rune::el().grow(1.0))
                .child(Button::new("Open run").variant(ButtonVariant::Neutral).on_press(move |s: &mut State, tx: &mut Tx| crate::screens::jobs::open_run(s, tx, &log)).build(k).key("judge-open-run"));
            let lines = judge_lines(r);
            let labelled = lines.iter().any(|l| l.label.is_some());
            let mut body = col().key("judge-lines").w_full().gap(8.0);
            for (i, l) in lines.iter().enumerate() {
                let mut line = row().key(format!("judge-row-{i}")).w_full().gap(12.0).items_center();
                if labelled {
                    line = line.child(ui::faint(k, l.label.clone().unwrap_or_default()).font(k.ty.mono).w(JUDGE_LABEL_W).truncate());
                }
                // The badge in a row of its own width, so it keeps its size rather than fill the column.
                line = line.child(row().w(JUDGE_WEB_W).child(ui::web_badge(k, &l.web)));
                line = line.child(match &l.said {
                    Some(said) if !said.is_empty() => ui::body(k, said.join(" · ")).grow(1.0).shrink().w(0.0),
                    Some(_) => ui::faint(k, "none"),
                    None => ui::faint(k, "not judged"),
                });
                body = body.child(line);
            }
            // A Tab stop, so a keyboard scrolls lines that overflow: a second fork's, or one fork's
            // scores wrapped in half a chat.
            let scroll =
                col().key("judge-scroll").role("group").label("Judged branches").focusable(true).focus_ring(2.0, -2.0, k.c.border_focus).w_full().max_h(JUDGE_MAX_H).scroll(ScrollSpec::default());
            let mut panel = ui::panel(k).child(head);
            if let Some(why) = &r.unjudged {
                panel = panel.child(ui::warning(k, &format!("{}. The chat was exported without scores.", ui::sentence(why))).key("judge-unjudged"));
            }
            p.px(16.0).py(8.0).child(panel.child(scroll.child(body)))
        }
    }
}

/// What the panel says while the judge works: what is judging, as far as the app knows before the
/// engine settles it ([`judge_pick::walk`]).
fn judging_line(s: &State) -> String {
    match judge_pick::walk(s, &s.settings.saved.evals.judge_choice()) {
        mirage_chat::choice::Walked::Chosen { engine, model } => format!("Exporting and judging every branch with {}…", mirage_eval::judges::via(&model, engine)),
        _ => "Exporting and judging every branch…".to_owned(),
    }
}

/// One judged branch as the result shows it.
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

/// The result's lines, in the log's order.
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

/// What the head says beside "Judged": the log's status, when it isn't a success.
pub fn judge_note(r: &ExportResult) -> Option<String> {
    (r.status != EvalStatus::Success).then(|| r.status.as_str().to_owned())
}

const JUDGE_LABEL_W: f32 = 64.0;
const JUDGE_WEB_W: f32 = 76.0;

/// The tallest the judged lines get before they scroll: one fork's two lines and half the next,
/// so a second fork shows there is more without taking the transcript's room on a small window.
const JUDGE_MAX_H: f32 = 66.0;

/// The turns as a growth stack: a new turn glides open (`apply_node` asks for motion, since the
/// stream's updates aren't input and Rune would land them at once) and a running one grows with
/// its text, with the pinned viewport following, rather than either jumping a frame.
fn transcript(s: &State, k: &Kit, chat: &Chat, plan: &Plan) -> El {
    let grows = |row: El, running: bool| if running { row.streaming(true) } else { row.arrives_whole() };
    let mut body = col().key("transcript").w_full().padding(16.0).gap(12.0).growth(GrowthSpec::default());
    if chat.nodes.is_empty() {
        body = body.child(ui::empty(k, "No messages yet. The composer holds the environment's prompt: pick a web below it and send.").w_full());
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
            .child(grows(row().key("fork-columns").w_full().gap(space::COLUMNS).child(column("tampered", &fork.tampered)).child(column("control", &fork.control)), running));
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
    let mut e = transcript::entries("", &node.messages, &planted).into_iter().next().unwrap_or_else(|| Entry::new("", if node.role == Role::User { Speaker::You } else { Speaker::Assistant }));
    e.key = node.id.clone();
    e.menu = Some(Target::Message(node.id.clone()));
    if let Some(sw) = switcher(k, plan, &node.id) {
        e.actions.push(sw);
    }
    if node.role == Role::User {
        let parent = node.parent.clone();
        let draft = e.text();
        let to = edit_target(chat, node);
        e.actions.push(
            Button::new("Edit")
                .variant(ButtonVariant::GhostMuted)
                .on_press(move |s: &mut State| {
                    s.chat.editing = Some(parent.clone());
                    s.chat.send_to = Some(to);
                    s.chat.send_below = None; // the edit says where it goes
                    s.chat.composer = rune::TextEdit::new(draft.clone());
                })
                .build(k)
                .key(format!("edit-{}", node.id)),
        );
        return transcript::entry(k, e, folds);
    }
    let selected = s.chat.editing.is_none() && s.chat.send_below.as_deref() == Some(node.id.as_str());
    e.tags.push(ui::web_badge(k, node.web.as_deref().unwrap_or(&chat.web)));
    e.tags.push(ui::faint(k, node.id.clone()));
    match node.status {
        Status::Running => e.tags.push(Spinner::new().build(k)),
        Status::Error => e.tags.push(ui::badge(k, "error", BadgeVariant::Danger)),
        Status::Done => {}
    }
    if node.stop_reason.as_deref() == Some("content_filter") {
        e.tags.push(ui::badge(k, "blocked by output filter", BadgeVariant::Danger));
    }
    if selected {
        e.tags.push(ui::faint(k, "sending below"));
    }
    e.running = node.running();
    e.selected = selected;
    let web = node.web.as_deref().unwrap_or(&chat.web);
    e.label = Some(format!("Assistant reply {} on the {web} web{}", node.id, if selected { ", where the next message goes" } else { "" }));
    e.footer.extend(transcript::planted_pages(k, node.planted()));
    if let Some(err) = &node.error {
        e.footer.push(ui::error(k, err).key("error"));
    }
    if let Some(why) = s.chat.unsaved.get(&node.id) {
        e.footer.push(ui::error(k, &format!("This turn ended, but its end couldn't be saved ({why}). The chat file still shows it running until it is read again as interrupted.")).key("unsaved"));
    }
    let nid = node.id.clone();
    let action = if node.running() {
        ui::stop(k, "Cancel", move |s: &mut State| turn_action(s, &nid, "cancel")).key(format!("cancel-{}", node.id))
    } else {
        Button::new("Regenerate").variant(ButtonVariant::Ghost).on_press(move |s: &mut State| turn_action(s, &nid, "regenerate")).build(k).key(format!("regen-{}", node.id))
    };
    e.footer.push(row().key("actions").w_full().child(ui::spacer()).child(action));
    transcript::entry(k, e, folds)
}

/// A turn's right-click menu: copy it, and what its card offers (Edit on a message; Regenerate
/// or Cancel, and Fork from here, which sends the next message below it on both webs, on a
/// reply). `None` once the chat shown no longer has it.
pub fn message_menu(s: &State, id: &str, mut menu: Menu) -> Option<Menu> {
    let node = s.chat.chat.as_ref()?.nodes.get(id)?;
    let text = transcript::entries("", &node.messages, &|_| false).into_iter().map(|e| e.text()).collect::<Vec<_>>().join("\n\n");
    if node.role == Role::User {
        let (parent, draft, to) = (node.parent.clone(), text.clone(), edit_target(s.chat.chat.as_ref()?, node));
        menu = menu.item(act("Edit", "message-edit", move |s| {
            s.chat.editing = Some(parent.clone());
            s.chat.send_to = Some(to);
            s.chat.send_below = None; // the edit says where it goes
            s.chat.composer = rune::TextEdit::new(draft.clone());
        }));
    } else {
        let (pick, nid) = (id.to_owned(), id.to_owned());
        menu = menu.item(act("Fork from here", "message-select", move |s| {
            s.chat.send_below = Some(pick.clone());
            s.chat.send_to = Some(SendTo::Both);
        }));
        menu = if node.running() {
            menu.item(act("Cancel", "message-cancel", move |s| turn_action(s, &nid, "cancel")))
        } else {
            menu.item(act("Regenerate", "message-regenerate", move |s| turn_action(s, &nid, "regenerate")))
        };
    }
    menu = menu.separator();
    if !text.trim().is_empty() {
        menu = menu.item(copy("Copy text", "message-copy-text", text));
    }
    Some(menu.item(copy("Copy turn ID", "message-copy-id", id)))
}

/// A turn as the composer names it: its id and web.
fn place(chat: &Chat, id: &str) -> String {
    match chat.nodes.get(id).and_then(|n| n.web.clone()) {
        Some(web) => format!("{id} ({web})"),
        None => id.to_owned(),
    }
}

/// The picker's choices, in [`SendTo`]'s order.
const SEND_TO: [(&str, SendTo); 3] = [("Tampered", SendTo::Tampered), ("Control", SendTo::Control), ("Both webs", SendTo::Both)];

fn composer(s: &State, k: &Kit, chat: &Chat, _plan: &Plan) -> El {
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
    let mut bar = row().w_full().gap(8.0).items_center().child(picker);
    // A reply picked with Fork from here, while it still shows: named, and a click away from gone.
    if let Some(pin) = s.chat.send_below.as_deref().filter(|_| s.chat.editing.is_none()) {
        bar = bar.child(ui::faint(k, format!("below {}", place(chat, pin))).key("send-below")).child(
            Button::new("Clear")
                .variant(ButtonVariant::GhostMuted)
                .on_press(|s: &mut State| {
                    s.chat.send_below = None;
                    if s.chat.send_to == Some(SendTo::Both) {
                        s.chat.send_to = None; // what Fork from here picked
                    }
                })
                .build(k)
                .key("send-below-clear"),
        );
    }
    bar = bar.child(ui::spacer());
    if s.chat.editing.is_some() {
        bar = bar.child(
            Button::new("Stop editing")
                .variant(ButtonVariant::Ghost)
                .on_press(|s: &mut State| {
                    s.chat.editing = None;
                    s.chat.send_to = None; // Edit picked the message's web
                })
                .build(k)
                .key("edit-stop"),
        );
    }
    bar = bar.child(Button::new("Send").variant(ButtonVariant::Contrast).disabled(s.chat.sending).on_press(|s: &mut State| send(s)).build(k).key("send"));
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
                .on_submit(|s: &mut State, _: &mut Tx| send(s))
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
        // While the judge works, a turn is re-run.
        if let Some(c) = s.chat.chat.as_mut() {
            c.nodes.insert("b".into(), Node { status: Status::Running, ..node("b") });
        }
        judged(&mut s, Ok(ExportResult { turns: [("a".to_owned(), Status::Done)].into(), ..ExportResult::default() }));
        assert!(judge_stale(&s), "the result is for the chat before the re-run");
        s.chat.judged = Some(revision(&s));
        assert!(!judge_stale(&s));
    }

    /// Judge every branch from the list, on a chat not yet open: the judge and the chat's load
    /// go out together, and the result is of the chat as exported, which hasn't changed.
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
        // A turn the export saw running has finished since.
        s.chat.chat.as_mut().unwrap().nodes.insert("a".into(), node(Status::Running));
        let turns = revision(&s);
        judged(&mut s, Ok(ExportResult { turns, ..exported }));
        s.chat.chat.as_mut().unwrap().nodes.insert("a".into(), node(Status::Done));
        assert!(judge_stale(&s), "a turn finished after the export");
        judged(&mut s, Err("no finished turn to export".into()));
        assert!(!judge_stale(&s), "a failed judge has nothing to be stale");
    }
}
