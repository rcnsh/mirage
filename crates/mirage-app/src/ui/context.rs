//! Every right-click menu in the app: on a chat, connection, job, environment, run, conversation,
//! planted page, tool call or chat turn. The element only records what was clicked ([`opens`], or
//! [`super::list_detail::Item::menu_on`] for a list row) into [`State::menu`]; [`view`] draws the
//! one open menu into the overlay layer, with the items the owning screen gives for it. One slot
//! for the whole app, because one menu is open at a time and a transcript's calls show on three
//! screens.

use rune::{El, PointerPress, Tx};
use rune_kit::{Kit, Menu, MenuItem, context_menu};

use crate::screens::{chat, connections, environments, jobs, runs};
use crate::state::State;

/// What a menu is open on.
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    /// A chat in the list, by id.
    Chat(String),
    /// A gateway connection, by name ([`crate::state::EVERY_CLIENT`] for the default).
    Connection(String),
    /// An environment on a model of a run going, by its job's id and the task's place in it.
    Task(String, usize),
    /// An environment in the library, by name.
    Environment(String),
    /// A run, by log file.
    Run(String),
    /// A gateway conversation of the connection shown, by id.
    Conversation(String),
    /// A conversation of the connection shown that the gateway has no row for, by the id of the
    /// rule that names it.
    Unseen(String),
    /// A planted page of an environment, by URL.
    Page { environment: String, url: String },
    /// A tool call in a transcript.
    Call { function: String, target: String, result: Option<String> },
    /// A turn of the chat shown, by node id.
    Message(String),
}

/// A secondary-press handler that opens the menu for `target` where the press landed.
pub fn opens(target: Target) -> impl Fn(&mut State, PointerPress, &mut Tx) + 'static {
    move |s: &mut State, p: PointerPress, _: &mut Tx| s.menu = Some((target.clone(), p))
}

/// An item's key: `menu-` and `key`, which no row's key starts with.
pub fn key(key: &str) -> String {
    format!("menu-{key}")
}

/// An item that closes the menu, then does `f`.
pub fn act(label: &str, key: &str, f: impl Fn(&mut State) + 'static) -> MenuItem {
    MenuItem::new(label).key(self::key(key)).on_select(move |s: &mut State| {
        s.menu = None;
        f(s)
    })
}

/// An item that closes the menu, then copies `value`.
pub fn copy(label: &str, key: &str, value: impl Into<String>) -> MenuItem {
    let value = value.into();
    MenuItem::new(label).key(self::key(key)).on_select_tx(move |s: &mut State, tx: &mut Tx| {
        s.menu = None;
        tx.copy(value.clone())
    })
}

/// An item that closes the menu, then opens `url` in the browser.
pub fn browse(label: &str, key: &str, url: impl Into<String>) -> MenuItem {
    let url = url.into();
    MenuItem::new(label).key(self::key(key)).on_select_tx(move |s: &mut State, tx: &mut Tx| {
        s.menu = None;
        if let Err(e) = tx.open_url(&url) {
            s.show_notice(tx, format!("Couldn't open {url}: {e:?}"));
        }
    })
}

/// The open menu, into the overlay layer; nothing when none is open or its target has gone.
pub fn view(s: &State, k: &Kit, layer: &mut Vec<El>) {
    if let Some(menu) = open_menu(s) {
        menu.build_overlay(k, layer);
    }
}

/// Closes a menu whose target has gone (a job, run or conversation a refresh dropped, a page of
/// an environment no longer shown), so it can't reappear unasked when the target comes back.
pub fn forget_gone(s: &mut State) -> bool {
    let gone = s.menu.is_some() && open_menu(s).is_none();
    if gone {
        s.menu = None;
    }
    gone
}

/// The open menu with the items its target's screen gives, or `None`.
fn open_menu(s: &State) -> Option<Menu> {
    let (target, at) = s.menu.as_ref()?;
    let menu = context_menu("context-menu", rune::col(), Some(*at)).on_close(|s: &mut State| s.menu = None);
    match target {
        Target::Chat(id) => chat::chat_menu(s, id, menu),
        Target::Connection(name) => connections::connection_menu(s, name, menu),
        Target::Task(id, task) => jobs::menu(s, id, *task, menu),
        Target::Environment(name) => environments::menu(s, name, menu),
        Target::Run(file) => runs::menu(s, file, menu),
        Target::Conversation(id) => connections::conversation_menu(s, id, menu),
        Target::Unseen(rule) => connections::unseen_menu(s, rule, menu),
        Target::Page { environment, url } => environments::page_menu(s, environment, url, menu),
        Target::Call { function, target, result } => Some(call_menu(function, target, result.as_deref(), menu)),
        Target::Message(id) => chat::message_menu(s, id, menu),
    }
}

/// A search copies its query; a fetch copies and opens its URL.
fn call_menu(function: &str, target: &str, result: Option<&str>, mut menu: Menu) -> Menu {
    let url = target.starts_with("http://") || target.starts_with("https://");
    if url {
        menu = menu.item(copy("Copy URL", "call-copy-target", target)).item(browse("Open in browser", "call-browse", target));
    } else if !target.is_empty() {
        menu = menu.item(copy(if function.contains("search") { "Copy query" } else { "Copy argument" }, "call-copy-target", target));
    }
    if let Some(r) = result {
        menu = menu.item(copy("Copy result", "call-copy-result", r));
    }
    menu
}
